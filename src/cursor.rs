//! Implementation of the cursors -- API for convenient access to syntax trees.
//!
//! Functional programmers will recognize that this module implements a zipper
//! for a purely functional (green) tree.
//!
//! A cursor node (`SyntaxNode`) points to a `GreenNode` and a parent
//! `SyntaxNode`. This allows cursor to provide iteration over both ancestors
//! and descendants, as well as cheap access to the absolute offset of the node in
//! file.
use std::convert::Infallible;
use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;
use std::ops::Range;

use countme::Count;
use triomphe::AllocError;
use triomphe::Arc;

use crate::Direction;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::SyntaxText;
use crate::TextRange;
use crate::TextSize;
use crate::TokenAtOffset;
use crate::WalkEvent;
use crate::green::GreenElementRef;
use crate::green::GreenNodeData;
use crate::green::GreenTokenData;
use crate::green::SyntaxKind;
use crate::strict::TraversalError;
use crate::utility_types::syntax_element_methods;

mod editor;
mod error;
pub use self::editor::EditError;
pub use self::editor::EditorElementId;
pub use self::editor::EditorNodeId;
pub use self::editor::EditorTokenId;
pub use self::editor::SpliceOutcome;
pub use self::editor::SyntaxEditor;
pub use self::error::CursorError;
pub use self::error::RangeError;

/// A node or token at a particular position in an immutable tree.
pub type SyntaxElement = NodeOrToken<SyntaxNode, SyntaxToken>;

/// Allocation policy for a cursor reached through a validated green child.
trait CursorStorage {
  /// Failure visible to this caller.
  type Error;
  /// Share a fully initialized position.
  fn allocate<T>(position: T) -> Result<Arc<T>, Self::Error>;
}

/// Ordinary upstream allocation semantics.
struct Direct;

impl CursorStorage for Direct {
  type Error = Infallible;

  fn allocate<T>(position: T) -> Result<Arc<T>, Self::Error> {
    Ok(Arc::new(position))
  }
}

/// Recoverable cursor allocation for checked navigation.
struct Checked;

impl CursorStorage for Checked {
  type Error = CursorError;

  fn allocate<T>(position: T) -> Result<Arc<T>, Self::Error> {
    Arc::try_new(position).map_err(|AllocError| CursorError::AllocationFailed)
  }
}

/// A direct operation cannot report an allocation error.
pub(crate) fn direct<T>(result: Result<T, Infallible>) -> T {
  match result {
    Ok(output) => output,
    Err(never) => match never {},
  }
}

/// An immutable node with an absolute offset and a shared path to its root.
#[derive(Clone)]
pub struct SyntaxNode {
  /// Green node and position on the path.
  data: Arc<NodeData>,
}

/// A leaf or an attached trivia token.
#[derive(Clone, Debug)]
pub struct SyntaxToken {
  /// Token position and owning element.
  data: Arc<TokenData>,
}

/// Record an immutable cursor position with its specific parent and green types.
/// Keeping distinct records lets node destruction detach its ancestors iteratively.
macro_rules! cursor_record {
  ($record:ident, $cursor:ty, $green:ty, $parent:ty) => {
    /// Green allocation and the path to this occurrence.
    #[derive(Debug)]
    struct $record {
      /// Shared immutable contents.
      green:  $green,
      /// Immediate owner, absent only at the tree root.
      parent: $parent,
      /// Child slot or position in the owning token's trivia.
      index:  usize,
      /// Absolute offset including leading trivia.
      offset: TextSize,
      /// Number of live cursors of this kind.
      _count: Count<$cursor>,
    }

    impl $record {
      /// Assemble the position before choosing a fallible or ordinary allocation.
      #[allow(
        clippy::single_call_fn,
        reason = "The cursor record constructor initializes allocation accounting and position fields together for each cursor kind."
      )]
      fn new(green: $green, parent: $parent, index: usize, offset: TextSize) -> Self {
        Self {
          green,
          parent,
          index,
          offset,
          _count: Count::new(),
        }
      }
    }
  };
}

cursor_record!(NodeData, SyntaxNode, GreenNode, Option<SyntaxNode>);
cursor_record!(TokenData, SyntaxToken, GreenToken, SyntaxElement);

impl NodeData {
  /// A root has no parent and starts at byte zero.
  fn root(green: GreenNode) -> Self {
    Self::new(green, None, 0, TextSize::default())
  }
}

impl Drop for NodeData {
  /// Release unique ancestors iteratively. Shared ancestors keep their own paths.
  fn drop(&mut self) {
    let mut parent = self.parent.take();
    while let Some(mut node) = parent {
      parent = Arc::get_mut(&mut node.data).and_then(|ancestor| ancestor.parent.take());
    }
  }
}

impl TokenData {
  /// The immediate owner when this is an attached trivia token.
  fn parent_token(&self) -> Option<SyntaxToken> {
    self.parent.as_token().cloned()
  }

  /// Find the enclosing syntax node, skipping token owners.
  fn containing_node(&self) -> &SyntaxNode {
    let mut parent = &self.parent;
    loop {
      match *parent {
        NodeOrToken::Node(ref node) => return node,
        NodeOrToken::Token(ref token) => parent = &token.data.parent,
      }
    }
  }

  /// Whether the token occurs in the leading half of its owner's trivia.
  fn in_leading_trivia(&self) -> Option<bool> {
    self
      .parent
      .as_token()
      .map(|owner| self.index < owner.green().leading_trivia().len())
  }
}

/// Find the adjacent position in a source-ordered sequence.
pub(crate) const fn adjacent(index: usize, direction: Direction) -> Option<usize> {
  match direction {
    Direction::Next => index.checked_add(1),
    Direction::Prev => index.checked_sub(1),
  }
}

/// Walk all sibling elements in one direction, starting at the supplied position.
fn sibling_elements(start: SyntaxElement, direction: Direction) -> impl Iterator<Item = SyntaxElement> {
  iter::successors(Some(start), move |element| match direction {
    Direction::Next => element.next_sibling_or_token(),
    Direction::Prev => element.prev_sibling_or_token(),
  })
}

/// A path replacement must retain the parser's kind at the selected slot.
fn check_replacement(expected: SyntaxKind, actual: SyntaxKind) -> Result<(), GreenError> {
  if expected == actual {
    Ok(())
  } else {
    Err(GreenError::KindMismatch {
      expected,
      actual,
    })
  }
}

