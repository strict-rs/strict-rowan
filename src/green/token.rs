use std::borrow::Borrow;
use std::fmt;
use std::iter;
use std::ops;

use countme::Count;
use ecow::EcoString;
use triomphe::AllocError;
use triomphe::Arc;
use triomphe::HeaderSlice;

use crate::TextRange;
use crate::TextSize;
use crate::checked_text_add;
use crate::green::GreenError;
use crate::green::SyntaxKind;
use crate::text_size_from_usize;

/// Keep short spellings inline and allocate long spellings fallibly.
#[derive(PartialEq, Eq, Hash)]
enum TokenText {
  /// Short text inside the token's allocation.
  Inline(EcoString),
  /// Shared storage for a longer spelling.
  Shared(Arc<HeaderSlice<(), str>>),
}

/// Token contents shared across trees and cursor views.
#[derive(PartialEq, Eq, Hash)]
struct GreenTokenHead {
  /// Parser-defined token tag.
  kind:     SyntaxKind,
  /// Source text excluding trivia.
  text:     TokenText,
  /// Text boundaries relative to the first byte of leading trivia.
  range:    TextRange,
  /// Full token width, validated at construction.
  width:    TextSize,
  /// Trivia before the text in source order.
  leading:  Box<[GreenToken]>,
  /// Trivia after the text in source order.
  trailing: Box<[GreenToken]>,
  /// Number of live token allocations.
  _count:   Count<GreenToken>,
}

/// Borrowed token contents. Owning this view shares its text and trivia.
#[derive(PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct GreenTokenData {
  /// Shared token contents.
  payload: Arc<GreenTokenHead>,
}

/// Leaf node in the immutable tree.
#[derive(PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct GreenToken {
  /// Borrowable view of the token.
  data: GreenTokenData,
}

impl Clone for GreenToken {
  fn clone(&self) -> Self {
    self.data.to_owned()
  }
}

impl ToOwned for GreenTokenData {
  type Owned = GreenToken;

  #[inline]
  fn to_owned(&self) -> GreenToken {
    GreenToken {
      data: Self {
        payload: Arc::clone(&self.payload),
      },
    }
  }
}

impl Borrow<GreenTokenData> for GreenToken {
  #[inline]
  fn borrow(&self) -> &GreenTokenData {
    self
  }
}

impl fmt::Debug for GreenTokenData {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("GreenToken")
      .field("kind", &self.kind())
      .field("text", &self.text())
      .field("leading", &self.leading_trivia())
      .field("trailing", &self.trailing_trivia())
      .finish()
  }
}

impl fmt::Debug for GreenToken {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(&self.data, f)
  }
}

impl fmt::Display for GreenToken {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.data, f)
  }
}

impl fmt::Display for GreenTokenData {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.chunks().try_for_each(|piece| f.write_str(piece))
  }
}

impl GreenTokenData {
  /// Text in source order, preserving each trivia boundary.
  #[allow(
    clippy::single_call_fn,
    reason = "Node traversal and token display share the ordering of text and both trivia lists."
  )]
  pub(crate) fn chunks(&self) -> impl Iterator<Item = &str> {
    self
      .leading_trivia()
      .iter()
      .map(|piece| piece.text())
      .chain(iter::once(self.text()))
      .chain(self.trailing_trivia().iter().map(|piece| piece.text()))
  }

  /// Kind of this Token.
  #[inline]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.payload.kind
  }

  /// Text of this Token, excluding its trivia.
  #[inline]
  #[must_use]
  pub fn text(&self) -> &str {
    match self.payload.text {
      TokenText::Inline(ref spelling) => spelling.as_str(),
      TokenText::Shared(ref spelling) => &spelling.slice,
    }
  }

  /// Returns the length of the text covered by this token, excluding its trivia.
  #[inline]
  #[must_use]
  pub fn text_len(&self) -> TextSize {
    self.payload.range.len()
  }

  /// Token range relative to its leading trivia.
  #[inline]
  pub(crate) fn text_range(&self) -> TextRange {
    self.payload.range
  }

  /// Borrow the trivia preceding the token text in source order.
  #[inline]
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "The leading cursor iterator borrows this slice while the token owns its storage."
  )]
  pub fn leading_trivia(&self) -> &[GreenToken] {
    &self.payload.leading
  }

  /// Borrow the trivia following the token text in source order.
  #[inline]
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "The trailing cursor iterator borrows this slice while the token owns its storage."
  )]
  pub fn trailing_trivia(&self) -> &[GreenToken] {
    &self.payload.trailing
  }

  /// Width used for the containing node's offsets.
  #[inline]
  pub(crate) fn text_len_including_trivia(&self) -> TextSize {
    self.payload.width
  }

  /// Allocation identity for cursor equality and interning.
  pub(crate) const fn identity(&self) -> *const () {
    Arc::as_ptr(&self.payload).cast()
  }
}

