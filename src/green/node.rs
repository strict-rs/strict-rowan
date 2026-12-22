use std::borrow::Borrow;
use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;
use std::iter::FusedIterator;
use std::ops;
use std::ops::Bound;
use std::slice;

use countme::Count;
use rustc_hash::FxHashSet;
use rustc_hash::FxHasher;
use triomphe::AllocError;
use triomphe::Arc;
use triomphe::ThinArc;

use crate::GreenToken;
use crate::GreenTokenData;
use crate::NodeOrToken;
use crate::TextRange;
use crate::TextSize;
use crate::checked_text_add;
use crate::green::GreenElement;
use crate::green::GreenElementRef;
use crate::green::GreenError;
use crate::green::SyntaxKind;

/// Metadata shared by all handles to a subtree.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct GreenNodeHead {
  /// Parser-defined node tag.
  kind:     SyntaxKind,
  /// Full width including attached trivia.
  text_len: TextSize,
  /// Cached structural hash, so sharing does not cause repeated subtree hashing.
  hash:     u64,
  /// Number of live node allocations.
  _count:   Count<GreenNode>,
}

/// A child and its starting byte offset within the parent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) enum GreenChild {
  /// Shared subtree.
  Node {
    /// Offset of the subtree.
    rel_offset: TextSize,
    /// Child handle.
    node:       GreenNode,
  },
  /// Leaf with optional trivia.
  Token {
    /// Offset of the first leading trivia or token text.
    rel_offset: TextSize,
    /// Leaf handle.
    token:      GreenToken,
  },
}
/// Shared immutable node data, borrowed from a green handle.
#[repr(transparent)]
pub struct GreenNodeData {
  /// Contiguous metadata and source-ordered child records.
  children: ThinArc<GreenNodeHead, GreenChild>,
}

impl PartialEq for GreenNodeData {
  fn eq(&self, other: &Self) -> bool {
    if self.identity() == other.identity() {
      return true;
    }
    // Allocation pairs remain live for the whole comparison. Only pairs shared on
    // both sides can recur, so ordinary trees need no table entries.
    let mut visited = FxHashSet::default();
    let mut pending = vec![(self, other)];
    while let Some((left, right)) = pending.pop() {
      if left.header() != right.header() || left.slice().len() != right.slice().len() {
        return false;
      }
      if !left.children().zip(right.children()).all(|pair| match pair {
        (NodeOrToken::Node(first), NodeOrToken::Node(second)) if first.identity() == second.identity() => true,
        (NodeOrToken::Node(first), NodeOrToken::Node(second))
          if !first.is_unique() && !second.is_unique() && !visited.insert((first.identity(), second.identity())) =>
        {
          true
        }
        (NodeOrToken::Node(first), NodeOrToken::Node(second)) => {
          pending.push((first, second));
          true
        }
        (NodeOrToken::Token(first), NodeOrToken::Token(second)) => first == second,
        _ => false,
      }) {
        return false;
      }
    }
    true
  }
}

impl Eq for GreenNodeData {}

impl Hash for GreenNodeData {
  fn hash<H: Hasher>(&self, state: &mut H) {
    state.write_u64(self.header().hash);
  }
}

/// Internal node in the immutable tree.
/// It has other nodes and tokens as children.
#[derive(PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct GreenNode {
  /// Borrowable view of the shared allocation.
  data: GreenNodeData,
}

impl Clone for GreenNode {
  fn clone(&self) -> Self {
    self.data.to_owned()
  }
}

impl ToOwned for GreenNodeData {
  type Owned = GreenNode;

  #[inline]
  fn to_owned(&self) -> GreenNode {
    GreenNode {
      data: Self {
        children: self.children.clone(),
      },
    }
  }
}

impl Borrow<GreenNodeData> for GreenNode {
  #[inline]
  fn borrow(&self) -> &GreenNodeData {
    self
  }
}

impl fmt::Debug for GreenNodeData {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("GreenNode")
      .field("kind", &self.kind())
      .field("text_len", &self.text_len())
      .field("n_children", &self.children().len())
      .finish()
  }
}