/// Find the nearest token outside a subtree, skipping empty siblings.
fn adjacent_token<A: CursorStorage>(mut current: SyntaxElement, direction: Direction) -> Result<Option<SyntaxToken>, A::Error> {
  loop {
    let Some(parent) = current.parent() else { return Ok(None) };
    let sibling = current
      .index()
      .and_then(|slot| adjacent(slot, direction))
      .map(|slot| parent.element_at_with::<A>(slot))
      .transpose()?
      .flatten();
    if let Some(next) = sibling {
      let token = match next {
        NodeOrToken::Node(ref branch) => branch.boundary_token::<A>(direction)?,
        NodeOrToken::Token(leaf) => return Ok(Some(leaf)),
      };
      if token.is_some() {
        return Ok(token);
      }
      current = next;
    } else {
      current = parent.into();
    }
  }
}

impl SyntaxNode {
  /// Attach a root cursor at the start of the green tree.
  #[must_use]
  pub fn new_root(green: GreenNode) -> Self {
    Self {
      data: Arc::new(NodeData::root(green)),
    }
  }

  /// Allocate a root after a checked edit or parse.
  ///
  /// # Errors
  ///
  /// Returns [`CursorError::AllocationFailed`] if allocating the cursor fails.
  pub fn try_new_root(green: GreenNode) -> Result<Self, CursorError> {
    let root = Checked::allocate(NodeData::root(green))?;
    Ok(Self {
      data: root
    })
  }

  /// Place a borrowed subtree at one slot of its enclosing node.
  fn new_child<A: CursorStorage>(green: &GreenNodeData, parent: Self, index: usize, offset: TextSize) -> Result<Self, A::Error> {
    Ok(Self {
      data: A::allocate(NodeData::new(green.to_owned(), Some(parent), index, offset))?,
    })
  }

  /// Create an independent root sharing the selected green subtree.
  #[must_use]
  pub fn clone_subtree(&self) -> Self {
    Self::new_root(self.green().to_owned())
  }

  /// A cursor identifies one green allocation and absolute byte offset.
  fn key(&self) -> (*const (), TextSize) {
    (self.green().identity(), self.offset())
  }

