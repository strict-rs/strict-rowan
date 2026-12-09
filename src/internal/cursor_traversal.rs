//! Iterative child and preorder traversal for immutable red cursors.

use thiserror::Error;

use crate::NodeOrToken;
use crate::WalkEvent;
use crate::cursor::CursorError;
use crate::cursor::SyntaxElement;
use crate::cursor::SyntaxNode;
use crate::internal::green::SyntaxKind;

/// Misuse of preorder subtree skipping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum TraversalError {
  /// The most recently yielded event did not enter a node subtree.
  #[error("no entered node subtree is available to skip")]
  NoNodeSubtree,
  /// A skip was already requested for the current entered node.
  #[error("the current node subtree is already marked for skipping")]
  SkipAlreadyRequested,
}

/// Define one direct-child iterator and its kind-filtered form.
macro_rules! define_child_iterators {
  (
    $(#[$children_metadata:meta])* $children:ident,
    $(#[$filtered_metadata:meta])* $filtered:ident,
    $element:ty, $first:path, $next:path
  ) => {
    $(#[$children_metadata])*
    #[derive(Clone, Debug)]
    pub struct $children {
      /// Shared direct-child iteration state.
      state: DirectChildrenState<$element>,
    }

    impl $children {
      /// Create an iterator over the direct children of `parent`.
      #[allow(
        clippy::single_call_fn,
        reason = "This constructor keeps the iterator's fields private to this module."
      )]
      pub(in crate::internal) const fn new(parent: SyntaxNode) -> Self {
        Self {
          state: DirectChildrenState::new(parent),
        }
      }

      /// Keep only children whose raw kind satisfies `matcher`.
      pub const fn by_kind<Matcher>(self, matcher: Matcher) -> $filtered<Matcher>
      where
        Matcher: Fn(SyntaxKind) -> bool,
      {
        $filtered {
          inner: self,
          matcher,
        }
      }
    }

    impl Iterator for $children {
      type Item = Result<$element, CursorError>;

      fn next(&mut self) -> Option<Self::Item> {
        self.state.advance($first, $next)
      }
    }

    $(#[$filtered_metadata])*
    #[derive(Clone, Debug)]
    pub struct $filtered<Matcher>
    where
      Matcher: Fn(SyntaxKind) -> bool,
    {
      /// Unfiltered child iterator.
      inner:   $children,
      /// Raw kind predicate.
      matcher: Matcher,
    }

    impl<Matcher> Iterator for $filtered<Matcher>
    where
      Matcher: Fn(SyntaxKind) -> bool,
    {
      type Item = Result<$element, CursorError>;

      fn next(&mut self) -> Option<Self::Item> {
        self.inner.find(|step| match *step {
          Ok(ref child) => (self.matcher)(child.kind()),
          Err(_) => true,
        })
      }
    }
  };
}

define_child_iterators!(
  /// Iterator over direct child nodes. A failed step is yielded once and ends the iteration.
  SyntaxNodeChildren,
  /// Kind-filtered direct child-node iterator.
  SyntaxNodeChildrenByKind,
  SyntaxNode,
  SyntaxNode::first_child,
  SyntaxNode::into_next_sibling
);
define_child_iterators!(
  /// Iterator over direct child nodes and tokens. A failed step is yielded once and ends the
  /// iteration.
  SyntaxElementChildren,
  /// Kind-filtered direct element iterator.
  SyntaxElementChildrenByKind,
  SyntaxElement,
  SyntaxNode::first_child_or_token,
  SyntaxElement::into_next_sibling_or_token
);

/// Shared state machine for direct-child iterators.
#[derive(Clone, Debug)]
struct DirectChildrenState<Element> {
  /// Parent whose children are traversed.
  parent:      SyntaxNode,
  /// Last yielded element retained for allocation-reusing advancement.
  current:     Option<Element>,
  /// Whether the first child has already been selected.
  initialized: bool,
}

impl<Element: Clone> DirectChildrenState<Element> {
  /// Create an uninitialized direct-child state machine.
  const fn new(parent: SyntaxNode) -> Self {
    Self {
      parent,
      current: None,
      initialized: false,
    }
  }

  /// Select the first child or advance the uniquely reusable current child.
  ///
  /// A failed step leaves no current child, so the next call returns `None`.
  fn advance(
    &mut self,
    first: impl FnOnce(&SyntaxNode) -> Result<Option<Element>, CursorError>,
    next: impl FnOnce(Element) -> Result<Option<Element>, CursorError>,
  ) -> Option<Result<Element, CursorError>> {
    let step = if self.initialized {
      self.current.take().map_or(Ok(None), next)
    } else {
      self.initialized = true;
      first(&self.parent)
    };
    match step {
      Ok(element) => {
        self.current = element;
        self.current.clone().map(Ok)
      }
      Err(error) => Some(Err(error)),
    }
  }
}

/// Skip eligibility after the most recent preorder event.
#[derive(Debug, Clone)]
enum NodeSkipState {
  /// No node entry is available.
  Unavailable,
  /// A node was entered and can be skipped.
  Eligible(SyntaxNode),
  /// A skip has been requested for the entered node.
  Requested(SyntaxNode),
}

impl NodeSkipState {
  /// Request skipping while preserving rejected state transitions.
  fn request(&mut self) -> Result<(), TraversalError> {
    match *self {
      Self::Eligible(ref node) => {
        *self = Self::Requested(node.clone());
        Ok(())
      }
      Self::Requested(_) => Err(TraversalError::SkipAlreadyRequested),
      Self::Unavailable => Err(TraversalError::NoNodeSubtree),
    }
  }
}

/// Preorder traversal over nodes only. A failed step is yielded once and ends the traversal.
#[derive(Debug, Clone)]
pub struct Preorder {
  /// Root at which traversal stops.
  start:      SyntaxNode,
  /// Next event under normal traversal, or the failed step to it.
  next_event: Option<Result<WalkEvent<SyntaxNode>, CursorError>>,
  /// Current skip eligibility.
  skip_state: NodeSkipState,
}

impl Preorder {
  /// Create a node-only preorder traversal.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor queues the enter event for the starting node."
  )]
  pub(in crate::internal) fn new(start: SyntaxNode) -> Self {
    Self {
      next_event: Some(Ok(WalkEvent::Enter(start.clone()))),
      start,
      skip_state: NodeSkipState::Unavailable,
    }
  }

  /// Compute the event following `current` without recursion.
  fn following_event(&self, current: &WalkEvent<SyntaxNode>) -> Result<Option<WalkEvent<SyntaxNode>>, CursorError> {
    Ok(match *current {
      WalkEvent::Enter(ref node) => Some(
        node
          .first_child()?
          .map_or_else(|| WalkEvent::Leave(node.clone()), WalkEvent::Enter),
      ),
      WalkEvent::Leave(ref node) if *node == self.start => None,
      WalkEvent::Leave(ref node) => node
        .next_sibling()?
        .map(WalkEvent::Enter)
        .or_else(|| node.parent().map(WalkEvent::Leave)),
    })
  }
}