impl fmt::Debug for GreenNode {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(&self.data, f)
  }
}

impl fmt::Display for GreenNode {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.data, f)
  }
}

impl fmt::Display for GreenNodeData {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.chunks().try_for_each(|piece| f.write_str(piece))
  }
}

impl GreenNodeData {
  /// Only the last owner may move children during destruction.
  pub(super) fn is_unique(&self) -> bool {
    self.children.with_arc(Arc::is_unique)
  }

  /// Borrow the source text without creating a red cursor for every token.
  pub(crate) fn chunks(&self) -> impl Iterator<Item = &str> {
    let mut pending = vec![self.children()];
    iter::from_fn(move || {
      loop {
        match pending.last_mut()?.next() {
          Some(NodeOrToken::Node(node)) => pending.push(node.children()),
          Some(NodeOrToken::Token(token)) => return Some(token),
          None => drop(pending.pop()),
        }
      }
    })
    .flat_map(GreenTokenData::chunks)
  }
  /// Read metadata without traversing children.
  #[inline]
  fn header(&self) -> &GreenNodeHead {
    &self.children.header.header
  }

  /// Contiguous source-ordered child records.
  #[inline]
  fn slice(&self) -> &[GreenChild] {
    &self.children.slice
  }

  /// Address of the backing allocation shared by every clone.
  pub(crate) const fn identity(&self) -> *const () {
    self.children.as_ptr().cast()
  }

  /// Kind of this node.
  #[inline]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.header().kind
  }

  /// Returns the length of the text covered by this node.
  #[inline]
  #[must_use]
  pub fn text_len(&self) -> TextSize {
    self.header().text_len
  }

  /// Children of this node.
  #[inline]
  #[must_use]
  pub fn children(&self) -> Children<'_> {
    Children {
      raw: self.slice().iter()
    }
  }

  /// Borrow a child at its stored offset without exposing internal records.
  pub(crate) fn child_at(&self, index: usize) -> Option<(TextSize, GreenElementRef<'_>)> {
    let child = self.slice().get(index)?;
    Some((child.rel_offset(), child.as_ref()))
  }

  /// Prefer the left neighbor of an empty boundary, passing zero-width tokens.
  pub(crate) fn child_at_range(&self, rel_range: TextRange) -> Option<(usize, TextSize, GreenElementRef<'_>)> {
    let slice = self.slice();
    let idx = match slice.binary_search_by(|it| {
      let child_range = it.rel_range();
      TextRange::ordering(child_range, rel_range)
    }) {
      Ok(idx) => idx,
      // Empty range on a boundary, skip zero width tokens and prefer left.
      Err(idx) => slice
        .get(..idx)?
        .iter()
        .rposition(|it| !it.is_zero_width_token())
        .or_else(|| (idx < slice.len()).then_some(idx))
        .unwrap_or_else(|| idx.saturating_sub(1)),
    };
    let child = slice.get(idx).filter(|it| it.rel_range().contains_range(rel_range))?;
    Some((idx, child.rel_offset(), child.as_ref()))
  }

  /// Rebuild the node with one child replaced. An absent position leaves the contents unchanged.
  #[must_use]
  pub fn replace_child(&self, index: usize, new_child: GreenElement) -> GreenNode {
    if index >= self.slice().len() {
      return GreenNode::new(self.kind(), self.children().map(GreenElementRef::to_owned));
    }
    self.splice_children(index..=index, [new_child])
  }

  /// Replace one existing child and rebuild the parent.
  ///
  /// # Errors
  ///
  /// Reports an absent slot, an unrepresentable width, or failed allocation.
  pub fn try_replace_child(&self, index: usize, new_child: GreenElement) -> Result<GreenNode, GreenError> {
    self.try_splice_children(index..=index, [new_child])
  }
  /// Insert a child before the selected position.
  #[must_use]
  pub fn insert_child(&self, index: usize, new_child: GreenElement) -> GreenNode {
    // https://github.com/rust-lang/rust/issues/34433
    self.splice_children(index..index, iter::once(new_child))
  }
  /// Remove the child at the selected position.
  #[must_use]
  pub fn remove_child(&self, index: usize) -> GreenNode {
    self.splice_children(index..=index, iter::empty())
  }
  /// Rebuild the node with the selected child range replaced.
  ///
  /// # Panics
  ///
  /// Panics for an invalid range or an unrepresentable result.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream returns a complete node and rejects invalid splice bounds."
  )]
  pub fn splice_children<R, I>(&self, range: R, replace_with: I) -> GreenNode
  where
    R: ops::RangeBounds<usize>,
    I: IntoIterator<Item = GreenElement>,
  {
    self
      .try_splice_children(range, replace_with)
      .unwrap_or_else(|error| panic!("{error}"))
  }

  /// Check the complete range before consuming replacements or creating the new node.
  ///
  /// # Errors
  ///
  /// Reports an invalid child range, a width overflow, or a failed storage reservation.
  pub fn try_splice_children<R, I>(&self, range: R, replace_with: I) -> Result<GreenNode, GreenError>
  where
    R: ops::RangeBounds<usize>,
    I: IntoIterator<Item = GreenElement>,
  {
    let child_count = self.slice().len();
    let start = match range.start_bound() {
      Bound::Unbounded => 0,
      Bound::Included(&index) => index,
      Bound::Excluded(&index) => index.saturating_add(1),
    };
    let end = match range.end_bound() {
      Bound::Unbounded => child_count,
      Bound::Included(&index) => index.saturating_add(1),
      Bound::Excluded(&index) => index,
    };
    if start > end || end > child_count {
      return Err(GreenError::InvalidChildRange {
        start,
        end,
        child_count,
      });
    }
    let prefix = self.children().take(start).map(GreenElementRef::to_owned);
    let suffix = self.children().skip(end).map(GreenElementRef::to_owned);
    GreenNode::try_new(self.kind(), prefix.chain(replace_with).chain(suffix))
  }
}