impl GreenToken {
  /// Create a token without attached trivia.
  ///
  /// # Panics
  ///
  /// Panics if the text exceeds the source coordinate space.
  #[allow(
    clippy::single_call_fn,
    reason = "Callers constructing green trees directly can create a plain leaf without a cache."
  )]
  #[inline]
  #[must_use]
  pub fn new(kind: SyntaxKind, text: &str) -> Self {
    Self::with_trivia(kind, text, Vec::new(), Vec::new())
  }

  /// Construct a plain token with checked length and storage.
  ///
  /// # Errors
  ///
  /// Reports unrepresentable text or a failed token allocation.
  pub fn try_new(kind: SyntaxKind, text: &str) -> Result<Self, GreenError> {
    Self::try_with_trivia(kind, text, Vec::new(), Vec::new())
  }

  /// Construct a token with leading and trailing trivia in source order.
  ///
  /// # Panics
  ///
  /// Panics on nested trivia or an unrepresentable token width.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Callers can construct a token directly with already allocated trivia instead of using a builder."
  )]
  #[allow(
    clippy::panic,
    reason = "Upstream requires a flat token with a representable source width and returns it directly."
  )]
  pub fn with_trivia(kind: SyntaxKind, text: &str, leading: Vec<Self>, trailing: Vec<Self>) -> Self {
    Self::try_with_trivia(kind, text, leading, trailing).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Check the width of a token and its trivia before allocating the shared payload.
  ///
  /// # Errors
  ///
  /// Rejects nested trivia and byte offsets outside the source coordinate space.
  pub fn try_with_trivia(kind: SyntaxKind, text: &str, leading: Vec<Self>, trailing: Vec<Self>) -> Result<Self, GreenError> {
    if let Some(index) = leading
      .iter()
      .chain(&trailing)
      .position(|token| !token.leading_trivia().is_empty() || !token.trailing_trivia().is_empty())
    {
      return Err(GreenError::NestedTrivia {
        index,
      });
    }
    let len = text_size_from_usize(text.len())?;
    let start = leading
      .iter()
      .map(|token| token.text_len())
      .try_fold(TextSize::default(), checked_text_add)?;
    let end = checked_text_add(start, len)?;
    let width = trailing.iter().map(|token| token.text_len()).try_fold(end, checked_text_add)?;
    let spelling = EcoString::try_inline(text)
      .map_or_else(
        || Arc::try_from_header_and_str((), text).map(TokenText::Shared),
        |inline| Ok(TokenText::Inline(inline)),
      )
      .map_err(|AllocError| GreenError::AllocationFailed)?;
    let head = GreenTokenHead {
      kind,
      text: spelling,
      range: TextRange::new(start, end),
      width,
      leading: leading.into_boxed_slice(),
      trailing: trailing.into_boxed_slice(),
      _count: Count::new(),
    };
    Ok(Self {
      data: GreenTokenData {
        payload: Arc::try_new(head).map_err(|AllocError| GreenError::AllocationFailed)?,
      },
    })
  }

  /// Check whether two handles share the same token allocation.
  #[must_use]
  pub fn ptr_eq(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.data.payload, &other.data.payload)
  }
}

impl ops::Deref for GreenToken {
  type Target = GreenTokenData;

  #[inline]
  fn deref(&self) -> &GreenTokenData {
    &self.data
  }
}