impl Iterator for Preorder {
  type Item = Result<WalkEvent<SyntaxNode>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    if let NodeSkipState::Requested(ref node) = self.skip_state {
      self.next_event = Some(Ok(WalkEvent::Leave(node.clone())));
    }
    self.skip_state = NodeSkipState::Unavailable;
    let step = self.next_event.take()?;
    if let Ok(ref current) = step {
      self.next_event = self.following_event(current).transpose();
      if let WalkEvent::Enter(ref node) = *current {
        self.skip_state = NodeSkipState::Eligible(node.clone());
      }
    }
    Some(step)
  }
}

/// Preorder traversal over nodes and tokens. A failed step is yielded once and ends the traversal.
#[derive(Debug, Clone)]
pub struct PreorderWithTokens {
  /// Root element at which traversal stops.
  start:      SyntaxElement,
  /// Next event under normal traversal, or the failed step to it.
  next_event: Option<Result<WalkEvent<SyntaxElement>, CursorError>>,
  /// Current node-only skip eligibility.
  skip_state: NodeSkipState,
}

/// Implement the shared public skip transition for each preorder representation.
macro_rules! implement_skip_subtree {
  ($preorder:ident) => {
    impl $preorder {
      /// Skip descendants of the node most recently entered.
      ///
      /// # Errors
      ///
      /// Returns [`TraversalError::NoNodeSubtree`] outside a node-entry window and
      /// [`TraversalError::SkipAlreadyRequested`] for a duplicate request. Rejected calls do not
      /// change traversal state.
      pub fn skip_subtree(&mut self) -> Result<(), TraversalError> {
        self.skip_state.request()
      }
    }
  };
}

