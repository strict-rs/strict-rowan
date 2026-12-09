//! Thin, immutable green-node allocations.

use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;
use std::iter::FusedIterator;
use std::ops::Range;
use std::ptr;
use std::slice;

use countme::Count;
use rustc_hash::FxHasher;
use triomphe::AllocError;
use triomphe::Arc;
use triomphe::ThinArc;

use crate::GreenToken;
use crate::NodeOrToken;
use crate::TextSize;
use crate::internal::debug;
use crate::internal::debug::DebugTarget;
use crate::internal::green::GreenElement;
use crate::internal::green::GreenElementRef;
use crate::internal::green::GreenError;
use crate::internal::green::SyntaxKind;
use crate::internal::green::checked_text_add;
use crate::internal::green::release;
use crate::internal::green::text::TextTokens;
use crate::internal::green::walk;
use crate::internal::storage::try_push;

/// Fixed header stored alongside a green node's variable-length child slice.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct GreenNodeHead {
  /// Raw node kind.
  kind:        SyntaxKind,
  /// Total UTF-8 byte length of all children.
  text_len:    TextSize,
  /// Number of nodes and tokens below this node.
  descendants: usize,
  /// Hash of the kind and of everything below this node.
  hash:        u64,
  /// Allocation accounting marker.
  _count:      Count<GreenNode>,
}

/// A green child paired with its offset relative to its parent.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[repr(u8)]
pub(in crate::internal) enum GreenChild {
  /// An immutable child node.
  Node {
    /// Child offset relative to its parent.
    rel_offset: TextSize,
    /// Shared child node handle.
    node:       GreenNode,
  },
  /// An immutable child token.
  Token {
    /// Child offset relative to its parent.
    rel_offset: TextSize,
    /// Shared child token handle.
    token:      GreenToken,
  },
}

/// An internal node in an immutable green syntax tree.
#[derive(Clone)]
#[repr(transparent)]
pub struct GreenNode {
  /// Thin shared allocation containing the header and children.
  children: ThinArc<GreenNodeHead, GreenChild>,
}

impl GreenNode {
  /// Create an immutable node from an arbitrary child iterator.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::TextLengthOverflow`] when the aggregate child length exceeds
  /// `TextSize`, [`GreenError::ElementCountOverflow`] when the number of elements below the node
  /// is not representable, [`GreenError::StorageReservationFailed`] when the child list cannot
  /// grow, or [`GreenError::AllocationFailed`] when the thin shared allocation fails.
  pub fn new(kind: SyntaxKind, children: impl IntoIterator<Item = GreenElement>) -> Result<Self, GreenError> {
    let elements = children.into_iter();
    let mut text_len = TextSize::default();
    let mut descendants = 0_usize;
    let mut hasher = FxHasher::default();
    kind.hash(&mut hasher);
    let mut child_records = Vec::new();
    child_records.try_reserve(elements.size_hint().0)?;

    for element in elements {
      let rel_offset = text_len;
      text_len = checked_text_add(text_len, element.text_len())?;
      let below_child = element.as_node().map_or(0, Self::descendants);
      descendants = descendants
        .checked_add(1)
        .and_then(|with_child| with_child.checked_add(below_child))
        .ok_or(GreenError::ElementCountOverflow {
          accumulated: descendants,
          below_child,
        })?;
      element.hash(&mut hasher);
      let child_record = match element {
        NodeOrToken::Node(node) => GreenChild::Node {
          rel_offset,
          node,
        },
        NodeOrToken::Token(token) => GreenChild::Token {
          rel_offset,
          token,
        },
      };
      try_push(&mut child_records, child_record)?;
    }

    child_records.len().hash(&mut hasher);

    let header = GreenNodeHead {
      kind,
      text_len,
      descendants,
      hash: hasher.finish(),
      _count: Count::new(),
    };
    ThinArc::try_from_header_and_iter(header, child_records.into_iter())
      .map(|allocation| Self {
        children: allocation
      })
      .map_err(|AllocError| GreenError::AllocationFailed)
  }

