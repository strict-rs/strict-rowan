//! Immutable raw cursors over structurally shared green trees.

use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;

use thiserror::Error;
use triomphe::AllocError;
use triomphe::Arc;

use crate::Direction;
use crate::GreenElement;
use crate::GreenNode;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::SyntaxText;
use crate::TextRange;
use crate::TextSize;
use crate::TokenAtOffset;
use crate::WalkEvent;
use crate::internal::cursor_data::SyntaxNodeData;
use crate::internal::cursor_data::SyntaxTokenData;
pub use crate::internal::cursor_editor::EditError;
pub use crate::internal::cursor_editor::EditorElementId;
pub use crate::internal::cursor_editor::EditorNodeId;
pub use crate::internal::cursor_editor::EditorTokenId;
pub use crate::internal::cursor_editor::SpliceOutcome;
pub use crate::internal::cursor_editor::SyntaxEditor;
pub use crate::internal::cursor_traversal::Preorder;
pub use crate::internal::cursor_traversal::PreorderWithTokens;
pub use crate::internal::cursor_traversal::SyntaxElementChildren;
pub use crate::internal::cursor_traversal::SyntaxElementChildrenByKind;
pub use crate::internal::cursor_traversal::SyntaxNodeChildren;
pub use crate::internal::cursor_traversal::SyntaxNodeChildrenByKind;
pub use crate::internal::cursor_traversal::TraversalError;
use crate::internal::debug;
use crate::internal::debug::DebugTarget;
use crate::internal::green::GreenChild;
use crate::internal::green::GreenError;
use crate::internal::green::SyntaxKind;
use crate::internal::storage::try_push;

/// A failed step to another position in a syntax tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CursorError {
  /// The cursor for the new position could not be allocated.
  #[error("syntax cursor allocation failed")]
  AllocationFailed,
  /// The absolute range of the new position is not representable.
  ///
  /// A tree built through this crate's constructors never has such a position.
  #[error("child offset overflow while adding {relative:?} to {parent:?}")]
  OffsetOverflow {
    /// Absolute offset of the parent node.
    parent:   TextSize,
    /// Offset of the child relative to its parent.
    relative: TextSize,
  },
}

/// A rejected source offset or text range, or a failed step while answering the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RangeError {
  /// The query could not move to another position in the tree.
  #[error(transparent)]
  Cursor(#[from] CursorError),
  /// An offset lies outside the valid closed query interval.
  #[error("offset {offset:?} is outside {valid:?}")]
  OffsetOutOfBounds {
    /// Rejected offset.
    offset: TextSize,
    /// Valid containing range.
    valid:  TextRange,
  },
  /// A range lies outside the valid containing range.
  #[error("range {requested:?} is outside {valid:?}")]
  RangeOutOfBounds {
    /// Rejected range.
    requested: TextRange,
    /// Valid containing range.
    valid:     TextRange,
  },
  /// Caller-provided range endpoints are reversed.
  #[error("range start {start:?} is after end {end:?}")]
  ReversedRange {
    /// Rejected start offset.
    start: TextSize,
    /// Rejected end offset.
    end:   TextSize,
  },
  /// A byte offset falls inside a UTF-8 code point.
  #[error("offset {offset:?} is not a UTF-8 character boundary")]
  NotCharBoundary {
    /// Rejected relative offset.
    offset: TextSize,
  },
  /// Translating a relative offset into an absolute offset overflowed.
  #[error("offset arithmetic overflow while adding {delta:?} to {base:?}")]
  OffsetArithmeticOverflow {
    /// Base offset.
    base:  TextSize,
    /// Relative delta.
    delta: TextSize,
  },
}

/// Top green root allocation and the complete child-index path below it.
type RootLocator = (GreenNode, Vec<usize>);

/// A raw node or token cursor.
pub type SyntaxElement = NodeOrToken<SyntaxNode, SyntaxToken>;

/// Immutable raw cursor pointing at a green node and its absolute source position.
#[derive(Clone)]
#[repr(transparent)]
pub struct SyntaxNode {
  /// Shared immutable red payload.
  pub(in crate::internal) payload: Arc<SyntaxNodeData>,
}

/// Immutable raw cursor pointing at a green token and its absolute source position.
#[derive(Clone)]
#[repr(transparent)]
pub struct SyntaxToken {
  /// Shared immutable red payload.
  pub(in crate::internal) payload: Arc<SyntaxTokenData>,
}

/// Fully owned description of one red child cursor.
struct ElementDescriptor {
  /// Parent node payload.
  parent: Arc<SyntaxNodeData>,
  /// Owned immutable green child.
  green:  GreenElement,
  /// Child index.
  index:  usize,
  /// Checked absolute range.
  range:  TextRange,
}

/// Fully owned description of one red node cursor.
struct NodeDescriptor {
  /// Parent node payload.
  parent: Arc<SyntaxNodeData>,
  /// Owned immutable green node.
  green:  GreenNode,
  /// Child index.
  index:  usize,
  /// Checked absolute range.
  range:  TextRange,
}

/// Compute the absolute range of a child from its parent's start and its own relative offset.
fn child_range(parent: &SyntaxNodeData, child: &GreenChild) -> Result<TextRange, CursorError> {
  let relative = child.rel_offset();
  let overflow = CursorError::OffsetOverflow {
    parent: parent.range.start(),
    relative,
  };
  let start = parent.range.start().checked_add(relative).ok_or(overflow)?;
  let end = start.checked_add(child.as_ref().text_len()).ok_or(overflow)?;
  Ok(TextRange::new(start, end))
}

/// Describe the direct child at `index`, or return `None` when there is no such child.
fn describe_child(parent: &Arc<SyntaxNodeData>, index: usize) -> Result<Option<ElementDescriptor>, CursorError> {
  let Some(child) = parent.green.child_records().get(index) else {
    return Ok(None);
  };
  Ok(Some(ElementDescriptor {
    parent: parent.clone(),
    green: child.as_ref().to_owned(),
    index,
    range: child_range(parent, child)?,
  }))
}

/// Describe the first candidate that is a node whose kind satisfies `matcher`.
///
/// Rejected candidates allocate nothing.
fn find_node_child<'a>(
  parent: &Arc<SyntaxNodeData>,
  mut candidates: impl Iterator<Item = (usize, &'a GreenChild)>,
  matcher: &impl Fn(SyntaxKind) -> bool,
) -> Result<Option<NodeDescriptor>, CursorError> {
  let selected = candidates.find_map(|(index, child)| match child.as_ref() {
    NodeOrToken::Node(green) if matcher(green.kind()) => Some((index, child, green)),
    NodeOrToken::Node(_) | NodeOrToken::Token(_) => None,
  });
  let Some((index, child, green)) = selected else {
    return Ok(None);
  };
  Ok(Some(NodeDescriptor {
    parent: parent.clone(),
    green: green.clone(),
    index,
    range: child_range(parent, child)?,
  }))
}

/// Describe one immediately adjacent element from shared node/token location metadata.
fn sibling_element_descriptor(
  parent: Option<&Arc<SyntaxNodeData>>,
  index: usize,
  direction: Direction,
) -> Result<Option<ElementDescriptor>, CursorError> {
  let sibling_index = match direction {
    Direction::Next => index.checked_add(1),
    Direction::Prev => index.checked_sub(1),
  };
  match parent.zip(sibling_index) {
    Some((shared_parent, adjacent)) => describe_child(shared_parent, adjacent),
    None => Ok(None),
  }
}

/// Allocate the cursor for a described element.
fn allocate_described(described: Result<Option<ElementDescriptor>, CursorError>) -> Result<Option<SyntaxElement>, CursorError> {
  described?.map(ElementDescriptor::into_element).transpose()
}

/// Allocate the cursor for a described node.
fn allocate_described_node(described: Result<Option<NodeDescriptor>, CursorError>) -> Result<Option<SyntaxNode>, CursorError> {
  described?.map(NodeDescriptor::into_node).transpose()
}

/// Find the first direct child at or after `start` whose kind satisfies `matcher`.
///
/// Rejected children allocate nothing.
fn find_child_from(
  parent: &Arc<SyntaxNodeData>,
  start: usize,
  matcher: &impl Fn(SyntaxKind) -> bool,
) -> Result<Option<SyntaxElement>, CursorError> {
  let selected = parent
    .green
    .child_records()
    .iter()
    .enumerate()
    .skip(start)
    .find(|&(_, child)| matcher(child.as_ref().kind()));
  match selected {
    Some((index, _)) => allocate_described(describe_child(parent, index)),
    None => Ok(None),
  }
}

/// Follow fallible steps from `first`. A failed step is yielded once and ends the iteration.
fn try_successors<Element>(
  first: Element,
  mut advance: impl FnMut(&Element) -> Result<Option<Element>, CursorError>,
) -> impl Iterator<Item = Result<Element, CursorError>> {
  iter::successors(Some(Ok(first)), move |step: &Result<Element, CursorError>| {
    step.as_ref().ok().and_then(|element| advance(element).transpose())
  })
}