implement_skip_subtree!(Preorder);
implement_skip_subtree!(PreorderWithTokens);

impl PreorderWithTokens {
  /// Create a preorder traversal that includes tokens.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor converts the starting node into an element and queues its enter event."
  )]
  pub(in crate::internal) fn new(start: SyntaxNode) -> Self {
    let root = SyntaxElement::from(start);
    Self {
      next_event: Some(Ok(WalkEvent::Enter(root.clone()))),
      start:      root,
      skip_state: NodeSkipState::Unavailable,
    }
  }

  /// Compute the event following `current` without recursion.
  fn following_event(&self, current: &WalkEvent<SyntaxElement>) -> Result<Option<WalkEvent<SyntaxElement>>, CursorError> {
    Ok(match *current {
      WalkEvent::Enter(NodeOrToken::Node(ref node)) => Some(
        node
          .first_child_or_token()?
          .map_or_else(|| WalkEvent::Leave(SyntaxElement::from(node.clone())), WalkEvent::Enter),
      ),
      WalkEvent::Enter(NodeOrToken::Token(ref token)) => Some(WalkEvent::Leave(SyntaxElement::from(token.clone()))),
      WalkEvent::Leave(ref element) if *element == self.start => None,
      WalkEvent::Leave(ref element) => element
        .next_sibling_or_token()?
        .map(WalkEvent::Enter)
        .or_else(|| element.parent().map(|parent| WalkEvent::Leave(SyntaxElement::from(parent)))),
    })
  }
}

impl Iterator for PreorderWithTokens {
  type Item = Result<WalkEvent<SyntaxElement>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    if let NodeSkipState::Requested(ref node) = self.skip_state {
      self.next_event = Some(Ok(WalkEvent::Leave(SyntaxElement::from(node.clone()))));
    }
    self.skip_state = NodeSkipState::Unavailable;
    let step = self.next_event.take()?;
    if let Ok(ref current) = step {
      self.next_event = self.following_event(current).transpose();
      if let WalkEvent::Enter(NodeOrToken::Node(ref node)) = *current {
        self.skip_state = NodeSkipState::Eligible(node.clone());
      }
    }
    Some(step)
  }
}