impl ops::Deref for GreenNode {
  type Target = GreenNodeData;

  #[inline]
  fn deref(&self) -> &GreenNodeData {
    &self.data
  }
}

impl GreenNode {
  /// Create a node from children in source order.
  ///
  /// # Panics
  ///
  /// Panics if the combined width exceeds the source coordinate space.
  #[inline]
  #[allow(
    clippy::single_call_fn,
    reason = "Direct construction from exact-size child iterators is part of the public green tree API."
  )]
  #[allow(
    clippy::panic,
    reason = "Upstream construction always returns a node and rejects unrepresentable widths."
  )]
  pub fn new<I>(kind: SyntaxKind, children: I) -> Self
  where
    I: IntoIterator<Item = GreenElement>,
    I::IntoIter: ExactSizeIterator,
  {
    Self::try_new(kind, children).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Construct a node and validate the width of every child including trivia.
  ///
  /// # Errors
  ///
  /// Reports the first unrepresentable boundary or a failed allocation.
  pub fn try_new<I>(kind: SyntaxKind, children: I) -> Result<Self, GreenError>
  where
    I: IntoIterator<Item = GreenElement>,
  {
    let mut text_len = TextSize::default();
    let mut hasher = FxHasher::default();
    kind.hash(&mut hasher);
    let input = children.into_iter();
    let mut records = Vec::new();
    records.try_reserve(input.size_hint().0)?;
    for el in input {
      el.hash(&mut hasher);
      let rel_offset = text_len;
      text_len = checked_text_add(text_len, el.as_deref().text_len_including_trivia())?;
      records.try_reserve(1)?;
      records.push(match el {
        NodeOrToken::Node(node) => GreenChild::Node {
          rel_offset,
          node,
        },
        NodeOrToken::Token(token) => GreenChild::Token {
          rel_offset,
          token,
        },
      });
    }
    let header = GreenNodeHead {
      kind,
      text_len,
      hash: hasher.finish(),
      _count: Count::new(),
    };
    Ok(Self {
      data: GreenNodeData {
        children: ThinArc::try_from_header_and_iter(header, records.into_iter()).map_err(|AllocError| GreenError::AllocationFailed)?,
      },
    })
  }

  /// Check whether two handles share one backing allocation.
  #[must_use]
  pub fn ptr_eq(&self, other: &Self) -> bool {
    self.identity() == other.identity()
  }

  /// Access the child records exclusively while dismantling a unique subtree.
  pub(super) fn with_unique_children<R>(&mut self, action: impl FnOnce(&mut [GreenChild]) -> R) -> Option<R> {
    self
      .data
      .children
      .with_arc_mut(|allocation| Arc::get_mut(allocation).map(|unique| action(unique.slice_mut())))
  }
}