  /// Return this node's raw syntax kind.
  #[allow(
    clippy::single_call_fn,
    reason = "This public method reads the kind from the node's header."
  )]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.head().kind
  }

  /// Return the total UTF-8 byte length covered by this node.
  #[allow(
    clippy::single_call_fn,
    reason = "This public method reads the total text length from the node's header."
  )]
  #[must_use]
  pub fn text_len(&self) -> TextSize {
    self.head().text_len
  }

  /// Return the number of nodes and tokens below this node.
  #[allow(
    clippy::single_call_fn,
    reason = "GreenNode::new adds this count for each child node, and the preorder walk uses it to skip subtrees."
  )]
  pub(in crate::internal) fn descendants(&self) -> usize {
    self.head().descendants
  }

  /// Borrow the fixed header.
  fn head(&self) -> &GreenNodeHead {
    &self.children.header.header
  }

  /// Iterate over borrowed child handles.
  #[must_use]
  pub fn children(&self) -> Children<'_> {
    Children {
      inner: self.children.slice.iter(),
    }
  }

  /// Test whether two nodes share the same thin allocation.
  #[must_use]
  pub fn ptr_eq(&self, other: &Self) -> bool {
    ptr::eq(self.children.as_ptr(), other.children.as_ptr())
  }

  /// Compare complete green subtrees without recursion or working storage.
  ///
  /// Two nodes with different headers differ. Equal headers still need the full comparison,
  /// because two different subtrees can share one hash.
  pub(in crate::internal) fn structurally_eq(&self, other: &Self) -> bool {
    self.ptr_eq(other) || (self.head() == other.head() && walk::same_structure(self, other))
  }

  /// Test whether this handle is the only one to its allocation.
  pub(super) fn is_unique(&self) -> bool {
    self.children.with_arc(Arc::is_unique)
  }

  /// Run `action` on the children of a node that no other handle can reach.
  ///
  /// Returns `None` without running `action` when another handle shares the node.
  pub(super) fn with_unique_children<Output>(&mut self, action: impl FnOnce(&mut [GreenChild]) -> Output) -> Option<Output> {
    self
      .children
      .with_arc_mut(|allocation| Arc::get_mut(allocation).map(|unique| action(unique.slice_mut())))
  }

  /// Replace one child without changing its syntax kind.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::ChildIndexOutOfBounds`] for an absent child,
  /// [`GreenError::KindMismatch`] when the replacement has a different kind, or propagates a
  /// construction error from rebuilding the node.
  pub fn replace_child(&self, index: usize, replacement: GreenElement) -> Result<Self, GreenError> {
    let child_count = self.children.slice.len();
    let existing = self.children.slice.get(index).ok_or(GreenError::ChildIndexOutOfBounds {
      index,
      child_count,
    })?;
    let expected = existing.as_ref().kind();
    let actual = replacement.kind();
    if expected != actual {
      return Err(GreenError::KindMismatch {
        expected,
        actual,
      });
    }

    self.splice_children(index..index.saturating_add(1), iter::once(replacement))
  }

  /// Insert a child before `index`, permitting insertion at the end.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::ChildIndexOutOfBounds`] when `index` exceeds the child count, or
  /// propagates a construction error from rebuilding the node.
  pub fn insert_child(&self, index: usize, insertion: GreenElement) -> Result<Self, GreenError> {
    let child_count = self.children.slice.len();
    if index > child_count {
      return Err(GreenError::ChildIndexOutOfBounds {
        index,
        child_count,
      });
    }
    self.splice_children(index..index, iter::once(insertion))
  }

  /// Remove an existing child.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::ChildIndexOutOfBounds`] when `index` does not name a child, or
  /// propagates a construction error from rebuilding the node.
  pub fn remove_child(&self, index: usize) -> Result<Self, GreenError> {
    let child_count = self.children.slice.len();
    if index >= child_count {
      return Err(GreenError::ChildIndexOutOfBounds {
        index,
        child_count,
      });
    }
    let range_end = index.checked_add(1).ok_or(GreenError::ChildIndexOutOfBounds {
      index,
      child_count,
    })?;
    self.splice_children(index..range_end, iter::empty())
  }

  /// Replace an exclusive child range with new children.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::InvalidChildRange`] for a reversed or out-of-bounds range, or
  /// propagates a construction error from rebuilding the node.
  pub fn splice_children(&self, range: Range<usize>, replacements: impl IntoIterator<Item = GreenElement>) -> Result<Self, GreenError> {
    let child_count = self.children.slice.len();
    if range.start > range.end || range.end > child_count {
      return Err(GreenError::InvalidChildRange {
        start: range.start,
        end: range.end,
        child_count,
      });
    }

    let rebuilt = self
      .children()
      .take(range.start)
      .map(GreenElementRef::to_owned)
      .chain(replacements)
      .chain(self.children().skip(range.end).map(GreenElementRef::to_owned));
    Self::new(self.kind(), rebuilt)
  }

  /// Borrow the offset-bearing child records for red cursor construction.
  pub(in crate::internal) fn child_records(&self) -> &[GreenChild] {
    &self.children.slice
  }

  /// Hash the node allocation identity rather than its contents.
  pub(in crate::internal) fn hash_identity<HasherType: Hasher>(&self, state: &mut HasherType) {
    ptr::hash(self.children.as_ptr(), state);
  }
}