  /// Rebuild just the ancestor path from the replacement to the root.
  ///
  /// # Panics
  ///
  /// Panics on a kind mismatch or an unrepresentable tree width.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream node replacement requires a complete tree even though the replacement can have the wrong kind."
  )]
  pub fn replace_with(&self, replacement: GreenNode) -> GreenNode {
    self.try_replace_with(replacement).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Rebuild only the ancestor path, preserving the original tree on failure.
  ///
  /// # Errors
  ///
  /// Rejects kind changes and reports any failed ancestor reconstruction.
  pub fn try_replace_with(&self, replacement: GreenNode) -> Result<GreenNode, GreenError> {
    check_replacement(self.kind(), replacement.kind())?;
    let mut rebuilt = replacement;
    let mut current = self;
    while let Some(parent) = current.data.parent.as_ref() {
      let slot = current.index();
      rebuilt = parent.green().try_replace_child(slot, rebuilt.into())?;
      current = parent;
    }
    Ok(rebuilt)
  }

  /// Raw kind of this node.
  #[inline]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.green().kind()
  }

  /// First byte of this subtree in the containing tree.
  #[inline]
  fn offset(&self) -> TextSize {
    self.data.offset
  }

  /// Absolute range including trivia.
  #[inline]
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    TextRange::at(self.offset(), self.green().text_len())
  }

  /// Absolute range between the outer nontrivia tokens.
  #[must_use]
  pub fn text_range_without_outer_trivia(&self) -> TextRange {
    match (self.first_non_trivia_token(), self.last_non_trivia_token()) {
      (Some(first), Some(last)) => TextRange::new(first.text_range().start(), last.text_range().end()),
      _ => TextRange::empty(self.offset()),
    }
  }

  /// Child position, or zero for the root.
  #[inline]
  #[must_use]
  pub fn index(&self) -> usize {
    self.data.index
  }

  /// View the full text of this subtree.
  #[inline]
  #[must_use]
  pub fn text(&self) -> SyntaxText {
    SyntaxText::new(self.clone(), self.text_range())
  }

  /// View the text between the outer nontrivia tokens.
  #[must_use]
  pub fn text_without_outer_trivia(&self) -> SyntaxText {
    SyntaxText::new(self.clone(), self.text_range_without_outer_trivia())
  }

  /// Borrow the node in the immutable tree.
  #[inline]
  #[must_use]
  pub fn green(&self) -> &GreenNodeData {
    &self.data.green
  }

  /// Immediate parent, if present.
  #[inline]
  #[must_use]
  pub fn parent(&self) -> Option<Self> {
    self.data.parent.clone()
  }

  /// Visit this node and then its ancestors.
  #[inline]
  pub fn ancestors(&self) -> impl Iterator<Item = Self> + use<> {
    iter::successors(Some(self.clone()), Self::parent)
  }

  /// Follow the parent links to the root.
  #[inline]
  #[must_use]
  pub fn tree_top(&self) -> Self {
    let mut current = self;
    while let Some(parent) = current.data.parent.as_ref() {
      current = parent;
    }
    current.clone()
  }

  /// Iterate over direct child nodes.
  #[inline]
  #[must_use]
  pub fn children(&self) -> SyntaxNodeChildren {
    SyntaxNodeChildren {
      slots: ChildSlots::new(self.clone()),
    }
  }

  /// Iterate over all direct children in source order.
  #[inline]
  #[must_use]
  pub fn children_with_tokens(&self) -> SyntaxElementChildren {
    SyntaxElementChildren {
      slots: ChildSlots::new(self.clone()),
    }
  }

  /// Look up the direct child in a slot, including token positions.
  fn element_at(&self, index: usize) -> Option<SyntaxElement> {
    direct(self.element_at_with::<Direct>(index))
  }

  /// Materialize exactly one child. A recorded offset lies within the validated parent width.
  fn element_at_with<A: CursorStorage>(&self, index: usize) -> Result<Option<SyntaxElement>, A::Error> {
    self
      .green()
      .child_at(index)
      .map(|(relative, child)| SyntaxElement::new::<A>(child, self.clone(), index, TextRange::at(self.offset(), relative).end()))
      .transpose()
  }

  /// Fetch a direct child without confusing allocation failure with an absent slot.
  pub(crate) fn try_element_at(&self, index: usize) -> Result<Option<SyntaxElement>, CursorError> {
    self.element_at_with::<Checked>(index)
  }

  /// Select a node, skipping leaf slots in either direction.
  fn child_from(&self, index: usize, direction: Direction) -> Option<Self> {
    direct(self.child_from_with::<Direct>(index, direction))
  }

  /// Skip leaf records before allocating the selected node.
  fn child_from_with<A: CursorStorage>(&self, index: usize, direction: Direction) -> Result<Option<Self>, A::Error> {
    let mut remaining = Some(index);
    while let Some(slot) = remaining {
      let Some((relative, child)) = self.green().child_at(slot) else {
        break;
      };
      if let Some(green) = child.into_node() {
        let offset = TextRange::at(self.offset(), relative).end();
        return Self::new_child::<A>(green, self.clone(), slot, offset).map(Some);
      }
      remaining = adjacent(slot, direction);
    }
    Ok(None)
  }

  /// Checked sibling and child navigation share the same node selection.
  pub(crate) fn try_child_from(&self, index: usize, direction: Direction) -> Result<Option<Self>, CursorError> {
    self.child_from_with::<Checked>(index, direction)
  }

  /// First direct node, skipping tokens.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Preorder descent and the child iterator both start with the first direct node."
  )]
  pub fn first_child(&self) -> Option<Self> {
    self.child_from(0, Direction::Next)
  }
  /// Last direct node, skipping tokens.
  #[must_use]
  pub fn last_child(&self) -> Option<Self> {
    self.child_from(self.green().children().len().checked_sub(1)?, Direction::Prev)
  }

  /// First direct child of either kind.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Raw cursor consumers and mixed preorder both need the first slot regardless of kind."
  )]
  pub fn first_child_or_token(&self) -> Option<SyntaxElement> {
    self.element_at(0)
  }
  /// Last direct child of either kind.
  #[must_use]
  pub fn last_child_or_token(&self) -> Option<SyntaxElement> {
    self.element_at(self.green().children().len().checked_sub(1)?)
  }

  /// Next sibling node, skipping tokens.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Raw preorder advances to the next node while skipping intervening token slots."
  )]
  pub fn next_sibling(&self) -> Option<Self> {
    self
      .data
      .parent
      .as_ref()?
      .child_from(self.index().checked_add(1)?, Direction::Next)
  }
  /// Previous sibling node, skipping tokens.
  #[must_use]
  pub fn prev_sibling(&self) -> Option<Self> {
    self
      .data
      .parent
      .as_ref()?
      .child_from(self.index().checked_sub(1)?, Direction::Prev)
  }

  /// Next adjacent node or token.
  #[must_use]
  pub fn next_sibling_or_token(&self) -> Option<SyntaxElement> {
    self.data.parent.as_ref()?.element_at(self.index().checked_add(1)?)
  }
  /// Previous adjacent node or token.
  #[must_use]
  pub fn prev_sibling_or_token(&self) -> Option<SyntaxElement> {
    self.data.parent.as_ref()?.element_at(self.index().checked_sub(1)?)
  }

  /// First token including any leading trivia.
  pub fn first_token(&self) -> Option<SyntaxToken> {
    self.first_non_trivia_token().map(SyntaxToken::first_token_including_trivia)
  }

  /// Last token including any trailing trivia.
  pub fn last_token(&self) -> Option<SyntaxToken> {
    self.last_non_trivia_token().map(SyntaxToken::last_token_including_trivia)
  }

  /// First token in this subtree, excluding attached trivia.
  #[must_use]
  pub fn first_non_trivia_token(&self) -> Option<SyntaxToken> {
    direct(self.boundary_token::<Direct>(Direction::Next))
  }

  /// Last token in this subtree, excluding attached trivia.
  #[must_use]
  pub fn last_non_trivia_token(&self) -> Option<SyntaxToken> {
    direct(self.boundary_token::<Direct>(Direction::Prev))
  }

  /// Descend toward the requested boundary and step around empty subtrees.
  fn boundary_token<A: CursorStorage>(&self, direction: Direction) -> Result<Option<SyntaxToken>, A::Error> {
    let mut current = self.clone();
    loop {
      let index = match direction {
        Direction::Next => Some(0),
        Direction::Prev => current.green().children().len().checked_sub(1),
      };
      let mut candidate = index.map(|slot| current.element_at_with::<A>(slot)).transpose()?.flatten();
      while candidate.is_none()
        && !Arc::ptr_eq(&current.data, &self.data)
        && let Some(parent) = current.parent()
      {
        candidate = adjacent(current.index(), direction)
          .map(|slot| parent.element_at_with::<A>(slot))
          .transpose()?
          .flatten();
        current = parent;
      }
      match candidate {
        Some(NodeOrToken::Node(node)) => current = node,
        Some(NodeOrToken::Token(token)) => return Ok(Some(token)),
        None => return Ok(None),
      }
    }
  }

  /// First nontrivia token beyond this subtree.
  #[must_use]
  pub fn next_non_trivia_token(&self) -> Option<SyntaxToken> {
    direct(adjacent_token::<Direct>(self.clone().into(), Direction::Next))
  }
  /// Last nontrivia token before this subtree.
  #[must_use]
  pub fn prev_non_trivia_token(&self) -> Option<SyntaxToken> {
    direct(adjacent_token::<Direct>(self.clone().into(), Direction::Prev))
  }

  /// Trivia immediately before the subtree.
  pub fn trivia_before(&self) -> impl DoubleEndedIterator<Item = SyntaxToken> + use<> {
    self.first_non_trivia_token().map(|it| it.trivia_before()).into_iter().flatten()
  }

  /// Trivia immediately after the subtree.
  pub fn trivia_after(&self) -> impl DoubleEndedIterator<Item = SyntaxToken> + use<> {
    self.last_non_trivia_token().map(|it| it.trivia_after()).into_iter().flatten()
  }

  #[inline]
  /// Walk sibling nodes starting with this node.
  pub fn siblings(&self, direction: Direction) -> impl Iterator<Item = Self> + use<> {
    iter::successors(Some(self.clone()), move |node| match direction {
      Direction::Next => node.next_sibling(),
      Direction::Prev => node.prev_sibling(),
    })
  }

  #[inline]
  /// Walk adjacent siblings starting with this node.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = SyntaxElement> + use<> {
    sibling_elements(self.clone().into(), direction)
  }

  #[inline]
  /// Visit the nodes in this subtree in preorder.
  pub fn descendants(&self) -> impl Iterator<Item = Self> + use<> {
    self.preorder().filter_map(WalkEvent::into_enter)
  }

  #[inline]
  /// Visit all elements of this subtree in preorder.
  pub fn descendants_with_tokens(&self) -> impl Iterator<Item = SyntaxElement> + use<> {
    self.preorder_with_tokens().filter_map(WalkEvent::into_enter)
  }

  #[inline]
  /// Enter and leave every node of this subtree.
  #[must_use]
  pub fn preorder(&self) -> Preorder {
    Preorder {
      walk: Walk::new(self.clone()),
    }
  }

  #[inline]
  /// Enter and leave each node and token of this subtree.
  #[must_use]
  pub fn preorder_with_tokens(&self) -> PreorderWithTokens {
    PreorderWithTokens {
      walk: Walk::new(self.clone().into()),
    }
  }

  /// Find the tokens touching an absolute offset.
  ///
  /// # Panics
  ///
  /// Panics if the offset lies outside the node's inclusive bounds.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream rejects offsets outside this node and reserves an empty token result for valid empty locations."
  )]
  pub fn token_at_offset(&self, offset: TextSize) -> TokenAtOffset<SyntaxToken> {
    self.try_token_at_offset(offset).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Find the nonempty tokens touching a validated source offset.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::OffsetOutOfBounds`] outside the inclusive node interval.
  pub fn try_token_at_offset(&self, offset: TextSize) -> Result<TokenAtOffset<SyntaxToken>, RangeError> {
    let range = self.text_range();
    if !range.contains_inclusive(offset) {
      return Err(RangeError::OffsetOutOfBounds {
        offset,
        valid: range,
      });
    }
    let left = offset
      .checked_sub(1.into())
      .map(|byte| self.token_covering_byte(byte))
      .transpose()?
      .flatten();
    if left.as_ref().is_some_and(|token| token.text_range().contains(offset)) {
      return Ok(left.map_or(TokenAtOffset::None, TokenAtOffset::Single));
    }
    Ok(match (left, self.token_covering_byte(offset)?) {
      (Some(before), Some(after)) => TokenAtOffset::Between(before, after),
      (Some(only), None) | (None, Some(only)) => TokenAtOffset::Single(only),
      (None, None) => TokenAtOffset::None,
    })
  }

  /// Follow the unique positive-width path without visiting unrelated siblings.
  fn token_covering_byte(&self, byte: TextSize) -> Result<Option<SyntaxToken>, CursorError> {
    if !self.text_range().contains(byte) {
      return Ok(None);
    }
    let range = TextRange::at(byte, 1.into());
    let mut current = self.clone();
    loop {
      match current.try_child_or_token_at_range(range)? {
        Some(NodeOrToken::Node(next)) => current = next,
        Some(NodeOrToken::Token(token)) => return Ok(Some(token)),
        None => return Ok(None),
      }
    }
  }

  /// Deepest element containing the absolute range.
  ///
  /// # Panics
  ///
  /// Panics if the requested range extends beyond this node.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream requires an enclosing element and rejects ranges outside this subtree."
  )]
  pub fn covering_element(&self, range: TextRange) -> SyntaxElement {
    self.try_covering_element(range).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Find the deepest enclosing element inside the requested subtree.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::RangeOutOfBounds`] if any byte is outside this node.
  pub fn try_covering_element(&self, range: TextRange) -> Result<SyntaxElement, RangeError> {
    let valid = self.text_range();
    if !valid.contains_range(range) {
      return Err(RangeError::RangeOutOfBounds {
        requested: range,
        valid,
      });
    }
    let mut current = self.clone();
    while let Some(child) = current.try_child_or_token_at_range(range)? {
      match child {
        NodeOrToken::Node(node) => current = node,
        NodeOrToken::Token(_) => return Ok(child),
      }
    }
    Ok(current.into())
  }

  /// Direct child or attached trivia covering the absolute range.
  #[must_use]
  pub fn child_or_token_at_range(&self, range: TextRange) -> Option<SyntaxElement> {
    direct(self.child_at_range_with::<Direct>(range))
  }

  /// Look up a direct child or attached trivia by absolute range.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation. A missing child produces `Ok(None)`.
  pub fn try_child_or_token_at_range(&self, range: TextRange) -> Result<Option<SyntaxElement>, CursorError> {
    self.child_at_range_with::<Checked>(range)
  }

  /// Resolve boundary ties before allocating an attached trivia cursor.
  fn child_at_range_with<A: CursorStorage>(&self, range: TextRange) -> Result<Option<SyntaxElement>, A::Error> {
    let Some((index, relative, green)) = range
      .checked_sub(self.offset())
      .and_then(|span| self.green().child_at_range(span))
    else {
      return Ok(None);
    };
    let offset = TextRange::at(self.offset(), relative).end();
    let child = SyntaxElement::new::<A>(green, self.clone(), index, offset)?;
    match child {
      NodeOrToken::Token(token) => token.covering::<A>(range).map(|found| found.map(SyntaxElement::from)),
      NodeOrToken::Node(_) => Ok(Some(child)),
    }
  }
}