#[cfg(test)]
mod tests {
  /// Native skip result retained on both sides of a comparison.
  type SkipResult = Result<(), TraversalError>;
  /// Native optional node event retained on both sides of a comparison.
  type OptionalNodeEvent = Option<WalkEvent<SyntaxNode>>;
  /// Native optional element event retained on both sides of a comparison.
  type OptionalElementEvent = Option<WalkEvent<SyntaxElement>>;
  /// Native child step retained on both sides of a comparison.
  type ChildStep = Result<Option<SyntaxNode>, CursorError>;
  /// Native traversal trace retained on both sides of a comparison.
  type TraversalTrace = Vec<(bool, SyntaxKind)>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// The syntax-tree fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// A step through the fixture failed.
    #[error(transparent)]
    Step(#[from] CursorError),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<crate::GreenError>),
    /// Native traversal assertion or fixture failure.
    #[error(transparent)]
    Traversal(#[from] ResultFailure<TraversalError>),
    /// Native skip assertion or fixture failure.
    #[error(transparent)]
    Skip(#[from] ComparisonFailure<SkipResult, SkipResult>),
    /// Native optional node event assertion or fixture failure.
    #[error(transparent)]
    OptionalNodeEvent(#[from] ComparisonFailure<OptionalNodeEvent, OptionalNodeEvent>),
    /// Native optional element event assertion or fixture failure.
    #[error(transparent)]
    OptionalElementEvent(#[from] ComparisonFailure<OptionalElementEvent, OptionalElementEvent>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native child step assertion or fixture failure.
    #[error(transparent)]
    ChildStep(#[from] ComparisonFailure<ChildStep, ChildStep>),
    /// Native optional node assertion or fixture failure.
    #[error(transparent)]
    OptionalNode(#[from] ComparisonFailure<Option<SyntaxNode>, Option<SyntaxNode>>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native optional element assertion or fixture failure.
    #[error(transparent)]
    OptionalElement(#[from] ComparisonFailure<Option<SyntaxElement>, Option<SyntaxElement>>),
    /// Native events assertion or fixture failure.
    #[error(transparent)]
    Events(#[from] ComparisonFailure<TraversalTrace, TraversalTrace>),
    /// Native literal text assertion or fixture failure.
    #[error(transparent)]
    LiteralText(#[from] ComparisonFailure<String, &'static str>),
    /// Native node event assertion or fixture failure.
    #[error(transparent)]
    NodeEvent(#[from] OptionFailure<WalkEvent<SyntaxNode>>),
    /// Native element event assertion or fixture failure.
    #[error(transparent)]
    ElementEvent(#[from] OptionFailure<WalkEvent<SyntaxElement>>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<SyntaxNode>),
    /// Native element assertion or fixture failure.
    #[error(transparent)]
    Element(#[from] OptionFailure<SyntaxElement>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<SyntaxToken>),
    /// Native node event predicate assertion or fixture failure.
    #[error(transparent)]
    NodeEventPredicate(#[from] PredicateFailure<WalkEvent<SyntaxNode>>),
    /// Native element event predicate assertion or fixture failure.
    #[error(transparent)]
    ElementEventPredicate(#[from] PredicateFailure<WalkEvent<SyntaxElement>>),
  }

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::TraversalError;
  use crate::GreenElement;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::NodeOrToken;
  use crate::SyntaxKind;
  use crate::WalkEvent;
  use crate::cursor::CursorError;
  use crate::cursor::SyntaxElement;
  use crate::cursor::SyntaxNode;
  use crate::cursor::SyntaxToken;
  use crate::internal::test_support::FixtureError;
  use crate::internal::test_support::event_trace;
  use crate::internal::test_support::raw_root;

  /// Build a node from a fallible green fixture.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<crate::GreenError>> {
    ensure_ok(
      GreenNode::new(SyntaxKind(kind), children),
      "the traversal node fixture must allocate",
    )
  }

  /// Build a token from a fallible green fixture.
  fn token(text: &str) -> Result<GreenToken, ResultFailure<crate::GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(1), text), "the traversal token fixture must allocate")
  }

  /// Build a root with two child nodes and one direct token.
  fn traversal_tree() -> Result<SyntaxNode, FixtureError> {
    let first = node(2, [GreenElement::from(token("a")?)])?;
    let second = node(3, iter::empty())?;
    raw_root(node(0, [
      GreenElement::from(first),
      GreenElement::from(token("b")?),
      GreenElement::from(second),
    ])?)
  }

  #[test]
  fn a_failed_child_step_is_yielded_once_and_ends_iteration() -> Result<(), TestError> {
    let root = traversal_tree()?;
    let mut state = super::DirectChildrenState::<SyntaxNode>::new(root.clone());
    let fail = |_node: SyntaxNode| Err(CursorError::AllocationFailed);
    ensure_eq(
      state.advance(SyntaxNode::first_child, fail).transpose()?,
      root.first_child()?,
      "the first step must yield the first child",
    )
    .map(drop)?;
    let failed = ensure_eq(
      state.advance(SyntaxNode::first_child, fail).transpose(),
      Err(CursorError::AllocationFailed),
      "the failed step must be yielded",
    )?;
    ensure_eq(
      state.advance(SyntaxNode::first_child, fail).transpose(),
      Ok(None),
      "iteration must end after the failed step",
    )
    .map(|final_check| (failed, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn node_preorder_skip_state_is_explicit_and_transactional() -> Result<(), TestError> {
    let root = traversal_tree()?;
    let mut preorder = root.preorder();
    let premature_skip = ensure_eq(
      preorder.skip_subtree(),
      Err(TraversalError::NoNodeSubtree),
      "skipping before the first event must be rejected",
    )?;
    let root_enter = ensure_some(preorder.next().transpose()?, "the root enter event must exist")?;
    ensure_that(root_enter, "the first event must enter the root", |subject| {
      matches!(subject, WalkEvent::Enter(_))
    })
    .map(drop)?;
    let first_enter = ensure_some(preorder.next().transpose()?, "the first child enter event must exist")?;
    ensure_that(
      first_enter,
      "the traversal must enter the first child",
      |subject| matches!(subject, WalkEvent::Enter(node) if node.kind() == SyntaxKind(2)),
    )
    .map(drop)?;
    ensure_ok(preorder.skip_subtree(), "skipping immediately after a node enter must succeed")?;
    let duplicate_skip = ensure_eq(
      preorder.skip_subtree(),
      Err(TraversalError::SkipAlreadyRequested),
      "a duplicate skip request must be rejected without advancing",
    )?;
    let first_leave = ensure_some(preorder.next().transpose()?, "the skipped child leave event must remain")?;
    ensure_that(
      first_leave,
      "skipping must omit descendants but preserve the matching leave",
      |subject| matches!(subject, WalkEvent::Leave(node) if node.kind() == SyntaxKind(2)),
    )
    .map(drop)?;
    let second_enter = ensure_some(preorder.next().transpose()?, "the second child enter event must follow")?;
    ensure_that(
      second_enter,
      "node-only preorder must skip the intervening token and enter the next node",
      |subject| matches!(subject, WalkEvent::Enter(node) if node.kind() == SyntaxKind(3)),
    )
    .map(drop)?;
    let fresh_skip = ensure_eq(preorder.skip_subtree(), Ok(()), "a new node-entry window must accept a fresh skip")?;
    let _second_leave = ensure_some(preorder.next().transpose()?, "the second child leave must exist")?;
    let _root_leave = ensure_some(preorder.next().transpose()?, "the root leave must exist")?;
    ensure_eq(
      preorder.next().transpose()?,
      None,
      "the traversal must exhaust after the root leave",
    )
    .map(drop)?;
    ensure_eq(
      preorder.skip_subtree(),
      Err(TraversalError::NoNodeSubtree),
      "skipping after exhaustion must be rejected",
    )
    .map(|final_check| (premature_skip, duplicate_skip, fresh_skip, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn token_entries_never_open_a_skip_window() -> Result<(), TestError> {
    let root = traversal_tree()?;
    let mut preorder = root.preorder_with_tokens();
    let _root_enter = ensure_some(preorder.next().transpose()?, "the root enter must exist")?;
    let _first_node_enter = ensure_some(preorder.next().transpose()?, "the first child node enter must exist")?;
    let token_enter = ensure_some(preorder.next().transpose()?, "the first token enter must exist")?;
    ensure_that(
      token_enter,
      "preorder-with-tokens must emit the token entry",
      |subject| matches!(subject, WalkEvent::Enter(NodeOrToken::Token(token)) if token.text() == "a"),
    )
    .map(drop)?;
    let token_skip = ensure_eq(
      preorder.skip_subtree(),
      Err(TraversalError::NoNodeSubtree),
      "entering a token must not expose a subtree skip",
    )?;
    let token_leave = ensure_some(preorder.next().transpose()?, "the token leave must remain after rejection")?;
    ensure_that(
      token_leave,
      "a rejected skip must leave the next event unchanged",
      |subject| matches!(subject, WalkEvent::Leave(NodeOrToken::Token(token)) if token.text() == "a"),
    )
    .map(|final_check| (token_skip, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn child_filters_continue_from_live_iterator_state() -> Result<(), TestError> {
    let root = traversal_tree()?;
    ensure_eq(
      root.children().by_kind(|kind| kind == SyntaxKind(2)).count(),
      1,
      "node filtering must retain the one matching direct child",
    )
    .map(drop)?;
    ensure_eq(
      root.children().by_kind(|kind| kind == SyntaxKind(9)).next().transpose()?,
      None,
      "node filtering must exhaust cleanly when no kind matches",
    )
    .map(drop)?;
    let mut progressed_nodes = root.children();
    let first = ensure_some(progressed_nodes.next().transpose()?, "the first child node must exist")?;
    ensure_eq(first.kind(), SyntaxKind(2), "node iteration must begin with the first source node").map(drop)?;
    let second = ensure_some(
      progressed_nodes.by_kind(|kind| kind == SyntaxKind(3)).next().transpose()?,
      "filtering a progressed iterator must continue from its live position",
    )?;
    ensure_eq(second.kind(), SyntaxKind(3), "progressed filtering must select the later node").map(drop)?;

    ensure_eq(
      root.children_with_tokens().by_kind(|kind| kind == SyntaxKind(1)).count(),
      1,
      "element filtering must retain the direct token and exclude nested tokens",
    )
    .map(drop)?;
    ensure_eq(
      root
        .children_with_tokens()
        .by_kind(|kind| kind == SyntaxKind(9))
        .next()
        .transpose()?,
      None,
      "element filtering must exhaust cleanly on a matcher miss",
    )
    .map(drop)?;
    let mut progressed_elements = root.children_with_tokens();
    let _first_element = ensure_some(progressed_elements.next().transpose()?, "the first direct element must exist")?;
    let token = ensure_some(
      progressed_elements
        .by_kind(|kind| kind == SyntaxKind(1))
        .next()
        .transpose()?
        .and_then(NodeOrToken::into_token),
      "filtering a progressed element iterator must find the direct token",
    )?;
    ensure_eq(
      token.text().to_owned(),
      "b",
      "the progressed element filter must preserve token text",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn element_preorder_is_balanced_and_skips_a_root_subtree() -> Result<(), TestError> {
    let root = traversal_tree()?;
    let events = event_trace(root.preorder_with_tokens(), |element| element.kind())?;
    ensure_eq(
      events,
      vec![
        (true, SyntaxKind(0)),
        (true, SyntaxKind(2)),
        (true, SyntaxKind(1)),
        (false, SyntaxKind(1)),
        (false, SyntaxKind(2)),
        (true, SyntaxKind(1)),
        (false, SyntaxKind(1)),
        (true, SyntaxKind(3)),
        (false, SyntaxKind(3)),
        (false, SyntaxKind(0)),
      ],
      "complete element preorder must emit balanced node and token events in source order",
    )
    .map(drop)?;

    let mut skipped = root.preorder_with_tokens();
    let _root_enter = ensure_some(skipped.next().transpose()?, "the root enter event must exist")?;
    ensure_ok(
      skipped.skip_subtree(),
      "element preorder must accept a skip immediately after entering a node",
    )?;
    let duplicate_skip = ensure_eq(
      skipped.skip_subtree(),
      Err(TraversalError::SkipAlreadyRequested),
      "element preorder must reject a duplicate skip without advancing",
    )?;
    let leave = ensure_some(skipped.next().transpose()?, "skipping the root must retain its leave event")?;
    ensure_that(
      leave,
      "skipping the root must omit all descendants and emit the matching leave",
      |subject| matches!(subject, WalkEvent::Leave(NodeOrToken::Node(node)) if node.kind() == SyntaxKind(0)),
    )
    .map(drop)?;
    let closed_skip = ensure_eq(
      skipped.skip_subtree(),
      Err(TraversalError::NoNodeSubtree),
      "the leave event must close the subtree-skip window",
    )?;
    ensure_eq(
      skipped.next().transpose()?,
      None,
      "a root skip must exhaust traversal after the root leave",
    )
    .map(|final_check| (duplicate_skip, closed_skip, final_check))
    .map(drop)
    .map_err(TestError::from)
  }
}