impl GreenChild {
  /// Borrow the child handle without its relative offset.
  pub(in crate::internal) const fn as_ref(&self) -> GreenElementRef<'_> {
    match *self {
      Self::Node {
        ref node, ..
      } => NodeOrToken::Node(node),
      Self::Token {
        ref token, ..
      } => NodeOrToken::Token(token),
    }
  }

  /// Return this child's offset relative to its parent.
  #[allow(
    clippy::single_call_fn,
    reason = "The cursor and editor modules call this method to compute offsets."
  )]
  pub(in crate::internal) const fn rel_offset(&self) -> TextSize {
    match *self {
      Self::Node {
        rel_offset, ..
      }
      | Self::Token {
        rel_offset, ..
      } => rel_offset,
    }
  }
}

impl fmt::Debug for GreenNode {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    debug::write(DebugTarget::GreenNode(self), formatter)
  }
}

impl fmt::Display for GreenNode {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    TextTokens::starting_at(self, TextSize::default()).try_for_each(|(_, token)| fmt::Display::fmt(token, formatter))
  }
}

impl PartialEq for GreenNode {
  fn eq(&self, other: &Self) -> bool {
    self.structurally_eq(other)
  }
}

impl Eq for GreenNode {}

impl Hash for GreenNode {
  fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
    state.write_u64(self.head().hash);
  }
}

impl Drop for GreenNode {
  /// Release the subtrees that only this node keeps alive, without recursion.
  fn drop(&mut self) {
    self.with_unique_children(release::release_children).unwrap_or_default();
  }
}

/// A fused, double-ended, exact-size iterator over borrowed green children.
#[derive(Debug, Clone)]
pub struct Children<'a> {
  /// Backing child-record iterator.
  inner: slice::Iter<'a, GreenChild>,
}

impl ExactSizeIterator for Children<'_> {
  fn len(&self) -> usize {
    self.inner.len()
  }
}

impl<'a> Iterator for Children<'a> {
  type Item = GreenElementRef<'a>;

  fn next(&mut self) -> Option<Self::Item> {
    self.inner.next().map(GreenChild::as_ref)
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.inner.size_hint()
  }

  fn count(self) -> usize {
    self.inner.count()
  }

  fn nth(&mut self, index: usize) -> Option<Self::Item> {
    self.inner.nth(index).map(GreenChild::as_ref)
  }

  fn last(mut self) -> Option<Self::Item> {
    self.next_back()
  }
}

impl DoubleEndedIterator for Children<'_> {
  fn next_back(&mut self) -> Option<Self::Item> {
    self.inner.next_back().map(GreenChild::as_ref)
  }

  fn nth_back(&mut self, index: usize) -> Option<Self::Item> {
    self.inner.nth_back(index).map(GreenChild::as_ref)
  }
}

impl FusedIterator for Children<'_> {}