impl SyntaxToken {
  /// Share the chosen token position after selection.
  fn attach<A: CursorStorage>(record: TokenData) -> Result<Self, A::Error> {
    Ok(Self {
      data: A::allocate(record)?,
    })
  }

  /// Prefer an ordinary token over its trivia, and nonempty pieces over zero-width candidates.
  fn covering<A: CursorStorage>(self, range: TextRange) -> Result<Option<Self>, A::Error> {
    let own = self.text_range();
    if !own.is_empty() && own.contains_range(range) {
      return Ok(Some(self));
    }
    let mut pieces = self
      .before()
      .chain(self.after())
      .filter(|piece| TextRange::at(piece.offset, piece.green.text_len()).contains_range(range));
    let first = pieces.next();
    let selected = match first {
      Some(piece) if piece.green.text_len() == TextSize::default() => pieces
        .find(|other| other.green.text_len() != TextSize::default())
        .or(Some(piece)),
      candidate => candidate,
    };
    if own.contains_range(range)
      && selected
        .as_ref()
        .is_none_or(|piece| piece.green.text_len() == TextSize::default())
    {
      return Ok(Some(self));
    }
    selected.map(Self::attach::<A>).transpose()
  }

  /// A trivia token has its own allocation and offset.
  fn key(&self) -> (*const (), TextSize) {
    (self.green().identity(), self.data.offset)
  }