/// Iterate over an element and all sibling elements in one direction.
fn sibling_elements(start: SyntaxElement, direction: Direction) -> impl Iterator<Item = Result<SyntaxElement, CursorError>> {
  try_successors(start, move |element| match direction {
    Direction::Next => element.next_sibling_or_token(),
    Direction::Prev => element.prev_sibling_or_token(),
  })
}

/// Test whether one direct child satisfies the deterministic range-selection rule.
#[allow(
  clippy::single_call_fn,
  reason = "This function holds the rule for choosing a child at a range boundary. A test calls it directly."
)]
fn query_selects_child(child_range: TextRange, query: TextRange) -> bool {
  if query.is_empty() {
    let offset = query.start();
    child_range.start() == offset || (child_range.start() < offset && offset < child_range.end())
  } else {
    child_range.contains_range(query)
  }
}

/// Validate a caller-provided absolute range before any query arithmetic.
fn validate_query_range(valid: TextRange, requested: TextRange) -> Result<(), RangeError> {
  if requested.start() > requested.end() {
    return Err(RangeError::ReversedRange {
      start: requested.start(),
      end:   requested.end(),
    });
  }
  if valid.contains_range(requested) {
    Ok(())
  } else {
    Err(RangeError::RangeOutOfBounds {
      requested,
      valid,
    })
  }
}

/// Find the next token in one source-order direction, skipping empty subtrees.
fn adjacent_token(mut current: SyntaxElement, direction: Direction) -> Result<Option<SyntaxToken>, CursorError> {
  loop {
    let adjacent = match direction {
      Direction::Next => current.next_sibling_or_token(),
      Direction::Prev => current.prev_sibling_or_token(),
    }?;
    let Some(sibling) = adjacent else {
      let Some(parent) = current.parent() else {
        return Ok(None);
      };
      current = SyntaxElement::from(parent);
      continue;
    };
    let token = match direction {
      Direction::Next => sibling.first_token(),
      Direction::Prev => sibling.last_token(),
    }?;
    if token.is_some() {
      return Ok(token);
    }
    current = sibling;
  }
}

/// Descend to the token nearest one edge of a subtree.
fn boundary_token(start: &SyntaxNode, direction: Direction) -> Result<Option<SyntaxToken>, CursorError> {
  let mut current = start.clone();
  loop {
    let edge = match direction {
      Direction::Next => current.first_child_or_token(),
      Direction::Prev => current.last_child_or_token(),
    }?;
    current = match edge {
      Some(NodeOrToken::Node(node)) => node,
      Some(NodeOrToken::Token(token)) => return Ok(Some(token)),
      None => return Ok(None),
    };
  }
}

/// Keep the element of an enter event and every failed step.
fn entered<Element>(step: Result<WalkEvent<Element>, CursorError>) -> Option<Result<Element, CursorError>> {
  match step {
    Ok(WalkEvent::Enter(element)) => Some(Ok(element)),
    Ok(WalkEvent::Leave(_)) => None,
    Err(error) => Some(Err(error)),
  }
}

/// Define the location accessors and element-sibling navigation shared by node and token cursors.
macro_rules! shared_cursor_methods {
  ($green:ty) => {
    /// Return this cursor's raw syntax kind.
    #[allow(
      clippy::single_call_fn,
      reason = "This public method returns the kind stored in the green tree."
    )]
    #[must_use]
    pub fn kind(&self) -> SyntaxKind {
      self.payload.green.kind()
    }

    /// Return this cursor's absolute source range.
    #[allow(
      clippy::single_call_fn,
      reason = "This public method returns the range that was checked when the cursor was created."
    )]
    #[must_use]
    pub fn text_range(&self) -> TextRange {
      self.payload.range
    }

    /// Return this cursor's index in its parent, or zero for a root.
    #[allow(
      clippy::single_call_fn,
      reason = "This public method returns the cursor's position among its siblings."
    )]
    #[must_use]
    pub fn index(&self) -> usize {
      self.payload.index
    }

    /// Borrow the immutable green handle represented by this cursor.
    #[must_use]
    pub fn green(&self) -> &$green {
      &self.payload.green
    }

    /// Return this cursor's parent node.
    #[allow(
      clippy::single_call_fn,
      reason = "This public method moves one level up the tree. Ancestor iteration calls it repeatedly."
    )]
    #[must_use]
    pub fn parent(&self) -> Option<SyntaxNode> {
      self.payload.parent.clone().map(|payload| SyntaxNode {
        payload,
      })
    }

    /// Describe the next direct sibling element.
    fn next_element_descriptor(&self) -> Result<Option<ElementDescriptor>, CursorError> {
      sibling_element_descriptor(self.payload.parent.as_ref(), self.payload.index, Direction::Next)
    }

    /// Iterate over this cursor and its sibling elements in `direction`.
    ///
    /// A failed step is yielded once and ends the iteration.
    pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = Result<SyntaxElement, CursorError>> + use<> {
      sibling_elements(SyntaxElement::from(self.clone()), direction)
    }

    /// Return the next direct sibling element.
    ///
    /// # Errors
    ///
    /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
    #[allow(
      clippy::single_call_fn,
      reason = "SyntaxElement::next_sibling_or_token calls this to move one element forward."
    )]
    pub fn next_sibling_or_token(&self) -> Result<Option<SyntaxElement>, CursorError> {
      allocate_described(self.next_element_descriptor())
    }

    /// Return the next sibling element whose kind satisfies `matcher`.
    ///
    /// # Errors
    ///
    /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
    pub fn next_sibling_or_token_by_kind(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<SyntaxElement>, CursorError> {
      match self.payload.parent.as_ref().zip(self.payload.index.checked_add(1)) {
        Some((parent, start)) => find_child_from(parent, start, matcher),
        None => Ok(None),
      }
    }

    /// Return the previous direct sibling element.
    ///
    /// # Errors
    ///
    /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
    #[allow(
      clippy::single_call_fn,
      reason = "SyntaxElement::prev_sibling_or_token calls this to move one element backward."
    )]
    pub fn prev_sibling_or_token(&self) -> Result<Option<SyntaxElement>, CursorError> {
      allocate_described(sibling_element_descriptor(
        self.payload.parent.as_ref(),
        self.payload.index,
        Direction::Prev,
      ))
    }
  };
}

/// Allocate one red payload, or report the failed allocation.
fn allocate_payload<Payload>(payload: Payload) -> Result<Arc<Payload>, CursorError> {
  Arc::try_new(payload).map_err(|AllocError| CursorError::AllocationFailed)
}

impl ElementDescriptor {
  /// Allocate the variant-specific immutable red payload.
  #[allow(
    clippy::single_call_fn,
    reason = "Element iteration also calls this method when a node follows a token or a token follows a node."
  )]
  fn into_element(self) -> Result<SyntaxElement, CursorError> {
    match self.green {
      NodeOrToken::Node(green) => SyntaxNode::allocate_element(self.parent, green, self.index, self.range),
      NodeOrToken::Token(green) => SyntaxToken::allocate_element(self.parent, green, self.index, self.range),
    }
  }
}

impl NodeDescriptor {
  /// Allocate the immutable red-node payload described by this value.
  #[allow(
    clippy::single_call_fn,
    reason = "Node iteration also calls this method when the current cursor is shared and cannot be reused."
  )]
  fn into_node(self) -> Result<SyntaxNode, CursorError> {
    allocate_payload(SyntaxNodeData {
      parent: Some(self.parent),
      green:  self.green,
      index:  self.index,
      range:  self.range,
    })
    .map(|payload| SyntaxNode {
      payload,
    })
  }
}

/// Variant-specific access required to reuse a unique red payload allocation.
trait ReusableCursor: Sized {
  /// Immutable green handle stored by the payload.
  type Green;
  /// Variant-specific immutable red payload.
  type Payload;

  /// Mutably borrow the shared payload handle.
  fn payload_mut(&mut self) -> &mut Arc<Self::Payload>;

  /// Replace uniquely borrowed payload fields with an adjacent location.
  fn update_payload(payload: &mut Self::Payload, parent: Arc<SyntaxNodeData>, green: Self::Green, index: usize, range: TextRange);

  /// Convert the cursor into the corresponding element variant.
  fn into_element(self) -> SyntaxElement;

  /// Allocate the corresponding element variant when the payload is shared.
  fn allocate_element(
    parent: Arc<SyntaxNodeData>,
    green: Self::Green,
    index: usize,
    range: TextRange,
  ) -> Result<SyntaxElement, CursorError>;
}

/// Implement the identical safe allocation-reuse protocol for both cursor variants.
macro_rules! implement_reusable_cursor {
  ($cursor:ident, $payload:ident, $green:ty, $variant:ident) => {
    impl ReusableCursor for $cursor {
      type Green = $green;
      type Payload = $payload;

      fn payload_mut(&mut self) -> &mut Arc<Self::Payload> {
        &mut self.payload
      }

      fn update_payload(payload: &mut Self::Payload, parent: Arc<SyntaxNodeData>, green: Self::Green, index: usize, range: TextRange) {
        payload.parent = Some(parent);
        payload.green = green;
        payload.index = index;
        payload.range = range;
      }

      fn into_element(self) -> SyntaxElement {
        NodeOrToken::$variant(self)
      }

      fn allocate_element(
        parent: Arc<SyntaxNodeData>,
        green: Self::Green,
        index: usize,
        range: TextRange,
      ) -> Result<SyntaxElement, CursorError> {
        allocate_payload($payload {
          parent: Some(parent),
          green,
          index,
          range,
        })
        .map(|payload| {
          NodeOrToken::$variant(Self {
            payload,
          })
        })
      }
    }
  };
}

