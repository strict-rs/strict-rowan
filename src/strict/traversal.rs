//! Checked iterators over the upstream cursor types.

use std::iter::FusedIterator;
use std::marker::PhantomData;

use crate::CursorError;
use crate::Language;
use crate::SyntaxElement;
use crate::SyntaxNode;
use crate::WalkEvent;
use crate::cursor::ChildSlots;
use crate::cursor::Walk;

/// An invalid request to skip the current subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TraversalError {
  /// The most recent event did not enter a node.
  #[error("no entered node subtree is available to skip")]
  NoNodeSubtree,
  /// A skip is pending for this same node.
  #[error("the current node subtree is already marked for skipping")]
  SkipAlreadyRequested,
}

/// Direct children of one node. A failed cursor allocation is returned once.
#[derive(Debug, Clone)]
pub struct Children<T> {
  /// Shared direct-child position, including its terminal state.
  slots:   ChildSlots,
  /// Node-only or mixed traversal.
  element: PhantomData<T>,
}

impl<T> Children<T> {
  /// Materialize no child until the consumer asks for it.
  pub(crate) const fn new(slots: ChildSlots) -> Self {
    Self {
      slots,
      element: PhantomData,
    }
  }
}

/// Both child iterators filter successful items while retaining any allocation failure.
macro_rules! children {
  ($element:ty, $select:ident) => {
    impl<L: Language> Iterator for Children<$element> {
      type Item = Result<$element, CursorError>;

      fn next(&mut self) -> Option<Self::Item> {
        Some(self.slots.$select()?.map(<$element>::from))
      }
    }

    impl<L: Language> FusedIterator for Children<$element> {}

    impl<L: Language> Children<$element> {
      /// Keep children accepted by the kind predicate and propagate any failed step.
      pub fn by_kind<F: FnMut(L::Kind) -> bool>(self, mut matches: F) -> impl Iterator<Item = Result<$element, CursorError>> {
        self.filter(move |step| match *step {
          Ok(ref child) => matches(child.kind()),
          Err(_) => true,
        })
      }
    }
  };
}

children!(SyntaxNode<L>, try_node);
children!(SyntaxElement<L>, try_element);

/// Checked enter and leave events. Errors end the traversal.
#[derive(Debug, Clone)]
pub struct Preorder<T> {
  /// Shared traversal state, including skip requests.
  walk: Walk<T>,
}

impl<T: Clone + Eq> Preorder<T> {
  /// Start at the requested subtree.
  pub(crate) const fn new(root: T) -> Self {
    Self {
      walk: Walk::new(root)
    }
  }
}

/// Expose the same skip protocol and terminal failure behavior for both element families.
macro_rules! preorder {
  ($element:ty, $child:expr, $parent:expr, $is_node:expr, $sibling:ident) => {
    impl<L: Language> Preorder<$element> {
      /// Skip descendants after entering a node, retaining its leave event.
      ///
      /// # Errors
      ///
      /// Rejects a repeated skip, a token, a leave event, and an inactive traversal.
      pub fn skip_subtree(&mut self) -> Result<(), TraversalError> {
        self.walk.request_skip($is_node)
      }
    }

    impl<L: Language> Iterator for Preorder<$element> {
      type Item = Result<WalkEvent<$element>, CursorError>;
      fn next(&mut self) -> Option<Self::Item> {
        self.walk.advance($child, |cursor| cursor.$sibling(), $parent).transpose()
      }
    }

    impl<L: Language> FusedIterator for Preorder<$element> {}
  };
}

preorder!(
  SyntaxNode<L>,
  SyntaxNode::try_first_child,
  SyntaxNode::parent,
  |_| true,
  try_next_sibling
);
preorder!(
  SyntaxElement<L>,
  |element| element
    .as_node()
    .map(SyntaxNode::try_first_child_or_token)
    .transpose()
    .map(Option::flatten),
  |element| element.parent().map(SyntaxElement::from),
  |element| element.as_node().is_some(),
  try_next_sibling_or_token
);