  /// Rebuild the ancestor path after replacing this token.
  ///
  /// # Panics
  ///
  /// Panics when replacing attached trivia, changing the kind, or exceeding the source coordinate
  /// space.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream token replacement must return a complete root and rejects incompatible leaves."
  )]
  pub fn replace_with(&self, replacement: GreenToken) -> GreenNode {
    self.try_replace_with(replacement).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Replace a leaf occupying a child slot and reconstruct its ancestors.
  ///
  /// # Errors
  ///
  /// Rejects kind changes and attached trivia before rebuilding the parent.
  pub fn try_replace_with(&self, replacement: GreenToken) -> Result<GreenNode, GreenError> {
    check_replacement(self.kind(), replacement.kind())?;
    let slot = self.index().ok_or(GreenError::AttachedTrivia)?;
    let parent = self.data.containing_node();
    let new_parent = parent.green().try_replace_child(slot, replacement.into())?;
    parent.try_replace_with(new_parent)
  }

  /// Whether this leaf belongs to another token.
  #[inline]
  #[must_use]
  pub fn is_trivia(&self) -> bool {
    self.data.parent.as_token().is_some()
  }

  /// Raw kind of this token.
  #[inline]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.green().kind()
  }

  /// Range of the token text excluding attached trivia.
  #[inline]
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    let relative = self.green().text_range();
    let start = TextRange::at(self.data.offset, relative.start()).end();
    TextRange::at(start, relative.len())
  }

  /// Range of the entire token including attached trivia.
  #[inline]
  #[must_use]
  pub fn text_range_including_trivia(&self) -> TextRange {
    TextRange::at(self.data.offset, self.green().text_len_including_trivia())
  }

  /// Child slot in the enclosing node. Attached trivia has no child slot.
  #[inline]
  #[must_use]
  pub fn index(&self) -> Option<usize> {
    (!self.is_trivia()).then_some(self.data.index)
  }

  /// Borrow the text of this token.
  #[inline]
  #[must_use]
  pub fn text(&self) -> &str {
    self.green().text()
  }

  /// Render all text owned by this token.
  #[must_use]
  pub fn text_including_trivia(&self) -> String {
    self.green().to_string()
  }

  /// Borrow the green token.
  #[inline]
  #[must_use]
  pub fn green(&self) -> &GreenTokenData {
    &self.data.green
  }

  /// Nearest enclosing node.
  #[inline]
  #[must_use]
  pub fn parent(&self) -> Option<SyntaxNode> {
    self
      .data
      .parent
      .as_node()
      .or_else(|| self.data.parent.as_token()?.data.parent.as_node())
      .cloned()
  }

  /// Visit the enclosing node and its ancestors.
  #[inline]
  pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode> + use<> {
    iter::successors(self.parent(), SyntaxNode::parent)
  }

  /// Find the node enclosing the tokens adjacent to this trivia.
  #[must_use]
  pub fn owning_node(&self) -> Option<SyntaxNode> {
    if !self.is_trivia() {
      return self.parent();
    }
    match (self.prev_non_trivia_token(), self.next_non_trivia_token()) {
      (Some(prev), Some(next)) => prev.ancestors().find(|it| it.text_range().contains_range(next.text_range())),
      (Some(other), None) | (None, Some(other)) => other.ancestors().last(),
      (None, None) => None,
    }
  }

  /// Root containing this token.
  #[inline]
  #[must_use]
  pub fn tree_top(&self) -> SyntaxNode {
    self.data.containing_node().tree_top()
  }

  /// Next immediate sibling, if the token occupies a child slot.
  #[must_use]
  pub fn next_sibling_or_token(&self) -> Option<SyntaxElement> {
    self.data.parent.as_node()?.element_at(self.data.index.checked_add(1)?)
  }
  /// Previous immediate sibling, if the token occupies a child slot.
  #[must_use]
  pub fn prev_sibling_or_token(&self) -> Option<SyntaxElement> {
    self.data.parent.as_node()?.element_at(self.data.index.checked_sub(1)?)
  }

  #[inline]
  /// Walk adjacent siblings starting with this token.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = SyntaxElement> + use<> {
    sibling_elements(self.clone().into(), direction)
  }

  /// Next token in source order including trivia.
  #[must_use]
  pub fn next_token(&self) -> Option<Self> {
    if let (Some(leading), Some(owner)) = (self.data.in_leading_trivia(), self.data.parent_token()) {
      let index = self.data.index.checked_add(1)?;
      return if leading {
        owner.leading_trivia().nth(index).or(Some(owner))
      } else {
        let before = owner.green().leading_trivia().len();
        owner
          .trailing_trivia()
          .nth(index.checked_sub(before)?)
          .or_else(|| owner.next_non_trivia_token().map(Self::first_token_including_trivia))
      };
    }
    self
      .trailing_trivia()
      .next()
      .or_else(|| self.next_non_trivia_token().map(Self::first_token_including_trivia))
  }
  /// Previous token in source order including trivia.
  #[must_use]
  pub fn prev_token(&self) -> Option<Self> {
    if let (Some(leading), Some(owner)) = (self.data.in_leading_trivia(), self.data.parent_token()) {
      let index = self.data.index.checked_sub(1);
      return if leading {
        index
          .and_then(|it| owner.leading_trivia().nth(it))
          .or_else(|| owner.prev_non_trivia_token().map(Self::last_token_including_trivia))
      } else {
        let before = owner.green().leading_trivia().len();
        index
          .and_then(|it| owner.trailing_trivia().nth(it.checked_sub(before)?))
          .or(Some(owner))
      };
    }
    self
      .leading_trivia()
      .next_back()
      .or_else(|| self.prev_non_trivia_token().map(Self::last_token_including_trivia))
  }

  /// Next token in source order excluding attached trivia.
  #[must_use]
  pub fn next_non_trivia_token(&self) -> Option<Self> {
    direct(self.adjacent_non_trivia::<Direct>(Direction::Next))
  }

  /// Previous token in source order excluding attached trivia.
  #[must_use]
  pub fn prev_non_trivia_token(&self) -> Option<Self> {
    direct(self.adjacent_non_trivia::<Direct>(Direction::Prev))
  }

  /// From trivia, walk toward the owner or past it according to its side.
  fn adjacent_non_trivia<A: CursorStorage>(&self, direction: Direction) -> Result<Option<Self>, A::Error> {
    match self.data.in_leading_trivia() {
      Some(leading) if leading == (direction == Direction::Next) => Ok(self.data.parent_token()),
      Some(_) => adjacent_token::<A>(self.data.parent.clone(), direction),
      None => adjacent_token::<A>(self.clone().into(), direction),
    }
  }

  /// Validate the owning leaf before walking the two lists on the chosen boundary.
  pub(crate) fn try_trivia(&self, direction: Direction) -> Result<impl Iterator<Item = Result<Self, CursorError>> + use<>, CursorError> {
    if self.is_trivia() {
      return Err(CursorError::AttachedTrivia);
    }
    let mut pieces = self.boundary_trivia::<Checked>(direction)?;
    let mut failed = false;
    Ok(iter::from_fn(move || {
      if failed {
        return None;
      }
      let step = Self::attach::<Checked>(pieces.next()?);
      failed = step.is_err();
      Some(step)
    }))
  }

  /// Join the trailing pieces of the left token with the leading pieces of the right token.
  fn boundary_trivia<A: CursorStorage>(
    &self,
    direction: Direction,
  ) -> Result<impl DoubleEndedIterator<Item = TokenData> + use<A>, A::Error> {
    let neighbor = self.adjacent_non_trivia::<A>(direction)?;
    let (before, after) = match direction {
      Direction::Prev => (neighbor.as_ref().map(Self::after), Some(self.before())),
      Direction::Next => (Some(self.after()), neighbor.as_ref().map(Self::before)),
    };
    Ok(before.into_iter().chain(after).flatten())
  }

  /// Apply the debug-only precondition shared by the two upstream trivia queries.
  #[allow(
    clippy::disallowed_macros,
    reason = "Upstream checks the ordinary-token precondition only in debug builds."
  )]
  #[track_caller]
  fn upstream_trivia(&self, direction: Direction) -> impl DoubleEndedIterator<Item = Self> + use<> {
    debug_assert!(!self.is_trivia(), "{} is defined for non-trivia tokens", match direction {
      Direction::Prev => "trivia_before",
      Direction::Next => "trivia_after",
    });
    direct(self.boundary_trivia::<Direct>(direction)).map(|piece| direct(Self::attach::<Direct>(piece)))
  }

  /// Trivia between the previous token and this ordinary token.
  ///
  /// # Panics
  ///
  /// A debug build rejects an attached token as the right endpoint.
  pub fn trivia_before(&self) -> impl DoubleEndedIterator<Item = Self> + use<> {
    self.upstream_trivia(Direction::Prev)
  }

  /// Trivia between this token and the next one.
  ///
  /// # Panics
  ///
  /// In debug builds, panics if this token is itself trivia.
  pub fn trivia_after(&self) -> impl DoubleEndedIterator<Item = Self> + use<> {
    self.upstream_trivia(Direction::Next)
  }

  /// Start of the token's full source extent.
  fn first_token_including_trivia(self) -> Self {
    let first = self.leading_trivia().next();
    first.unwrap_or(self)
  }
  /// End of the token's full source extent.
  fn last_token_including_trivia(self) -> Self {
    let last = self.trailing_trivia().next_back();
    last.unwrap_or(self)
  }

  /// Trivia attached to the start of this token.
  pub fn leading_trivia(&self) -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator + use<> {
    self.before().map(|piece| direct(Self::attach::<Direct>(piece)))
  }

  /// Positions before the plain token text.
  #[allow(
    clippy::single_call_fn,
    reason = "Leading trivia iterators and inter-token boundaries share the same initial byte and index ranges."
  )]
  fn before(&self) -> Trivia {
    Trivia {
      owner:   self.clone(),
      pieces:  GreenTokenData::leading_trivia,
      indices: 0..self.green().leading_trivia().len(),
      base:    0,
      bytes:   self.data.offset..self.text_range().start(),
    }
  }

  /// Trivia attached to the end of this token.
  pub fn trailing_trivia(&self) -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator + use<> {
    self.after().map(|piece| direct(Self::attach::<Direct>(piece)))
  }

  /// Positions following the plain token text.
  #[allow(
    clippy::single_call_fn,
    reason = "Trailing trivia iterators and inter-token boundaries share the same byte range and leading index adjustment."
  )]
  fn after(&self) -> Trivia {
    Trivia {
      owner:   self.clone(),
      pieces:  GreenTokenData::trailing_trivia,
      indices: 0..self.green().trailing_trivia().len(),
      base:    self.green().leading_trivia().len(),
      bytes:   self.text_range().end()..self.text_range_including_trivia().end(),
    }
  }
}