implement_reusable_cursor!(SyntaxNode, SyntaxNodeData, GreenNode, Node);
implement_reusable_cursor!(SyntaxToken, SyntaxTokenData, GreenToken, Token);

/// Advance one same-variant cursor while reusing unique storage when possible.
fn reuse_cursor<Cursor>(
  mut cursor: Cursor,
  parent: Arc<SyntaxNodeData>,
  green: Cursor::Green,
  index: usize,
  range: TextRange,
) -> Result<SyntaxElement, CursorError>
where
  Cursor: ReusableCursor,
{
  match Arc::get_mut(cursor.payload_mut()) {
    Some(payload) => {
      Cursor::update_payload(payload, parent, green, index, range);
      Ok(cursor.into_element())
    }
    None => Cursor::allocate_element(parent, green, index, range),
  }
}

/// Advance an element cursor, retaining allocation reuse only within the same variant.
#[allow(
  clippy::single_call_fn,
  reason = "This function decides whether the next element can reuse the current allocation."
)]
fn advance_element(current: SyntaxElement, descriptor: ElementDescriptor) -> Result<SyntaxElement, CursorError> {
  let ElementDescriptor {
    parent,
    green,
    index,
    range,
  } = descriptor;
  match (current, green) {
    (NodeOrToken::Node(node), NodeOrToken::Node(green_node)) => reuse_cursor(node, parent, green_node, index, range),
    (NodeOrToken::Token(token), NodeOrToken::Token(green_token)) => reuse_cursor(token, parent, green_token, index, range),
    (previous, other_variant) => {
      drop(previous);
      ElementDescriptor {
        parent,
        green: other_variant,
        index,
        range,
      }
      .into_element()
    }
  }
}

impl SyntaxNode {
  /// Create a root cursor at absolute offset zero.
  ///
  /// # Errors
  ///
  /// Returns [`CursorError::AllocationFailed`] when the cursor cannot be allocated.
  pub fn new_root(green: GreenNode) -> Result<Self, CursorError> {
    let range = TextRange::up_to(green.text_len());
    allocate_payload(SyntaxNodeData {
      parent: None,
      green,
      index: 0,
      range,
    })
    .map(|payload| Self {
      payload,
    })
  }

  shared_cursor_methods!(GreenNode);

  /// Return a chunked text view over this subtree.
  #[must_use]
  pub fn text(&self) -> SyntaxText {
    SyntaxText::new(self.payload.green.clone())
  }

  /// Iterate over this node and all of its ancestors.
  pub fn ancestors(&self) -> impl Iterator<Item = Self> + use<> {
    iter::successors(Some(self.clone()), Self::parent)
  }

  /// Iterate over direct child nodes.
  #[must_use]
  pub fn children(&self) -> SyntaxNodeChildren {
    SyntaxNodeChildren::new(self.clone())
  }

  /// Iterate over direct child nodes and tokens.
  #[must_use]
  pub fn children_with_tokens(&self) -> SyntaxElementChildren {
    SyntaxElementChildren::new(self.clone())
  }

  /// Return the first direct child node.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "The child-node iterator calls this public method to find its first node."
  )]
  pub fn first_child(&self) -> Result<Option<Self>, CursorError> {
    self.first_child_by_kind(&|_kind| true)
  }

  /// Return the first direct child node whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child_by_kind(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<Self>, CursorError> {
    let children = self.payload.green.child_records().iter().enumerate();
    allocate_described_node(find_node_child(&self.payload, children, matcher))
  }

  /// Return the last direct child node.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn last_child(&self) -> Result<Option<Self>, CursorError> {
    let children = self.payload.green.child_records().iter().enumerate().rev();
    allocate_described_node(find_node_child(&self.payload, children, &|_kind| true))
  }

  /// Return the first direct child element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "The child-element iterator calls this public method to find its first node or token."
  )]
  pub fn first_child_or_token(&self) -> Result<Option<SyntaxElement>, CursorError> {
    allocate_described(describe_child(&self.payload, 0))
  }

  /// Return the first direct child element whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child_or_token_by_kind(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<SyntaxElement>, CursorError> {
    find_child_from(&self.payload, 0, matcher)
  }

  /// Return the last direct child element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn last_child_or_token(&self) -> Result<Option<SyntaxElement>, CursorError> {
    let Some(last_index) = self.payload.green.child_records().len().checked_sub(1) else {
      return Ok(None);
    };
    allocate_described(describe_child(&self.payload, last_index))
  }

  /// Describe the next sibling node whose kind satisfies `matcher`, skipping tokens.
  fn next_node_descriptor(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<NodeDescriptor>, CursorError> {
    let Some((parent, start)) = self.payload.parent.as_ref().zip(self.payload.index.checked_add(1)) else {
      return Ok(None);
    };
    let following = parent.green.child_records().iter().enumerate().skip(start);
    find_node_child(parent, following, matcher)
  }

  /// Consume and advance this cursor, reusing a uniquely owned payload when possible.
  #[allow(
    clippy::single_call_fn,
    reason = "The child-node iterator calls this to move to the next node and reuse its allocation."
  )]
  pub(in crate::internal) fn into_next_sibling(mut self) -> Result<Option<Self>, CursorError> {
    let Some(descriptor) = self.next_node_descriptor(&|_kind| true)? else {
      return Ok(None);
    };
    if let Some(payload) = Arc::get_mut(&mut self.payload) {
      payload.parent = Some(descriptor.parent);
      payload.green = descriptor.green;
      payload.index = descriptor.index;
      payload.range = descriptor.range;
      Ok(Some(self))
    } else {
      descriptor.into_node().map(Some)
    }
  }

  /// Return the next sibling node, skipping tokens.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling(&self) -> Result<Option<Self>, CursorError> {
    self.next_sibling_by_kind(&|_kind| true)
  }

  /// Return the next sibling node whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_by_kind(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<Self>, CursorError> {
    allocate_described_node(self.next_node_descriptor(matcher))
  }

  /// Return the previous sibling node, skipping tokens.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn prev_sibling(&self) -> Result<Option<Self>, CursorError> {
    let Some(parent) = self.payload.parent.as_ref() else {
      return Ok(None);
    };
    let preceding = parent.green.child_records().iter().enumerate().take(self.payload.index).rev();
    allocate_described_node(find_node_child(parent, preceding, &|_kind| true))
  }

  /// Return the leftmost token in this subtree.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "SyntaxElement::first_token calls this public method when the element is a node."
  )]
  pub fn first_token(&self) -> Result<Option<SyntaxToken>, CursorError> {
    boundary_token(self, Direction::Next)
  }

  /// Return the rightmost token in this subtree.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "SyntaxElement::last_token calls this public method when the element is a node."
  )]
  pub fn last_token(&self) -> Result<Option<SyntaxToken>, CursorError> {
    boundary_token(self, Direction::Prev)
  }

  /// Iterate over this node and its siblings in `direction`.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn siblings(&self, direction: Direction) -> impl Iterator<Item = Result<Self, CursorError>> + use<> {
    try_successors(self.clone(), move |node| match direction {
      Direction::Next => node.next_sibling(),
      Direction::Prev => node.prev_sibling(),
    })
  }

  /// Iterate over this node and every descendant node in preorder.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn descendants(&self) -> impl Iterator<Item = Result<Self, CursorError>> + use<> {
    self.preorder().filter_map(entered)
  }

  /// Iterate over this node and every descendant node or token in preorder.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn descendants_with_tokens(&self) -> impl Iterator<Item = Result<SyntaxElement, CursorError>> + use<> {
    self.preorder_with_tokens().filter_map(entered)
  }

  /// Traverse this subtree in node-only preorder.
  #[must_use]
  pub fn preorder(&self) -> Preorder {
    Preorder::new(self.clone())
  }

  /// Traverse this subtree in preorder including tokens.
  #[must_use]
  pub fn preorder_with_tokens(&self) -> PreorderWithTokens {
    PreorderWithTokens::new(self.clone())
  }

  /// Find the token or adjacent token pair touching an absolute offset.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::OffsetOutOfBounds`] when `offset` is outside this node's closed range,
  /// or [`RangeError::Cursor`] when a step through the tree fails.
  pub fn token_at_offset(&self, offset: TextSize) -> Result<TokenAtOffset<SyntaxToken>, RangeError> {
    let valid = self.text_range();
    if !valid.contains_inclusive(offset) {
      return Err(RangeError::OffsetOutOfBounds {
        offset,
        valid,
      });
    }
    if valid.is_empty() {
      return Ok(TokenAtOffset::None);
    }

    let mut touching = self
      .descendants_with_tokens()
      .filter_map(|step| step.map(NodeOrToken::into_token).transpose())
      .filter(|step| {
        step.as_ref().map_or(true, |token| {
          let token_range = token.text_range();
          !token_range.is_empty() && token_range.contains_inclusive(offset)
        })
      });
    let first = touching.next().transpose()?;
    let second = touching.next().transpose()?;
    Ok(match (first, second) {
      (None, _) => TokenAtOffset::None,
      (Some(token), None) => TokenAtOffset::Single(token),
      (Some(left), Some(right)) => TokenAtOffset::Between(left, right),
    })
  }

  /// Return the deepest descendant that fully contains an absolute range.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::RangeOutOfBounds`] when `range` is not contained by this node, or
  /// [`RangeError::Cursor`] when a step through the tree fails.
  pub fn covering_element(&self, range: TextRange) -> Result<SyntaxElement, RangeError> {
    let valid = self.text_range();
    validate_query_range(valid, range)?;
    let mut current = SyntaxElement::from(self.clone());
    loop {
      current = match current {
        NodeOrToken::Token(token) => return Ok(NodeOrToken::Token(token)),
        NodeOrToken::Node(node) => match node.child_or_token_at_range(range)? {
          Some(child) => child,
          None => return Ok(NodeOrToken::Node(node)),
        },
      };
    }
  }

  /// Return the direct child that fully contains an absolute range.
  ///
  /// Valid ranges spanning multiple children return `Ok(None)`. Empty internal boundaries are
  /// right-biased; an empty range at this node's end selects its last child.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::RangeOutOfBounds`] when `range` is not contained by this node, or
  /// [`RangeError::Cursor`] when the child's cursor cannot be created.
  pub fn child_or_token_at_range(&self, range: TextRange) -> Result<Option<SyntaxElement>, RangeError> {
    let valid = self.text_range();
    validate_query_range(valid, range)?;

    if range.is_empty() && range.start() == valid.end() {
      return Ok(self.last_child_or_token()?);
    }
    for step in self.children_with_tokens() {
      let child = step?;
      if query_selects_child(child.text_range(), range) {
        return Ok(Some(child));
      }
    }
    Ok(None)
  }

  /// Return an independent root cursor sharing this subtree's green allocation.
  ///
  /// # Errors
  ///
  /// Returns [`CursorError::AllocationFailed`] when the cursor cannot be allocated.
  pub fn clone_subtree(&self) -> Result<Self, CursorError> {
    Self::new_root(self.payload.green.clone())
  }

  /// Functionally replace this node and rebuild its ancestor spine.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::KindMismatch`] before rebuilding when `replacement` changes this node's
  /// kind, or propagates a green construction failure.
  pub fn replace_with(&self, replacement: GreenNode) -> Result<GreenNode, GreenError> {
    if replacement.kind() != self.kind() {
      return Err(GreenError::KindMismatch {
        expected: self.kind(),
        actual:   replacement.kind(),
      });
    }
    let mut current = self.clone();
    let mut rebuilt = replacement;
    while let Some(parent) = current.parent() {
      rebuilt = parent.green().replace_child(current.index(), GreenElement::from(rebuilt))?;
      current = parent;
    }
    Ok(rebuilt)
  }

  /// Return the top green root allocation and complete child-index path for editor lookup.
  pub(in crate::internal) fn root_locator(&self) -> Result<RootLocator, GreenError> {
    let mut current = self.clone();
    let mut path = Vec::new();
    while let Some(parent) = current.parent() {
      try_push(&mut path, current.index())?;
      current = parent;
    }
    path.reverse();
    Ok((current.green().clone(), path))
  }
}