#[cfg(test)]
mod tests {
  /// Native child size hint retained on both sides of a comparison.
  type ChildSizeHint = (usize, Option<usize>);
  /// Native child edit result retained on both sides of a comparison.
  type ChildEditResult = Result<GreenNode, GreenError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native measured child size and its maximum permitted size.
    #[error(transparent)]
    ChildLayout(#[from] PredicateFailure<(usize, usize)>),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native offsets assertion or fixture failure.
    #[error(transparent)]
    Offsets(#[from] ComparisonFailure<Vec<TextSize>, Vec<TextSize>>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native size hint assertion or fixture failure.
    #[error(transparent)]
    SizeHint(#[from] ComparisonFailure<ChildSizeHint, ChildSizeHint>),
    /// Native optional element assertion or fixture failure.
    #[error(transparent)]
    OptionalElement(#[from] ComparisonFailure<Option<GreenElement>, Option<GreenElement>>),
    /// Native edit assertion or fixture failure.
    #[error(transparent)]
    Edit(#[from] ComparisonFailure<ChildEditResult, ChildEditResult>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] ComparisonFailure<GreenNode, GreenNode>),
    /// Native hash assertion or fixture failure.
    #[error(transparent)]
    Hash(#[from] ComparisonFailure<u64, u64>),
    /// Native element assertion or fixture failure.
    #[error(transparent)]
    Element(#[from] OptionFailure<GreenElement>),
    /// Native index assertion or fixture failure.
    #[error(transparent)]
    Index(#[from] OptionFailure<usize>),
    /// Native shared element assertion or fixture failure.
    #[error(transparent)]
    SharedElement(#[from] PredicateFailure<(GreenElement, GreenElement)>),
    /// Native shared node assertion or fixture failure.
    #[error(transparent)]
    SharedNode(#[from] PredicateFailure<(GreenNode, GreenNode)>),
  }

  use std::collections::hash_map::DefaultHasher;
  use std::hash::Hash as _;
  use std::hash::Hasher as _;
  use std::iter;
  use std::ops::Range;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ne;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::GreenChild;
  use super::GreenNode;
  use super::GreenNodeHead;
  use crate::GreenElement;
  use crate::GreenElementRef;
  use crate::GreenError;
  use crate::GreenToken;
  use crate::SyntaxKind;
  use crate::TextSize;
  use crate::internal::test_support::ensure_one_word;

  /// Construct a token fixture through the public fallible constructor.
  fn token(kind: u16, text: &str) -> Result<GreenToken, ResultFailure<GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(kind), text), "the token fixture must allocate")
  }

  /// Construct a node fixture through the public fallible constructor.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(GreenNode::new(SyntaxKind(kind), children), "the node fixture must allocate")
  }

  /// Construct a root whose zero-width node sits between two tokens.
  fn mixed_root() -> Result<GreenNode, ResultFailure<GreenError>> {
    let empty = node(3, iter::empty())?;
    let first = token(1, "a")?;
    let unicode = token(2, "\u{3b2}")?;
    node(0, [
      GreenElement::from(first),
      GreenElement::from(empty),
      GreenElement::from(unicode),
    ])
  }

  #[test]
  fn nodes_preserve_offsets_and_mixed_child_order() -> Result<(), TestError> {
    let root = mixed_root()?;
    ensure_eq(root.kind(), SyntaxKind(0), "the root kind must remain exact").map(drop)?;
    ensure_eq(root.text_len(), TextSize::from(3), "node length must sum UTF-8 child bytes").map(drop)?;
    ensure_eq(root.to_string(), "a\u{3b2}".to_owned(), "node display must preserve source order").map(drop)?;
    let offsets = root.child_records().iter().map(GreenChild::rel_offset).collect::<Vec<_>>();
    ensure_eq(
      offsets,
      vec![TextSize::from(0), TextSize::from(1), TextSize::from(1)],
      "child records must retain exact relative offsets, including zero-width nodes",
    )
    .map(drop)?;
    ensure_eq(
      format!("{root:?}"),
      "GreenNode { kind: SyntaxKind(0), text_len: 3, child_count: 3 }".to_owned(),
      "node debug output must expose kind, length, and arity",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn element_counts_cover_every_descendant_and_report_overflow() -> Result<(), TestError> {
    let root = mixed_root()?;
    ensure_eq(root.descendants(), 3, "a node must count each of its direct children").map(drop)?;
    let outer = node(5, [GreenElement::from(root.clone()), GreenElement::from(root)])?;
    ensure_eq(outer.descendants(), 8, "a node must count its children and everything below them").map(drop)?;

    let doubled = (0..usize::BITS).try_fold(node(6, iter::empty())?, |shared, _| {
      GreenNode::new(SyntaxKind(6), [GreenElement::from(shared.clone()), GreenElement::from(shared)])
    });
    ensure_eq(
      doubled,
      Err(GreenError::ElementCountOverflow {
        accumulated: usize::MAX,
        below_child: usize::MAX.saturating_sub(1),
      }),
      "a node whose element count is not representable must be rejected",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn child_iteration_is_exact_double_ended_and_fused() -> Result<(), TestError> {
    let root = mixed_root()?;
    let mut children = root.children();
    ensure_eq(children.len(), 3, "the exact-size iterator must report all children").map(drop)?;
    ensure_eq(
      children.size_hint(),
      (3, Some(3)),
      "the child iterator must expose an exact initial size hint",
    )
    .map(drop)?;
    ensure_eq(
      children.clone().count(),
      3,
      "counting a cloned iterator must consume exactly its remaining children",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        children.clone().nth(1).map(GreenElementRef::to_owned),
        "the middle child must be addressable by nth",
      )?
      .kind(),
      SyntaxKind(3),
      "nth must preserve source-order child selection",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        children.clone().last().map(GreenElementRef::to_owned),
        "the final child must be addressable by last",
      )?
      .kind(),
      SyntaxKind(2),
      "last must select the source-order final child",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        children.clone().nth_back(1).map(GreenElementRef::to_owned),
        "the middle child must be addressable from the back",
      )?
      .kind(),
      SyntaxKind(3),
      "nth_back must preserve reverse source-order selection",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(children.next().map(GreenElementRef::to_owned), "the first child must exist")?.kind(),
      SyntaxKind(1),
      "forward iteration must begin with the first token",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(children.next_back().map(GreenElementRef::to_owned), "the final child must exist")?.kind(),
      SyntaxKind(2),
      "reverse iteration must begin with the final token",
    )
    .map(drop)?;
    ensure_eq(children.len(), 1, "mixed-direction iteration must update the exact length").map(drop)?;
    let _middle = ensure_some(children.next().map(GreenElementRef::to_owned), "the middle child must remain")?;
    ensure_eq(
      children.next().map(GreenElementRef::to_owned),
      None,
      "an exhausted iterator must stay empty",
    )
    .map(drop)?;
    ensure_eq(
      children.next_back().map(GreenElementRef::to_owned),
      None,
      "a fused iterator must stay empty from either end",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn functional_child_edits_preserve_order_and_allocations() -> Result<(), TestError> {
    let first = token(1, "a")?;
    let insertion = token(1, "c")?;
    let root = node(0, [first.clone().into(), token(1, "b")?.into()])?;

    let replaced = ensure_ok(
      root.replace_child(1, GreenElement::from(insertion.clone())),
      "a same-kind replacement must succeed",
    )?;
    ensure_eq(replaced.to_string(), "ac".to_owned(), "replacement must preserve order").map(drop)?;
    ensure_that(
      (
        ensure_some(
          replaced.children().next().map(GreenElementRef::to_owned),
          "the unchanged first child must exist",
        )?,
        GreenElement::from(first),
      ),
      "replacement must retain the unchanged child's allocation",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;

    let inserted = ensure_ok(
      root.insert_child(2, GreenElement::from(insertion.clone())),
      "insertion at the child-count boundary must succeed",
    )?;
    ensure_eq(inserted.to_string(), "abc".to_owned(), "insertion must preserve caller order").map(drop)?;
    let removed = ensure_ok(root.remove_child(0), "an existing child must be removable")?;
    ensure_eq(removed.to_string(), "b".to_owned(), "removal must retain the unaffected suffix").map(drop)?;
    let spliced = ensure_ok(
      root.splice_children(0..2, [GreenElement::from(insertion)]),
      "a complete range replacement must succeed",
    )?;
    ensure_eq(spliced.to_string(), "c".to_owned(), "splice must replace the complete range").map(drop)?;
    ensure_eq(root.to_string(), "ab".to_owned(), "functional edits must leave the source reusable").map(drop)?;
    ensure_that((root, replaced), "a changed node must receive a new allocation", |pair| {
      !pair.0.ptr_eq(&pair.1)
    })
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn functional_child_edits_validate_before_rebuilding() -> Result<(), TestError> {
    let insertion = token(1, "c")?;
    let root = node(0, [token(1, "a")?.into(), token(1, "b")?.into()])?;
    let wrong_kind = ensure_eq(
      root.replace_child(0, GreenElement::from(token(9, "x")?)),
      Err(GreenError::KindMismatch {
        expected: SyntaxKind(1),
        actual:   SyntaxKind(9),
      }),
      "replacement kind mismatch must be rejected before rebuilding",
    )?;
    let missing_replacement = ensure_eq(
      root.replace_child(2, GreenElement::from(insertion.clone())),
      Err(GreenError::ChildIndexOutOfBounds {
        index:       2,
        child_count: 2,
      }),
      "replacement must reject the end index",
    )?;
    let out_of_bounds_insertion = ensure_eq(
      root.insert_child(3, GreenElement::from(insertion)),
      Err(GreenError::ChildIndexOutOfBounds {
        index:       3,
        child_count: 2,
      }),
      "insertion must reject indices beyond the end",
    )?;
    let missing_removal = ensure_eq(
      root.remove_child(2),
      Err(GreenError::ChildIndexOutOfBounds {
        index:       2,
        child_count: 2,
      }),
      "removal must reject the end index",
    )?;
    let reversed_splice = ensure_eq(
      root.splice_children(
        Range {
          start: 2, end: 1
        },
        iter::empty(),
      ),
      Err(GreenError::InvalidChildRange {
        start:       2,
        end:         1,
        child_count: 2,
      }),
      "a reversed splice must be rejected first",
    )?;
    let out_of_bounds_splice = ensure_eq(
      root.splice_children(0..3, iter::empty()),
      Err(GreenError::InvalidChildRange {
        start:       0,
        end:         3,
        child_count: 2,
      }),
      "an out-of-bounds splice must be rejected",
    )?;
    ensure_eq(
      root.to_string(),
      "ab".to_owned(),
      "all rejected edits must leave the source unchanged",
    )
    .map(|final_check| {
      (
        wrong_kind, missing_replacement, out_of_bounds_insertion, missing_removal, reversed_splice, out_of_bounds_splice, final_check,
      )
    })
    .map(drop)
    .map_err(TestError::from)
  }

  /// Build a deeply nested tree without recursive fixture construction.
  fn deep_tree(depth: usize) -> Result<GreenNode, ResultFailure<GreenError>> {
    let mut current = node(4, [GreenElement::from(token(1, "x")?)])?;
    for _ in 0..depth {
      current = node(4, [GreenElement::from(current)])?;
    }
    Ok(current)
  }

  #[test]
  fn structural_equality_hashing_and_display_are_iterative() -> Result<(), TestError> {
    let first = deep_tree(2_048)?;
    let second = deep_tree(2_048)?;
    ensure_that(
      (first.clone(), second.clone()),
      "independent deep trees must not share their root allocation",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_eq(
      first.clone(),
      second.clone(),
      "independent equivalent deep trees must compare structurally",
    )
    .map(drop)?;
    ensure_eq(first.to_string(), "x".to_owned(), "deep display must reach the leaf iteratively").map(drop)?;
    let mut first_hash = DefaultHasher::new();
    first.hash(&mut first_hash);
    let mut second_hash = DefaultHasher::new();
    second.hash(&mut second_hash);
    ensure_eq(
      first_hash.finish(),
      second_hash.finish(),
      "equivalent deep trees must produce equal iterative structural hashes",
    )
    .map(drop)?;
    ensure_ne(
      first.clone(),
      node(4, [GreenElement::from(token(1, "y")?)])?,
      "different deep-tree text must compare unequal",
    )
    .map(drop)?;
    ensure_ne(
      node(4, [GreenElement::from(token(1, "x")?)])?,
      node(5, [GreenElement::from(token(1, "x")?)])?,
      "different node kinds must compare unequal before descending",
    )
    .map(drop)?;
    ensure_ne(
      node(4, [GreenElement::from(token(1, "x")?)])?,
      node(4, iter::empty())?,
      "different child counts must compare unequal before pairing children",
    )
    .map(drop)?;
    ensure_ne(
      node(4, [GreenElement::from(token(1, "x")?)])?,
      node(4, [GreenElement::from(node(1, iter::empty())?)])?,
      "a node and token at the same child position must compare unequal",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn green_representation_stays_within_locked_word_sizes() -> Result<(), TestError> {
    ensure_one_word::<GreenNode>("a green node handle must remain one machine word").map(drop)?;
    let two_words = ensure_some(size_of::<usize>().checked_mul(2), "two machine words must be representable")?;
    ensure_that(
      (size_of::<GreenChild>(), two_words),
      "an offset-bearing green child must fit within two machine words",
      |&(actual, maximum)| actual <= maximum,
    )
    .map(drop)?;
    ensure_that(
      (size_of::<GreenNodeHead>(), 24),
      "a node header with its stored hash and element count must stay within 24 bytes",
      |&(actual, maximum)| actual <= maximum,
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