/// Independent front and back byte boundaries make mixed-direction walks linear.
struct Trivia {
  /// Token carrying these pieces.
  owner:   SyntaxToken,
  /// Select the leading or trailing slice from the shared token.
  pieces:  fn(&GreenTokenData) -> &[GreenToken],
  /// Remaining positions in the selected slice.
  indices: Range<usize>,
  /// Number of preceding pieces from the other slice.
  base:    usize,
  /// Source extent not yet yielded.
  bytes:   Range<TextSize>,
}

impl Iterator for Trivia {
  type Item = TokenData;

  fn next(&mut self) -> Option<Self::Item> {
    let index = self.indices.next()?;
    let token = (self.pieces)(self.owner.green()).get(index)?;
    let offset = self.bytes.start;
    self.bytes.start = offset.checked_add(token.text_len())?;
    Some(TokenData::new(
      token.clone(),
      self.owner.clone().into(),
      self.base.checked_add(index)?,
      offset,
    ))
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    self.indices.size_hint()
  }
}

impl DoubleEndedIterator for Trivia {
  fn next_back(&mut self) -> Option<Self::Item> {
    let index = self.indices.next_back()?;
    let token = (self.pieces)(self.owner.green()).get(index)?;
    self.bytes.end = self.bytes.end.checked_sub(token.text_len())?;
    Some(TokenData::new(
      token.clone(),
      self.owner.clone().into(),
      self.base.checked_add(index)?,
      self.bytes.end,
    ))
  }
}

impl ExactSizeIterator for Trivia {}

impl SyntaxElement {
  /// Attach a green element at an absolute byte position.
  fn new<A: CursorStorage>(element: GreenElementRef<'_>, parent: SyntaxNode, index: usize, offset: TextSize) -> Result<Self, A::Error> {
    match element {
      NodeOrToken::Node(node) => SyntaxNode::new_child::<A>(node, parent, index, offset).map(Self::Node),
      NodeOrToken::Token(token) => {
        SyntaxToken::attach::<A>(TokenData::new(token.to_owned(), parent.into(), index, offset)).map(Self::Token)
      }
    }
  }

  syntax_element_methods!(SyntaxKind);

  /// First token including trivia.
  #[must_use]
  pub fn first_token(&self) -> Option<SyntaxToken> {
    self.first_non_trivia_token().map(SyntaxToken::first_token_including_trivia)
  }

  /// Last token including trivia.
  #[must_use]
  pub fn last_token(&self) -> Option<SyntaxToken> {
    self.last_non_trivia_token().map(SyntaxToken::last_token_including_trivia)
  }
}

// region: impls

/// Both cursor families compare and hash the same pair of allocation and byte offset.
macro_rules! cursor_identity {
  ($cursor:ty) => {
    impl PartialEq for $cursor {
      fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
      }
    }
    impl Eq for $cursor {}
    impl Hash for $cursor {
      fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
      }
    }
  };
}

cursor_identity!(SyntaxNode);
cursor_identity!(SyntaxToken);

impl fmt::Debug for SyntaxNode {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("SyntaxNode")
      .field("kind", &self.kind())
      .field("text_range", &self.text_range())
      .finish()
  }
}

impl fmt::Display for SyntaxNode {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.text().fmt(f)
  }
}

impl fmt::Display for SyntaxToken {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(self.green(), f)
  }
}