impl SyntaxToken {
  shared_cursor_methods!(GreenToken);

  /// Borrow this token's exact UTF-8 text.
  #[must_use]
  pub fn text(&self) -> &str {
    self.payload.green.text()
  }

  /// Iterate over this token's parent and all higher ancestors.
  pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode> + use<> {
    iter::successors(self.parent(), SyntaxNode::parent)
  }

  /// Return the next token in source order.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn next_token(&self) -> Result<Option<Self>, CursorError> {
    adjacent_token(SyntaxElement::from(self.clone()), Direction::Next)
  }

  /// Return the previous token in source order.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn prev_token(&self) -> Result<Option<Self>, CursorError> {
    adjacent_token(SyntaxElement::from(self.clone()), Direction::Prev)
  }

  /// Functionally replace this token and rebuild its ancestor spine.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::KindMismatch`] before rebuilding when `replacement` changes this
  /// token's kind, or propagates a green construction failure.
  pub fn replace_with(&self, replacement: GreenToken) -> Result<GreenNode, GreenError> {
    if replacement.kind() != self.kind() {
      return Err(GreenError::KindMismatch {
        expected: self.kind(),
        actual:   replacement.kind(),
      });
    }
    let parent = self.parent().ok_or_else(|| GreenError::ChildIndexOutOfBounds {
      index:       self.index(),
      child_count: 0,
    })?;
    let rebuilt = parent.green().replace_child(self.index(), GreenElement::from(replacement))?;
    parent.replace_with(rebuilt)
  }

  /// Return the top green root allocation and complete child-index path for editor lookup.
  ///
  /// A token without a parent has no locator.
  pub(in crate::internal) fn root_locator(&self) -> Result<Option<RootLocator>, GreenError> {
    let Some(parent) = self.parent() else {
      return Ok(None);
    };
    let (root, mut path) = parent.root_locator()?;
    try_push(&mut path, self.index())?;
    Ok(Some((root, path)))
  }
}

impl SyntaxElement {
  /// Return this element's absolute source range.
  pub fn text_range(&self) -> TextRange {
    self.either(SyntaxNode::text_range, SyntaxToken::text_range)
  }

  /// Return this element's index in its parent, or zero for a root node.
  pub fn index(&self) -> usize {
    self.either(SyntaxNode::index, SyntaxToken::index)
  }

  /// Return this element's raw syntax kind.
  pub fn kind(&self) -> SyntaxKind {
    self.either(SyntaxNode::kind, SyntaxToken::kind)
  }

  /// Return this element's parent node.
  pub fn parent(&self) -> Option<SyntaxNode> {
    self.either(SyntaxNode::parent, SyntaxToken::parent)
  }

  /// Iterate over this node and its ancestors, or a token's parent ancestors.
  pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode> + use<> {
    let first = match *self {
      Self::Node(ref node) => Some(node.clone()),
      Self::Token(ref token) => token.parent(),
    };
    iter::successors(first, SyntaxNode::parent)
  }

  /// Return this element's leftmost token.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn first_token(&self) -> Result<Option<SyntaxToken>, CursorError> {
    self.either(SyntaxNode::first_token, |token| Ok(Some(token.clone())))
  }

  /// Return this element's rightmost token.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn last_token(&self) -> Result<Option<SyntaxToken>, CursorError> {
    self.either(SyntaxNode::last_token, |token| Ok(Some(token.clone())))
  }

  /// Return the next direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token(&self) -> Result<Option<Self>, CursorError> {
    self.either(SyntaxNode::next_sibling_or_token, SyntaxToken::next_sibling_or_token)
  }

  /// Consume and advance this element, reusing a same-variant uniquely owned payload when possible.
  #[allow(
    clippy::single_call_fn,
    reason = "The child-element iterator calls this to move to the next node or token."
  )]
  pub(in crate::internal) fn into_next_sibling_or_token(self) -> Result<Option<Self>, CursorError> {
    let described = match self {
      Self::Node(ref node) => node.next_element_descriptor(),
      Self::Token(ref token) => token.next_element_descriptor(),
    }?;
    described.map(|descriptor| advance_element(self, descriptor)).transpose()
  }

  /// Return the next sibling element whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token_by_kind(&self, matcher: &impl Fn(SyntaxKind) -> bool) -> Result<Option<Self>, CursorError> {
    self.either(
      |node| node.next_sibling_or_token_by_kind(matcher),
      |token| token.next_sibling_or_token_by_kind(matcher),
    )
  }

  /// Return the previous direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "This public method returns the previous sibling of a node or token."
  )]
  pub fn prev_sibling_or_token(&self) -> Result<Option<Self>, CursorError> {
    self.either(SyntaxNode::prev_sibling_or_token, SyntaxToken::prev_sibling_or_token)
  }

  /// Consume this cursor and retain only its immutable green handle.
  pub(in crate::internal) fn into_green(self) -> GreenElement {
    match self {
      Self::Node(node) => GreenElement::from(node.green().clone()),
      Self::Token(token) => GreenElement::from(token.green().clone()),
    }
  }
}

/// Compare and hash a cursor by green allocation and absolute offset.
macro_rules! implement_cursor_identity {
  ($cursor:ident) => {
    impl PartialEq for $cursor {
      fn eq(&self, other: &Self) -> bool {
        self.payload.range == other.payload.range && self.payload.green.ptr_eq(&other.payload.green)
      }
    }

    impl Eq for $cursor {}

    impl Hash for $cursor {
      fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
        self.payload.green.hash_identity(state);
        self.payload.range.hash(state);
      }
    }
  };
}

implement_cursor_identity!(SyntaxNode);
implement_cursor_identity!(SyntaxToken);