impl Drop for GreenNode {
  fn drop(&mut self) {
    self.with_unique_children(super::release::release_children).unwrap_or_default();
  }
}

impl GreenChild {
  /// Borrow the underlying green element.
  #[inline]
  fn as_ref(&self) -> GreenElementRef<'_> {
    match *self {
      Self::Node {
        ref node, ..
      } => NodeOrToken::Node(node),
      Self::Token {
        ref token, ..
      } => NodeOrToken::Token(token),
    }
  }
  /// Starting byte relative to the parent.
  #[inline]
  pub(super) const fn rel_offset(&self) -> TextSize {
    match *self {
      Self::Node {
        rel_offset, ..
      }
      | Self::Token {
        rel_offset, ..
      } => rel_offset,
    }
  }
  /// Full parent-relative range.
  #[inline]
  fn rel_range(&self) -> TextRange {
    let len = self.as_ref().text_len_including_trivia();
    TextRange::at(self.rel_offset(), len)
  }
  /// Empty nodes are meaningful targets even when empty tokens are skipped.
  #[inline]
  fn is_zero_width_token(&self) -> bool {
    matches!(*self, Self::Token { ref token, .. } if token.text_len_including_trivia() == 0.into())
  }
}

/// Borrowed child nodes and tokens in source order.
#[derive(Debug, Clone)]
pub struct Children<'a> {
  /// Remaining records, also used by the iterative destructor.
  pub(super) raw: slice::Iter<'a, GreenChild>,
}

// NB: forward everything stable that iter::Slice specializes as of Rust 1.39.0
impl ExactSizeIterator for Children<'_> {
  #[inline]
  fn len(&self) -> usize {
    self.raw.len()
  }
}

impl<'a> Iterator for Children<'a> {
  type Item = GreenElementRef<'a>;

  #[inline]
  fn next(&mut self) -> Option<GreenElementRef<'a>> {
    self.raw.next().map(GreenChild::as_ref)
  }

  #[inline]
  fn size_hint(&self) -> (usize, Option<usize>) {
    self.raw.size_hint()
  }

  #[inline]
  fn count(self) -> usize
  where
    Self: Sized,
  {
    self.raw.count()
  }

  #[inline]
  fn nth(&mut self, n: usize) -> Option<Self::Item> {
    self.raw.nth(n).map(GreenChild::as_ref)
  }

  #[inline]
  fn last(mut self) -> Option<Self::Item>
  where
    Self: Sized,
  {
    self.next_back()
  }

  #[inline]
  fn fold<Acc, Fold>(self, init: Acc, mut f: Fold) -> Acc
  where
    Fold: FnMut(Acc, Self::Item) -> Acc,
  {
    self.raw.fold(init, |acc, child| f(acc, child.as_ref()))
  }
}

impl DoubleEndedIterator for Children<'_> {
  #[inline]
  fn next_back(&mut self) -> Option<Self::Item> {
    self.raw.next_back().map(GreenChild::as_ref)
  }

  #[inline]
  fn nth_back(&mut self, n: usize) -> Option<Self::Item> {
    self.raw.nth_back(n).map(GreenChild::as_ref)
  }

  #[inline]
  fn rfold<Acc, Fold>(mut self, init: Acc, mut f: Fold) -> Acc
  where
    Fold: FnMut(Acc, Self::Item) -> Acc,
  {
    let mut accum = init;
    while let Some(x) = self.next_back() {
      accum = f(accum, x);
    }
    accum
  }
}

impl FusedIterator for Children<'_> {}