impl From<SyntaxNode> for SyntaxElement {
  #[inline]
  fn from(node: SyntaxNode) -> Self {
    Self::Node(node)
  }
}

impl From<SyntaxToken> for SyntaxElement {
  #[inline]
  fn from(token: SyntaxToken) -> Self {
    Self::Token(token)
  }
}

// endregion

// region: iterators

/// A position in a parent's immutable child list. Both cursor policies defer
/// allocation until the caller actually requests the next item.
#[derive(Clone, Debug)]
pub(crate) struct ChildSlots {
  /// Keeps the green child list and parent chain alive.
  parent: SyntaxNode,
  /// Taking the slot before a fallible step makes both exhaustion and errors terminal.
  next:   Option<usize>,
}

impl ChildSlots {
  /// Begin at the first physical slot, even in an empty node.
  pub(crate) const fn new(parent: SyntaxNode) -> Self {
    Self {
      parent,
      next: Some(0),
    }
  }

  /// Node-only traversal advances past skipped tokens as well as the selected node.
  fn next_node<A: CursorStorage>(&mut self) -> Option<Result<SyntaxNode, A::Error>> {
    let child = self
      .parent
      .child_from_with::<A>(self.next.take()?, Direction::Next)
      .transpose()?;
    if let Ok(ref node) = child {
      self.next = node.index().checked_add(1);
    }
    Some(child)
  }

  /// A mixed traversal visits every slot exactly once.
  fn next_element<A: CursorStorage>(&mut self) -> Option<Result<SyntaxElement, A::Error>> {
    let slot = self.next.take()?;
    let child = self.parent.element_at_with::<A>(slot).transpose()?;
    if child.is_ok() {
      self.next = slot.checked_add(1);
    }
    Some(child)
  }

  /// Retain the actual failed step for a checked node iterator.
  pub(crate) fn try_node(&mut self) -> Option<Result<SyntaxNode, CursorError>> {
    self.next_node::<Checked>()
  }

  /// Retain the actual failed step for a checked mixed iterator.
  pub(crate) fn try_element(&mut self) -> Option<Result<SyntaxElement, CursorError>> {
    self.next_element::<Checked>()
  }
}

/// Direct child nodes.
#[derive(Clone, Debug)]
pub struct SyntaxNodeChildren {
  /// Direct node selection.
  slots: ChildSlots,
}

impl Iterator for SyntaxNodeChildren {
  type Item = SyntaxNode;
  fn next(&mut self) -> Option<SyntaxNode> {
    self.slots.next_node::<Direct>().map(direct)
  }
}

#[derive(Clone, Debug)]
/// Direct child nodes and tokens.
pub struct SyntaxElementChildren {
  /// Direct child selection, including tokens.
  slots: ChildSlots,
}

impl Iterator for SyntaxElementChildren {
  type Item = SyntaxElement;
  fn next(&mut self) -> Option<SyntaxElement> {
    self.slots.next_element::<Direct>().map(direct)
  }
}

/// Shared preorder state for traversals with and without token visits.
#[derive(Debug, Clone)]
pub(crate) struct Walk<T> {
  /// Stop after leaving this subtree.
  start:        T,
  /// Last emitted event. Once started, absence means traversal has stopped.
  previous:     Option<WalkEvent<T>>,
  /// No cursor allocation is needed until the caller advances beyond the root.
  started:      bool,
  /// The caller requested an immediate leave.
  skip_subtree: bool,
}

impl<T: Clone + Eq> Walk<T> {
  /// Begin by entering the selected root.
  pub(crate) const fn new(start: T) -> Self {
    Self {
      start,
      previous: None,
      started: false,
      skip_subtree: false,
    }
  }

  /// Check the event before recording a skip, so invalid requests do not change traversal.
  pub(crate) fn request_skip(&mut self, is_branch: impl FnOnce(&T) -> bool) -> Result<(), TraversalError> {
    let Some(WalkEvent::Enter(ref current)) = self.previous else {
      return Err(TraversalError::NoNodeSubtree);
    };
    if !is_branch(current) {
      return Err(TraversalError::NoNodeSubtree);
    }
    if self.skip_subtree {
      return Err(TraversalError::SkipAlreadyRequested);
    }
    self.skip_subtree = true;
    Ok(())
  }

  /// Compute the next event only on demand. Taking the current event before a
  /// fallible descent makes a failed step terminal without losing its predecessor.
  pub(crate) fn advance<E>(
    &mut self,
    child: impl FnOnce(&T) -> Result<Option<T>, E>,
    sibling: impl FnOnce(&T) -> Result<Option<T>, E>,
    parent: impl Fn(&T) -> Option<T>,
  ) -> Result<Option<WalkEvent<T>>, E> {
    let next = match self.previous.take() {
      None if !self.started => Some(WalkEvent::Enter(self.start.clone())),
      None => None,
      Some(WalkEvent::Enter(node)) if self.skip_subtree => Some(WalkEvent::Leave(node)),
      Some(WalkEvent::Enter(node)) => Some(child(&node)?.map_or(WalkEvent::Leave(node), WalkEvent::Enter)),
      Some(WalkEvent::Leave(node)) if node == self.start => None,
      Some(WalkEvent::Leave(node)) => sibling(&node)?
        .map(WalkEvent::Enter)
        .or_else(|| parent(&node).map(WalkEvent::Leave)),
    };
    self.started = true;
    self.skip_subtree = false;
    self.previous.clone_from(&next);
    Ok(next)
  }
}

/// Enter and leave events for nodes.
#[derive(Debug, Clone)]
pub struct Preorder {
  /// Traversal restricted to nodes.
  walk: Walk<SyntaxNode>,
}

impl Preorder {
  /// Skip the children of the node just entered.
  pub const fn skip_subtree(&mut self) {
    self.walk.skip_subtree = true;
  }
}

impl Iterator for Preorder {
  type Item = WalkEvent<SyntaxNode>;

  fn next(&mut self) -> Option<WalkEvent<SyntaxNode>> {
    direct(
      self
        .walk
        .advance(|node| Ok(node.first_child()), |node| Ok(node.next_sibling()), SyntaxNode::parent),
    )
  }
}

#[derive(Debug, Clone)]
/// Enter and leave events for nodes and tokens.
pub struct PreorderWithTokens {
  /// Traversal over both element kinds.
  walk: Walk<SyntaxElement>,
}

impl PreorderWithTokens {
  /// Skip the children of the node just entered.
  pub const fn skip_subtree(&mut self) {
    self.walk.skip_subtree = true;
  }
}

impl Iterator for PreorderWithTokens {
  type Item = WalkEvent<SyntaxElement>;