impl fmt::Debug for SyntaxNode {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    debug::write(DebugTarget::SyntaxNode(self), formatter)
  }
}

impl fmt::Display for SyntaxNode {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(self.green(), formatter)
  }
}

impl fmt::Debug for SyntaxToken {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    debug::write(DebugTarget::SyntaxToken(self), formatter)
  }
}

impl fmt::Display for SyntaxToken {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(self.text(), formatter)
  }
}

impl From<SyntaxNode> for SyntaxElement {
  fn from(node: SyntaxNode) -> Self {
    Self::Node(node)
  }
}

impl From<SyntaxToken> for SyntaxElement {
  fn from(token: SyntaxToken) -> Self {
    Self::Token(token)
  }
}

#[cfg(test)]
mod tests {
  /// Native offset query retained on both sides of a comparison.
  type OffsetQuery = Result<TokenAtOffset<SyntaxToken>, RangeError>;
  /// Native child range query retained on both sides of a comparison.
  type ChildRangeQuery = Result<Option<SyntaxElement>, RangeError>;
  /// Native covering query retained on both sides of a comparison.
  type CoveringQuery = Result<SyntaxElement, RangeError>;
  /// Native green replacement retained on both sides of a comparison.
  type GreenReplacement = Result<GreenNode, GreenError>;
  /// Native traversal trace retained on both sides of a comparison.
  type TraversalTrace = Vec<(bool, SyntaxKind)>;
  /// Native boundary tokens retained on both sides of a comparison.
  type BoundaryTokens = (Option<SyntaxToken>, Option<SyntaxToken>);
  /// Whether a child exists, or the failed step to it.
  type ChildPresence = Result<bool, CursorError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// The syntax-tree fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// A step through the fixture failed.
    #[error(transparent)]
    Step(#[from] CursorError),
    /// Native child presence or step failure mismatch.
    #[error(transparent)]
    ChildPresence(#[from] ComparisonFailure<ChildPresence, ChildPresence>),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native range assertion or fixture failure.
    #[error(transparent)]
    Range(#[from] ResultFailure<RangeError>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<SyntaxNode>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<SyntaxToken>),
    /// Native element assertion or fixture failure.
    #[error(transparent)]
    Element(#[from] OptionFailure<SyntaxElement>),
    /// Native green element assertion or fixture failure.
    #[error(transparent)]
    GreenElement(#[from] OptionFailure<GreenElement>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native optional node assertion or fixture failure.
    #[error(transparent)]
    OptionalNode(#[from] ComparisonFailure<Option<SyntaxNode>, Option<SyntaxNode>>),
    /// Native kinds assertion or fixture failure.
    #[error(transparent)]
    Kinds(#[from] ComparisonFailure<Vec<SyntaxKind>, Vec<SyntaxKind>>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native texts assertion or fixture failure.
    #[error(transparent)]
    Texts(#[from] ComparisonFailure<Vec<String>, Vec<String>>),
    /// Native offset tokens assertion or fixture failure.
    #[error(transparent)]
    OffsetTokens(#[from] ComparisonFailure<OffsetQuery, OffsetQuery>),
    /// Native optional element assertion or fixture failure.
    #[error(transparent)]
    OptionalElement(#[from] ComparisonFailure<Option<SyntaxElement>, Option<SyntaxElement>>),
    /// Native covered element assertion or fixture failure.
    #[error(transparent)]
    CoveredElement(#[from] ComparisonFailure<ChildRangeQuery, ChildRangeQuery>),
    /// Complete covering-element outcome.
    #[error(transparent)]
    CoveringElement(#[from] ComparisonFailure<CoveringQuery, CoveringQuery>),
    /// Native child-selection booleans for the four boundary cases.
    #[error(transparent)]
    Selection(#[from] ComparisonFailure<[bool; 4], [bool; 4]>),
    /// Native boundary assertion or fixture failure.
    #[error(transparent)]
    Boundary(#[from] ComparisonFailure<TokenAtOffset<SyntaxToken>, TokenAtOffset<SyntaxToken>>),
    /// Native node comparison assertion or fixture failure.
    #[error(transparent)]
    NodeComparison(#[from] ComparisonFailure<SyntaxNode, SyntaxNode>),
    /// Native token comparison assertion or fixture failure.
    #[error(transparent)]
    TokenComparison(#[from] ComparisonFailure<SyntaxToken, SyntaxToken>),
    /// Native hash assertion or fixture failure.
    #[error(transparent)]
    Hash(#[from] ComparisonFailure<u64, u64>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native replacement assertion or fixture failure.
    #[error(transparent)]
    Replacement(#[from] ComparisonFailure<GreenReplacement, GreenReplacement>),
    /// Native events assertion or fixture failure.
    #[error(transparent)]
    Events(#[from] ComparisonFailure<TraversalTrace, TraversalTrace>),
    /// Native range comparison assertion or fixture failure.
    #[error(transparent)]
    RangeComparison(#[from] ComparisonFailure<TextRange, TextRange>),
    /// Native boundary tokens assertion or fixture failure.
    #[error(transparent)]
    BoundaryTokens(#[from] ComparisonFailure<BoundaryTokens, BoundaryTokens>),
    /// Native optional token assertion or fixture failure.
    #[error(transparent)]
    OptionalToken(#[from] ComparisonFailure<Option<SyntaxToken>, Option<SyntaxToken>>),
    /// Native literal text assertion or fixture failure.
    #[error(transparent)]
    LiteralText(#[from] ComparisonFailure<String, &'static str>),
    /// Native green elements assertion or fixture failure.
    #[error(transparent)]
    GreenElements(#[from] PredicateFailure<(GreenElement, GreenElement)>),
    /// Native green nodes assertion or fixture failure.
    #[error(transparent)]
    GreenNodes(#[from] PredicateFailure<(GreenNode, GreenNode)>),
    /// Native text predicate assertion or fixture failure.
    #[error(transparent)]
    TextPredicate(#[from] PredicateFailure<String>),
  }

  use std::hash::Hash;
  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ne;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;
  use triomphe::Arc;

  use super::CursorError;
  use super::RangeError;
  use super::SyntaxElement;
  use super::SyntaxNode;
  use super::SyntaxToken;
  use super::describe_child;
  use super::query_selects_child;
  use super::sibling_elements;
  use crate::Direction;
  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::NodeOrToken;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::TextSize;
  use crate::TokenAtOffset;
  use crate::internal::cursor_data::SyntaxNodeData;
  use crate::internal::test_support::FixtureError;
  use crate::internal::test_support::ensure_one_word;
  use crate::internal::test_support::ensure_same_hash;
  use crate::internal::test_support::event_trace;
  use crate::internal::test_support::raw_root;

  /// Build a token fixture.
  fn token(kind: u16, text: &str) -> Result<GreenToken, ResultFailure<GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(kind), text), "the cursor token fixture must allocate")
  }

  /// Build a node fixture.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(GreenNode::new(SyntaxKind(kind), children), "the cursor node fixture must allocate")
  }

  /// Build the shared mixed tree used by cursor behavior tests.
  fn mixed_tree() -> Result<SyntaxNode, FixtureError> {
    let empty = node(4, iter::empty())?;
    let branch = node(2, [
      GreenElement::from(token(3, "\u{3b2}")?),
      GreenElement::from(empty.clone()),
      GreenElement::from(empty),
      GreenElement::from(token(1, "c")?),
    ])?;
    let root = node(0, [
      GreenElement::from(token(1, "a")?),
      GreenElement::from(branch),
      GreenElement::from(token(1, "d")?),
    ])?;
    raw_root(root)
  }

  /// Return source-order kind labels for elements, or the failed step.
  fn element_kinds(steps: impl IntoIterator<Item = Result<SyntaxElement, CursorError>>) -> Result<Vec<SyntaxKind>, CursorError> {
    steps.into_iter().map(|step| step.map(|element| element.kind())).collect()
  }

  #[test]
  fn child_offset_overflow_is_reported_instead_of_hiding_the_child() -> Result<(), TestError> {
    let parent = Arc::new(SyntaxNodeData {
      parent: None,
      green:  node(0, [GreenElement::from(token(1, "a")?), GreenElement::from(token(1, "b")?)])?,
      index:  0,
      range:  TextRange::empty(TextSize::from(u32::MAX)),
    });
    ensure_eq(
      describe_child(&parent, 1).map(|described| described.is_some()),
      Err(CursorError::OffsetOverflow {
        parent:   TextSize::from(u32::MAX),
        relative: TextSize::from(1),
      }),
      "an existing child with an unrepresentable offset must be an error",
    )
    .map(drop)?;
    ensure_eq(
      describe_child(&parent, 2).map(|described| described.is_some()),
      Ok(false),
      "an absent child must remain None",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn raw_navigation_preserves_order_in_both_directions() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let branch = ensure_some(root.first_child()?, "the root must contain its branch node")?;
    ensure_eq(branch.kind(), SyntaxKind(2), "node-only navigation must skip the first token").map(drop)?;
    ensure_eq(
      ensure_some(root.last_child()?, "the root must have a last child node")?.kind(),
      SyntaxKind(2),
      "the branch must be both the first and last direct node",
    )
    .map(drop)?;
    ensure_eq(
      root.first_child_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "a matcher miss must return None",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        root.first_child_by_kind(&|kind| kind == SyntaxKind(2))?,
        "the matcher must find the branch",
      )?
      .kind(),
      SyntaxKind(2),
      "a matcher hit must preserve the matched node",
    )
    .map(drop)?;

    let direct = element_kinds(root.children_with_tokens())?;
    ensure_eq(
      direct.clone(),
      vec![SyntaxKind(1), SyntaxKind(2), SyntaxKind(1)],
      "direct element iteration must preserve token-node-token order",
    )
    .map(drop)?;
    let first = ensure_some(root.first_child_or_token()?, "the root must have a first element")?;
    let forward = element_kinds(sibling_elements(first, Direction::Next))?;
    ensure_eq(forward, direct, "forward sibling iteration must include the starting element").map(drop)?;
    let last = ensure_some(root.last_child_or_token()?, "the root must have a final element")?;
    let reverse = element_kinds(sibling_elements(last, Direction::Prev))?;
    ensure_eq(
      reverse,
      vec![SyntaxKind(1), SyntaxKind(2), SyntaxKind(1)],
      "reverse sibling iteration must retain reverse source positions even when kinds repeat",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn raw_token_navigation_and_descendants_cross_zero_width_nodes() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let branch = ensure_some(root.first_child()?, "the root must contain its branch node")?;
    let branch_elements = branch.children_with_tokens().collect::<Result<Vec<_>, _>>()?;
    ensure_eq(branch_elements.len(), 4, "the branch must expose both repeated empty nodes").map(drop)?;
    let beta = ensure_some(
      branch_elements.first().cloned().and_then(NodeOrToken::into_token),
      "the branch must begin with beta",
    )?;
    let trailing = ensure_some(
      branch_elements.last().cloned().and_then(NodeOrToken::into_token),
      "the branch must end with c",
    )?;
    ensure_eq(
      ensure_some(beta.next_token()?, "beta must have a next token")?
        .text()
        .to_owned(),
      "c",
      "next_token must cross zero-width nodes",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(trailing.prev_token()?, "c must have a previous token")?
        .text()
        .to_owned(),
      "\u{3b2}",
      "prev_token must cross zero-width nodes",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(trailing.next_token()?, "c must advance out of its branch")?
        .text()
        .to_owned(),
      "d",
      "next_token must cross an ancestor boundary",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(beta.prev_token()?, "beta must retreat out of its branch")?
        .text()
        .to_owned(),
      "a",
      "prev_token must cross an ancestor boundary",
    )
    .map(drop)?;
    ensure_eq(branch.ancestors().count(), 2, "branch ancestors must include branch and root").map(drop)?;
    ensure_eq(
      element_kinds(root.descendants().map(|step| step.map(SyntaxElement::from)))?,
      vec![SyntaxKind(0), SyntaxKind(2), SyntaxKind(4), SyntaxKind(4)],
      "node descendants must use preorder and omit tokens",
    )
    .map(drop)?;
    ensure_eq(
      element_kinds(root.descendants_with_tokens())?,
      vec![
        SyntaxKind(0),
        SyntaxKind(1),
        SyntaxKind(2),
        SyntaxKind(3),
        SyntaxKind(4),
        SyntaxKind(4),
        SyntaxKind(1),
        SyntaxKind(1),
      ],
      "element descendants must preserve complete preorder",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Extract token text from a token-at-offset result.
  fn touching_texts(result: TokenAtOffset<SyntaxToken>) -> Vec<String> {
    result.map(|token| token.text().to_owned()).collect()
  }

  #[test]
  fn offset_queries_enforce_closed_bounds() -> Result<(), TestError> {
    let root = mixed_tree()?;
    ensure_eq(
      touching_texts(ensure_ok(
        root.token_at_offset(TextSize::from(0)),
        "the start offset must be valid",
      )?),
      vec!["a".to_owned()],
      "the start offset must touch only the first token",
    )
    .map(drop)?;
    ensure_eq(
      touching_texts(ensure_ok(
        root.token_at_offset(TextSize::from(1)),
        "the first boundary must be valid",
      )?),
      vec!["a".to_owned(), "\u{3b2}".to_owned()],
      "an inter-token boundary must return left then right",
    )
    .map(drop)?;
    ensure_eq(
      touching_texts(ensure_ok(
        root.token_at_offset(TextSize::from(3)),
        "the inner boundary must be valid",
      )?),
      vec!["\u{3b2}".to_owned(), "c".to_owned()],
      "zero-width nodes must not displace adjacent non-empty tokens",
    )
    .map(drop)?;
    ensure_eq(
      touching_texts(ensure_ok(root.token_at_offset(TextSize::from(5)), "the end offset must be valid")?),
      vec!["d".to_owned()],
      "the closed end offset must touch the final token",
    )
    .map(drop)?;
    let out_of_bounds_offset = ensure_eq(
      root.token_at_offset(TextSize::from(6)),
      Err(RangeError::OffsetOutOfBounds {
        offset: TextSize::from(6),
        valid:  TextRange::new(TextSize::from(0), TextSize::from(5)),
      }),
      "an offset beyond the closed interval must be rejected",
    )?;

    let empty = raw_root(node(8, iter::empty())?)?;
    ensure_eq(
      ensure_ok(
        empty.token_at_offset(TextSize::from(0)),
        "an empty root's sole offset must be valid",
      )?,
      TokenAtOffset::None,
      "an empty root must not invent a token",
    )
    .map(|final_check| (out_of_bounds_offset, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn range_queries_enforce_closed_bounds_and_fixed_boundary_bias() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let right_biased = ensure_some(
      ensure_ok(
        root.child_or_token_at_range(TextRange::empty(TextSize::from(1))),
        "the internal empty range must be valid",
      )?,
      "the internal empty range must select a direct child",
    )?;
    ensure_eq(
      right_biased.kind(),
      SyntaxKind(2),
      "an internal empty range must prefer the right child",
    )
    .map(drop)?;
    let end_biased = ensure_some(
      ensure_ok(
        root.child_or_token_at_range(TextRange::empty(TextSize::from(5))),
        "the end empty range must be valid",
      )?,
      "the end empty range must select the final child",
    )?;
    ensure_eq(end_biased.kind(), SyntaxKind(1), "the container end must select its final child").map(drop)?;
    ensure_eq(
      ensure_ok(
        root.child_or_token_at_range(TextRange::new(TextSize::from(0), TextSize::from(2))),
        "the spanning range must still be valid",
      )?,
      None,
      "a range spanning direct children must return None",
    )
    .map(drop)?;
    let covered = ensure_ok(
      root.covering_element(TextRange::new(TextSize::from(1), TextSize::from(3))),
      "the beta range must be coverable",
    )?;
    ensure_eq(
      covered.kind(),
      SyntaxKind(3),
      "covering_element must descend to the containing token",
    )
    .map(drop)?;
    ensure_eq(
      root.child_or_token_at_range(TextRange::new(TextSize::from(0), TextSize::from(6))),
      Err(RangeError::RangeOutOfBounds {
        requested: TextRange::new(TextSize::from(0), TextSize::from(6)),
        valid:     root.text_range(),
      }),
      "out-of-bounds ranges must be rejected",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn cursor_identity_uses_green_allocation_and_absolute_offset() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let reconstructed = raw_root(root.green().clone())?;
    let separate = raw_root(node(0, [
      GreenElement::from(token(1, "a")?),
      GreenElement::from(node(2, [
        GreenElement::from(token(3, "\u{3b2}")?),
        GreenElement::from(node(4, iter::empty())?),
        GreenElement::from(node(4, iter::empty())?),
        GreenElement::from(token(1, "c")?),
      ])?),
      GreenElement::from(token(1, "d")?),
    ])?)?;
    ensure_eq(
      root.clone(),
      reconstructed.clone(),
      "reconstruction from the same green root must preserve cursor identity",
    )
    .map(drop)?;
    ensure_ne(
      root.clone(),
      separate,
      "a structurally equal but separate green root must have different cursor identity",
    )
    .map(drop)?;

    let branch = ensure_some(root.first_child()?, "the branch must exist")?;
    let empties = branch.children().collect::<Result<Vec<_>, _>>()?;
    let first_empty = ensure_some(empties.first().cloned(), "the first empty node must exist")?;
    let second_empty = ensure_some(empties.get(1).cloned(), "the second empty node must exist")?;
    ensure_eq(
      first_empty,
      second_empty,
      "repeated zero-width nodes with shared green allocation and offset intentionally share public cursor identity",
    )
    .map(drop)?;

    let shared_token = token(1, "x")?;
    let repeated = raw_root(node(9, [
      GreenElement::from(shared_token.clone()),
      GreenElement::from(shared_token),
    ])?)?;
    let repeated_tokens = repeated
      .children_with_tokens()
      .filter_map(|step| step.map(NodeOrToken::into_token).transpose())
      .collect::<Result<Vec<_>, _>>()?;
    ensure_ne(
      ensure_some(repeated_tokens.first().cloned(), "the first repeated token must exist")?,
      ensure_some(repeated_tokens.get(1).cloned(), "the second repeated token must exist")?,
      "the same token allocation at different absolute offsets must have different cursor identity",
    )
    .map(drop)?;

    ensure_same_hash(
      &root,
      &reconstructed,
      Hash::hash,
      "equal cursors must produce equal identity hashes",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Assert thread-transfer traits through a generic bound.
  fn send_sync<Value: Send + Sync>() {}

  #[test]
  fn raw_cursor_handles_are_one_word_send_and_sync() -> Result<(), TestError> {
    send_sync::<SyntaxNode>();
    send_sync::<SyntaxToken>();
    ensure_one_word::<SyntaxNode>("a raw syntax node must remain one machine word").map(drop)?;
    ensure_one_word::<SyntaxToken>("a raw syntax token must remain one machine word")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn functional_replacement_rebuilds_only_the_ancestor_spine() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let branch = ensure_some(root.first_child()?, "the replaceable branch must exist")?;
    let replacement_branch = node(2, [GreenElement::from(token(3, "z")?)])?;
    let rebuilt = ensure_ok(
      branch.replace_with(replacement_branch),
      "a same-kind node replacement must rebuild the root",
    )?;
    ensure_eq(
      rebuilt.to_string(),
      "azd".to_owned(),
      "node replacement must preserve the unaffected context",
    )
    .map(drop)?;
    ensure_that(
      (
        ensure_some(
          rebuilt.children().next().map(NodeOrToken::to_owned),
          "the rebuilt root's first child must exist",
        )?,
        GreenElement::from(token_from_root(&root, "a")?.green().clone()),
      ),
      "the unchanged prefix token must retain allocation identity",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_eq(
      root.to_string(),
      "a\u{3b2}cd".to_owned(),
      "replacement must leave the immutable source unchanged",
    )
    .map(drop)?;
    let rejected_kind = ensure_eq(
      branch.replace_with(node(9, iter::empty())?),
      Err(GreenError::KindMismatch {
        expected: SyntaxKind(2),
        actual:   SyntaxKind(9),
      }),
      "a node kind mismatch must fail before ancestor rebuilding",
    )?;

    let replaceable = token_from_root(&root, "c")?;
    let replaced_token_root = ensure_ok(
      replaceable.replace_with(token(1, "C")?),
      "a same-kind token replacement must rebuild every ancestor",
    )?;
    ensure_eq(
      replaced_token_root.to_string(),
      "a\u{3b2}Cd".to_owned(),
      "token replacement must preserve all unaffected source text",
    )
    .map(drop)?;
    ensure_eq(
      replaceable.replace_with(token(9, "C")?),
      Err(GreenError::KindMismatch {
        expected: SyntaxKind(1),
        actual:   SyntaxKind(9),
      }),
      "a token kind mismatch must fail before ancestor rebuilding",
    )
    .map(|final_check| (rejected_kind, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  /// Find a token with exact text in one cursor tree.
  fn token_from_root(root: &SyntaxNode, text: &str) -> Result<SyntaxToken, TestError> {
    let elements = root.descendants_with_tokens().collect::<Result<Vec<_>, _>>()?;
    ensure_some(
      elements
        .into_iter()
        .filter_map(NodeOrToken::into_token)
        .find(|token| token.text() == text),
      "the requested token fixture must exist",
    )
    .map_err(TestError::from)
  }

  #[test]
  fn preorder_emits_balanced_enter_leave_events() -> Result<(), TestError> {
    let root = mixed_tree()?;
    let events = event_trace(root.preorder(), |node| node.kind())?;
    ensure_eq(
      events,
      vec![
        (true, SyntaxKind(0)),
        (true, SyntaxKind(2)),
        (true, SyntaxKind(4)),
        (false, SyntaxKind(4)),
        (true, SyntaxKind(4)),
        (false, SyntaxKind(4)),
        (false, SyntaxKind(2)),
        (false, SyntaxKind(0)),
      ],
      "node preorder must emit every balanced event in source order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Raw cursor fixture spanning node/token sibling boundaries.
  struct RawFixture {
    /// Root cursor.
    root:      SyntaxNode,
    /// First direct child node.
    left:      SyntaxNode,
    /// Last direct child node.
    right:     SyntaxNode,
    /// Intervening separator token.
    separator: SyntaxToken,
  }

  /// Build the shared raw cursor fixture.
  fn raw_fixture() -> Result<RawFixture, TestError> {
    let left_green = node(2, [GreenElement::from(token(1, "left")?)])?;
    let right_green = node(3, iter::empty())?;
    let root_green = node(0, [
      GreenElement::from(left_green),
      GreenElement::from(token(4, ":")?),
      GreenElement::from(right_green),
      GreenElement::from(token(5, "tail")?),
    ])?;
    let root = raw_root(root_green)?;
    let left = ensure_some(root.first_child()?, "the left child node must exist")?;
    let right = ensure_some(root.last_child()?, "the right child node must exist")?;
    let separator = ensure_some(
      root
        .first_child_or_token_by_kind(&|kind| kind == SyntaxKind(4))?
        .and_then(NodeOrToken::into_token),
      "the direct-element matcher must find the separator token",
    )?;
    Ok(RawFixture {
      root,
      left,
      right,
      separator,
    })
  }

  #[test]
  fn raw_node_sibling_navigation_covers_both_directions_and_misses() -> Result<(), TestError> {
    let RawFixture {
      left,
      right,
      ..
    } = raw_fixture()?;
    ensure_eq(
      ensure_some(left.next_sibling()?, "the left node must have a later node sibling")?,
      right.clone(),
      "next_sibling must skip the intervening token",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(right.prev_sibling()?, "the right node must have an earlier node sibling")?,
      left.clone(),
      "prev_sibling must skip the intervening token",
    )
    .map(drop)?;
    ensure_eq(left.prev_sibling()?, None, "the first node sibling must have no previous node").map(drop)?;
    ensure_eq(right.next_sibling()?, None, "the last node sibling must have no next node").map(drop)?;
    ensure_eq(
      left.next_sibling_by_kind(&|kind| kind == SyntaxKind(3))?,
      Some(right.clone()),
      "kind-filtered node navigation must find a later matching sibling",
    )
    .map(drop)?;
    ensure_eq(
      left.next_sibling_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "kind-filtered node navigation must return None on a miss",
    )
    .map(drop)?;
    ensure_eq(
      element_kinds(left.siblings(Direction::Next).map(|step| step.map(SyntaxElement::from)))?,
      vec![SyntaxKind(2), SyntaxKind(3)],
      "forward node siblings must include the starting node and skip tokens",
    )
    .map(drop)?;
    ensure_eq(
      element_kinds(right.siblings(Direction::Prev).map(|step| step.map(SyntaxElement::from)))?,
      vec![SyntaxKind(3), SyntaxKind(2)],
      "reverse node siblings must include the starting node in reverse order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn raw_element_sibling_navigation_crosses_variants_and_preserves_order() -> Result<(), TestError> {
    let RawFixture {
      root,
      left,
      right,
      separator,
    } = raw_fixture()?;
    ensure_eq(
      root.first_child_or_token_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "the direct-element matcher must return None on a miss",
    )
    .map(drop)?;
    ensure_eq(
      left.next_sibling_or_token_by_kind(&|kind| kind == SyntaxKind(3))?,
      Some(SyntaxElement::from(right)),
      "node element navigation must skip to a later matching variant",
    )
    .map(drop)?;
    ensure_some(
      separator.next_sibling_or_token_by_kind(&|kind| kind == SyntaxKind(5))?,
      "token element navigation must find a later matching sibling",
    )
    .map(drop)?;
    ensure_eq(
      separator.next_sibling_or_token_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "token element navigation must return None on a miss",
    )
    .map(drop)?;
    ensure_eq(
      element_kinds(separator.siblings_with_tokens(Direction::Prev))?,
      vec![SyntaxKind(4), SyntaxKind(2)],
      "reverse token siblings must preserve direct reverse source order",
    )
    .map(drop)?;
    ensure_eq(
      element_kinds(left.siblings_with_tokens(Direction::Next))?,
      vec![SyntaxKind(2), SyntaxKind(4), SyntaxKind(3), SyntaxKind(5)],
      "forward node element siblings must cross variants in source order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn raw_element_metadata_and_boundaries_preserve_variant_contracts() -> Result<(), TestError> {
    let RawFixture {
      root,
      left,
      separator,
      ..
    } = raw_fixture()?;
    let node_element = SyntaxElement::from(left.clone());
    let token_element = SyntaxElement::from(separator.clone());
    ensure_eq(node_element.index(), 0, "node elements must expose their parent index").map(drop)?;
    ensure_eq(token_element.index(), 1, "token elements must expose their parent index").map(drop)?;
    ensure_eq(
      node_element.text_range(),
      left.text_range(),
      "node elements must preserve node ranges",
    )
    .map(drop)?;
    ensure_eq(
      token_element.text_range(),
      separator.text_range(),
      "token elements must preserve token ranges",
    )
    .map(drop)?;
    ensure_eq(
      node_element.parent(),
      Some(root.clone()),
      "node elements must preserve their parent",
    )
    .map(drop)?;
    ensure_eq(token_element.parent(), Some(root), "token elements must preserve their parent").map(drop)?;
    ensure_eq(
      node_element.ancestors().count(),
      2,
      "node-element ancestors must begin with the node itself",
    )
    .map(drop)?;
    ensure_eq(
      token_element.ancestors().count(),
      1,
      "token-element ancestors must begin with the token parent",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(node_element.first_token()?, "the left node element must have a first token")?
        .text()
        .to_owned(),
      "left",
      "node-element first_token must descend into the node",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(node_element.last_token()?, "the left node element must have a last token")?
        .text()
        .to_owned(),
      "left",
      "node-element last_token must descend into the node",
    )
    .map(drop)?;
    ensure_eq(
      (token_element.first_token()?, token_element.last_token()?),
      (Some(separator.clone()), Some(separator.clone())),
      "token elements must return themselves as both boundary tokens",
    )
    .map(drop)?;
    ensure_that(
      (token_element.clone().into_green(), GreenElement::from(separator.green().clone())),
      "token-element green cloning must preserve allocation identity",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_that(
      (node_element.clone().into_green(), GreenElement::from(left.green().clone())),
      "node-element green cloning must preserve allocation identity",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_some(
      token_element.next_sibling_or_token_by_kind(&|kind| kind == SyntaxKind(3))?,
      "element-level matching must delegate across the token-to-node boundary",
    )
    .map(drop)?;
    ensure_eq(
      node_element.prev_sibling_or_token()?,
      None,
      "the first node element must have no previous direct element",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn raw_cursor_formatting_hashing_and_empty_navigation_are_total() -> Result<(), TestError> {
    let RawFixture {
      root,
      separator,
      ..
    } = raw_fixture()?;
    ensure_eq(separator.to_string(), ":".to_owned(), "raw token display must preserve exact text").map(drop)?;
    ensure_that(
      format!("{separator:?}"),
      "raw token debug output must expose token metadata",
      |subject| subject.contains("SyntaxToken"),
    )
    .map(drop)?;
    ensure_that(format!("{root:?}"), "raw node debug output must expose node metadata", |subject| {
      subject.contains("SyntaxNode")
    })
    .map(drop)?;
    let reconstructed_separator = ensure_some(
      raw_root(root.green().clone())?
        .children_with_tokens()
        .find_map(|step| step.map(NodeOrToken::into_token).transpose())
        .transpose()?,
      "the reconstructed separator token must exist",
    )?;
    ensure_same_hash(
      &separator,
      &reconstructed_separator,
      Hash::hash,
      "equal token cursors reconstructed from the same green root must hash equally",
    )
    .map(drop)?;

    let empty = raw_root(node(8, iter::empty())?)?;
    ensure_eq(empty.first_child()?, None, "an empty node must have no first child node").map(drop)?;
    ensure_eq(empty.last_child()?, None, "an empty node must have no last child node").map(drop)?;
    ensure_eq(empty.first_child_or_token()?, None, "an empty node must have no first element").map(drop)?;
    ensure_eq(empty.last_child_or_token()?, None, "an empty node must have no last element").map(drop)?;
    ensure_eq(empty.first_token()?, None, "an empty node must have no first token").map(drop)?;
    ensure_eq(empty.last_token()?, None, "an empty node must have no last token")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn replacing_a_root_reuses_the_validated_replacement_without_an_ancestor_spine() -> Result<(), TestError> {
    let source = raw_root(node(7, [GreenElement::from(token(1, "old")?)])?)?;
    let replacement = node(7, [GreenElement::from(token(1, "new")?)])?;
    let rebuilt = ensure_ok(
      source.replace_with(replacement.clone()),
      "a same-kind root replacement must succeed without requiring a parent",
    )?;
    ensure_that(
      (rebuilt.clone(), replacement),
      "root replacement must return the validated replacement allocation directly",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_eq(
      rebuilt.to_string(),
      "new".to_owned(),
      "root replacement must preserve replacement text",
    )
    .map(drop)?;
    ensure_eq(
      source.to_string(),
      "old".to_owned(),
      "root replacement must leave the immutable source reusable",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Build a root whose leading token is zero-width.
  fn zero_width_root() -> Result<SyntaxNode, FixtureError> {
    raw_root(node(0, [
      GreenElement::from(token(1, "")?),
      GreenElement::from(token(1, "a")?),
      GreenElement::from(token(1, "b")?),
    ])?)
  }

  #[test]
  fn consuming_navigation_preserves_positions_after_a_zero_width_token() -> Result<(), TestError> {
    let root = zero_width_root()?;
    let first = ensure_some(root.first_child_or_token()?, "the zero-width leading token must exist")?;
    let second = ensure_some(
      first.into_next_sibling_or_token()?,
      "consuming navigation must advance from the zero-width token",
    )?;
    let second_range = second.text_range();
    let second_index = second.index();
    let third = ensure_some(
      second.into_next_sibling_or_token()?,
      "consuming navigation must advance between non-empty tokens",
    )?;
    ensure_eq(
      second_range,
      TextRange::new(TextSize::default(), TextSize::from(1)),
      "the second token must start after the zero-width token",
    )
    .map(drop)?;
    ensure_eq(second_index, 1, "zero-width filtering must retain the original child index").map(drop)?;
    ensure_eq(
      third.text_range(),
      TextRange::new(TextSize::from(1), TextSize::from(2)),
      "consuming navigation must preserve the later token range",
    )
    .map(drop)?;
    ensure_eq(third.index(), 2, "consuming navigation must preserve the later token index")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn zero_width_tokens_preserve_boundary_identity() -> Result<(), TestError> {
    let root = zero_width_root()?;
    let touching_start = touching_texts(ensure_ok(
      root.token_at_offset(TextSize::default()),
      "the root start must remain a valid closed-boundary query",
    )?);
    let touching_end = touching_texts(ensure_ok(
      root.token_at_offset(TextSize::from(2)),
      "the root end must remain a valid closed-boundary query",
    )?);
    let spanning = ensure_ok(
      root.covering_element(TextRange::new(TextSize::default(), TextSize::from(2))),
      "a range spanning both non-empty tokens must remain valid",
    )?;
    let outside = root.covering_element(TextRange::new(TextSize::default(), TextSize::from(3)));
    let selection_polarities = [
      query_selects_child(
        TextRange::new(TextSize::from(1), TextSize::from(3)),
        TextRange::empty(TextSize::from(1)),
      ),
      query_selects_child(
        TextRange::new(TextSize::from(5), TextSize::from(7)),
        TextRange::empty(TextSize::from(4)),
      ),
      query_selects_child(
        TextRange::new(TextSize::from(1), TextSize::from(5)),
        TextRange::empty(TextSize::from(3)),
      ),
      query_selects_child(
        TextRange::new(TextSize::from(1), TextSize::from(3)),
        TextRange::empty(TextSize::from(3)),
      ),
    ];

    let distinct_root = raw_root(node(0, [GreenElement::from(token(1, "")?)])?)?;
    let distinct = ensure_some(distinct_root.first_token()?, "the separately allocated zero-width token must exist")?;
    let original = ensure_some(root.first_token()?, "the original zero-width token must remain reachable")?;

    ensure_eq(
      touching_start,
      vec!["a".to_owned()],
      "a closed start boundary must include the touching token",
    )
    .map(drop)?;
    ensure_eq(
      touching_end,
      vec!["b".to_owned()],
      "a closed end boundary must include the touching token",
    )
    .map(drop)?;
    ensure_ne(
      original,
      distinct,
      "separately allocated zero-width tokens must retain distinct identities",
    )
    .map(drop)?;
    ensure_eq(spanning.kind(), SyntaxKind(0), "the spanning range must select the root").map(drop)?;
    let out_of_bounds_cover = ensure_eq(
      outside,
      Err(RangeError::RangeOutOfBounds {
        requested: TextRange::new(TextSize::default(), TextSize::from(3)),
        valid:     TextRange::new(TextSize::default(), TextSize::from(2)),
      }),
      "covering queries must reject ranges outside the root",
    )?;
    ensure_eq(
      selection_polarities,
      [true, false, true, false],
      "child selection must respect both closed boundaries and containment",
    )
    .map(|final_check| (out_of_bounds_cover, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn deep_cursor_traversal_and_formatting_do_not_recurse() -> Result<(), TestError> {
    let mut green = node(7, [GreenElement::from(token(1, "x")?)])?;
    for _ in 0..4_096 {
      green = node(7, [GreenElement::from(green)])?;
    }
    let root = raw_root(green)?;
    ensure_eq(
      root.descendants().count(),
      4_097,
      "deep node traversal must visit every nested node",
    )
    .map(drop)?;
    ensure_eq(
      root.to_string(),
      "x".to_owned(),
      "deep cursor display must reach the token iteratively",
    )
    .map(drop)?;
    let leaf = ensure_some(root.first_token()?, "the deep leaf token must be reachable")?;
    drop(root);
    drop(leaf);
    Ok(())
  }
}