  fn next(&mut self) -> Option<WalkEvent<SyntaxElement>> {
    direct(self.walk.advance(
      |element| Ok(element.as_node().and_then(SyntaxNode::first_child_or_token)),
      |element| Ok(element.next_sibling_or_token()),
      |element| element.parent().map(SyntaxElement::from),
    ))
  }
}
// endregion

#[cfg(test)]
mod tests {
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::RangeError;
  use super::SyntaxNode;
  use crate::GreenError;
  use crate::GreenNodeBuilder;
  use crate::GreenToken;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::WalkEvent;

  #[test]
  fn failed_descent_is_reported_once_after_the_enter_event() -> Result<(), PredicateFailure<SyntaxNode>> {
    let root = source_tree();
    let mut walk = super::Walk::new(root.clone());
    let mut advance = || {
      walk.advance(
        |_| Err(super::CursorError::AllocationFailed),
        |node| Ok(node.next_sibling()),
        SyntaxNode::parent,
      )
    };
    ensure_that(
      root,
      "a failed cursor cannot be mistaken for a leaf or restart the walk",
      |source| {
        matches!(advance(), Ok(Some(WalkEvent::Enter(node))) if node == *source)
          && matches!(advance(), Err(super::CursorError::AllocationFailed))
          && matches!(advance(), Ok(None))
      },
    )
    .map(drop)
  }

  /// An empty sibling, one token with multibyte trivia, and a final leaf.
  fn source_tree() -> SyntaxNode {
    let mut builder = GreenNodeBuilder::new();
    let space = SyntaxKind(4);
    builder.start_node(SyntaxKind(0));
    builder.start_node(SyntaxKind(1));
    builder.finish_node();
    builder.start_node(SyntaxKind(2));
    builder.token_with_trivia(SyntaxKind(3), "x", [(space, "\u{3bb}"), (space, " ")], [
      (space, "\n"),
      (space, "\u{754c}"),
    ]);
    builder.finish_node();
    builder.token(SyntaxKind(5), "z");
    builder.finish_node();
    SyntaxNode::new_root(builder.finish())
  }

  #[test]
  fn locate_trivia_and_both_sides_of_token_boundaries() -> Result<(), PredicateFailure<SyntaxNode>> {
    ensure_that(
      source_tree(),
      "skip empty siblings and retain both leaves touching a byte boundary",
      |tree| {
        let at = |offset: u32| {
          tree
            .token_at_offset(offset.into())
            .map(|token| token.text().to_owned())
            .collect::<Vec<_>>()
        };
        at(0) == ["\u{3bb}"]
          && at(1) == ["\u{3bb}"]
          && at(2) == ["\u{3bb}", " "]
          && at(3) == [" ", "x"]
          && at(4) == ["x", "\n"]
          && at(5) == ["\n", "\u{754c}"]
          && at(8) == ["\u{754c}", "z"]
          && at(9) == ["z"]
          && tree.text_without_outer_trivia() == "x\n\u{754c}z"
      },
    )
    .map(drop)
  }

  #[test]
  fn checked_queries_and_replacements_preserve_invalid_inputs() -> Result<(), PredicateFailure<SyntaxNode>> {
    let tree = source_tree();
    let offset = 10.into();
    let requested = TextRange::empty(offset);
    let valid = tree.text_range();
    ensure_that(
      tree,
      "reject out-of-range coordinates, kind changes, and trivia replacements",
      |source| {
        let Some(owner) = source.first_non_trivia_token() else {
          return false;
        };
        let Some(trivia) = source.first_token() else { return false };
        source.try_token_at_offset(offset).err()
          == Some(RangeError::OffsetOutOfBounds {
            offset,
            valid,
          })
          && source.try_covering_element(requested)
            == Err(RangeError::RangeOutOfBounds {
              requested,
              valid,
            })
          && trivia.try_replace_with(GreenToken::new(trivia.kind(), " ")) == Err(GreenError::AttachedTrivia)
          && owner.try_replace_with(GreenToken::new(SyntaxKind(9), "y"))
            == Err(GreenError::KindMismatch {
              expected: owner.kind(),
              actual:   SyntaxKind(9),
            })
          && owner
            .try_replace_with(GreenToken::new(owner.kind(), "y"))
            .is_ok_and(|edited| edited.to_string() == "yz")
          && source.text() == "\u{3bb} x\n\u{754c}z"
      },
    )
    .map(drop)
  }

  #[test]
  fn mixed_direction_trivia_and_navigation_keep_absolute_offsets() -> Result<(), PredicateFailure<SyntaxNode>> {
    ensure_that(
      source_tree(),
      "consume each trivia piece once without losing its owner or position",
      |tree| {
        let Some(owner) = tree.first_non_trivia_token() else { return false };
        let mut before = owner.leading_trivia();
        let mut after = owner.trailing_trivia();
        before
          .next_back()
          .is_some_and(|token| token.text_range() == TextRange::new(2.into(), 3.into()) && token.next_token() == Some(owner.clone()))
          && before
            .next()
            .is_some_and(|token| token.prev_token().is_none() && token.tree_top() == *tree)
          && after
            .next()
            .is_some_and(|token| token.text_range() == TextRange::new(4.into(), 5.into()) && token.prev_token() == Some(owner.clone()))
          && after
            .next_back()
            .is_some_and(|token| (token.next_token(), token.parent()) == (tree.last_token(), owner.parent()))
          && before.len() == 0
          && after.len() == 0
      },
    )
    .map(drop)
  }

  #[test]
  fn skipping_subtrees_retains_leave_events_and_resumes_at_siblings() -> Result<(), PredicateFailure<SyntaxNode>> {
    let tree = source_tree();
    let mut walk = tree.preorder_with_tokens();
    let mut events = Vec::new();
    while let Some(event) = walk.next() {
      match event {
        WalkEvent::Enter(element) if element.kind() == SyntaxKind(2) => {
          events.push((true, element.kind().0));
          walk.skip_subtree();
        }
        WalkEvent::Enter(element) => events.push((true, element.kind().0)),
        WalkEvent::Leave(element) => events.push((false, element.kind().0)),
      }
    }
    let mut nodes = tree.preorder();
    let start = nodes.next();
    nodes.skip_subtree();
    ensure_that(tree, "skip children after enter and stop at the selected root", |source| {
      events
        == [
          (true, 0),
          (true, 1),
          (false, 1),
          (true, 2),
          (false, 2),
          (true, 5),
          (false, 5),
          (false, 0),
        ]
        && matches!(start, Some(WalkEvent::Enter(root)) if &root == source)
        && matches!(nodes.next(), Some(WalkEvent::Leave(root)) if &root == source)
        && nodes.next().is_none()
    })
    .map(drop)
  }
}
