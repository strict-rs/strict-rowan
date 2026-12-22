use std::fmt;
use std::mem;
use std::ops::Deref;

/// Either an interior node or a leaf token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeOrToken<N, T> {
  /// An interior syntax node.
  Node(N),
  /// A leaf token.
  Token(T),
}

impl<N, T> NodeOrToken<N, T> {
  /// Consume this element and return its node, if present.
  #[allow(
    clippy::single_call_fn,
    reason = "Consumers extract owned nodes from heterogeneous child and editor ID sequences."
  )]
  pub fn into_node(self) -> Option<N> {
    match self {
      Self::Node(node) => Some(node),
      Self::Token(_) => None,
    }
  }

  /// Consume this element and return its token, if present.
  #[allow(
    clippy::single_call_fn,
    reason = "Token extraction is the public filter operation on a sequence of mixed elements."
  )]
  pub fn into_token(self) -> Option<T> {
    match self {
      Self::Node(_) => None,
      Self::Token(token) => Some(token),
    }
  }

  /// Borrow the node variant.
  pub const fn as_node(&self) -> Option<&N> {
    match *self {
      Self::Node(ref node) => Some(node),
      Self::Token(_) => None,
    }
  }

  /// Borrow the token variant.
  pub const fn as_token(&self) -> Option<&T> {
    match *self {
      Self::Node(_) => None,
      Self::Token(ref token) => Some(token),
    }
  }
}

/// Generate the common element API for raw and language-specific cursors.
///
/// Both cursor families expose inherent methods. Sharing this dispatch keeps the
/// token and node rules identical without allocating intermediate cursor handles.
macro_rules! syntax_element_methods {
  (@queries $result:ty, $($(#[$doc:meta])* $method:ident $(=> $on_leaf:ident)?),+) => {
    $(
      $(#[$doc])*
      #[must_use]
      pub fn $method(&self) -> Option<$result> {
        match *self {
          Self::Node(ref node) => node.$method(),
          Self::Token(ref token) => syntax_element_methods!(@leaf token, $method $(=> $on_leaf)?),
        }
      }
    )+
  };
  (@leaf $token:ident, $method:ident => current) => { Some($token.clone()) };
  (@leaf $token:ident, $method:ident) => { $token.$method() };
  ($kind:ty $(, $language:ident)?) => {
    /// Source range of the node or token.
    #[must_use]
    pub fn text_range(&self) -> TextRange {
      match *self {
        Self::Node(ref node) => node.text_range(),
        Self::Token(ref token) => token.text_range(),
      }
    }

    /// Source range including all attached trivia.
    #[must_use]
    pub fn text_range_including_trivia(&self) -> TextRange {
      match *self {
        Self::Node(ref node) => node.text_range(),
        Self::Token(ref token) => token.text_range_including_trivia(),
      }
    }

    /// Source range excluding leading and trailing trivia.
    #[must_use]
    pub fn text_range_without_outer_trivia(&self) -> TextRange {
      match *self {
        Self::Node(ref node) => node.text_range_without_outer_trivia(),
        Self::Token(ref token) => token.text_range(),
      }
    }

    /// Child position, absent for attached trivia.
    #[must_use]
    pub fn index(&self) -> Option<usize> {
      match *self {
        Self::Node(ref node) => Some(node.index()),
        Self::Token(ref token) => token.index(),
      }
    }

    /// Kind of this element.
    #[must_use]
    pub fn kind(&self) -> $kind {
      match *self {
        Self::Node(ref node) => node.kind(),
        Self::Token(ref token) => token.kind(),
      }
    }

    /// Nearest enclosing node.
    #[must_use]
    pub fn parent(&self) -> Option<SyntaxNode$(<$language>)?> {
      match *self {
        Self::Node(ref node) => node.parent(),
        Self::Token(ref token) => token.parent(),
      }
    }

    /// Visit enclosing nodes starting with this element when it is a node.
    pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode$(<$language>)?> + use<$($language)?> {
      let first = self.as_node().cloned().or_else(|| self.parent());
      iter::successors(first, SyntaxNode::parent)
    }

    /// Root of the containing tree.
    #[must_use]
    pub fn tree_top(&self) -> SyntaxNode$(<$language>)? {
      match *self {
        Self::Node(ref node) => node.tree_top(),
        Self::Token(ref token) => token.tree_top(),
      }
    }

    syntax_element_methods!(@queries SyntaxToken$(<$language>)?,
      /// First token excluding attached trivia.
      first_non_trivia_token => current,
      /// Last token excluding attached trivia.
      last_non_trivia_token => current,
      /// Nearest following nontrivia token.
      next_non_trivia_token,
      /// Nearest preceding nontrivia token.
      prev_non_trivia_token
    );

    syntax_element_methods!(@queries Self,
      /// Following sibling in source order.
      next_sibling_or_token,
      /// Preceding sibling in source order.
      prev_sibling_or_token
    );

    /// Whether this element is attached trivia.
    #[must_use]
    pub fn is_trivia(&self) -> bool {
      matches!(*self, Self::Token(ref token) if token.is_trivia())
    }

    /// Trivia adjacent to the start of this element.
    pub fn trivia_before(&self) -> impl DoubleEndedIterator<Item = SyntaxToken$(<$language>)?> + use<$($language)?> {
      self.first_non_trivia_token().into_iter().flat_map(|token| token.trivia_before())
    }

    /// Trivia adjacent to the end of this element.
    pub fn trivia_after(&self) -> impl DoubleEndedIterator<Item = SyntaxToken$(<$language>)?> + use<$($language)?> {
      self.last_non_trivia_token().into_iter().flat_map(|token| token.trivia_after())
    }
  };
}

pub(super) use syntax_element_methods;

impl<N: Deref, T: Deref> NodeOrToken<N, T> {
  /// Project a shared handle onto the green data it owns.
  pub(crate) fn as_deref(&self) -> NodeOrToken<&N::Target, &T::Target> {
    match *self {
      Self::Node(ref node) => NodeOrToken::Node(node),
      Self::Token(ref token) => NodeOrToken::Token(token),
    }
  }
}

impl<N: fmt::Display, T: fmt::Display> fmt::Display for NodeOrToken<N, T> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match *self {
      Self::Node(ref node) => fmt::Display::fmt(node, f),
      Self::Token(ref token) => fmt::Display::fmt(token, f),
    }
  }
}

/// Direction in source order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
  /// Toward the end of the source.
  Next,
  /// Toward the beginning of the source.
  Prev,
}

/// `WalkEvent` describes tree walking process.
#[derive(Debug, Copy, Clone)]
pub enum WalkEvent<T> {
  /// Fired before traversing the node.
  Enter(T),
  /// Fired after the node is traversed.
  Leave(T),
}

impl<T> WalkEvent<T> {
  /// Retain enter events and any error that terminated a checked traversal.
  pub(crate) fn entered<E>(step: Result<Self, E>) -> Option<Result<T, E>> {
    step.map(Self::into_enter).transpose()
  }

  /// Descendants visit each element once, on its enter event.
  pub(crate) fn into_enter(self) -> Option<T> {
    match self {
      Self::Enter(element) => Some(element),
      Self::Leave(_) => None,
    }
  }

  /// Transform the visited element while retaining the event direction.
  pub fn map<F: FnOnce(T) -> U, U>(self, f: F) -> WalkEvent<U> {
    match self {
      Self::Enter(it) => WalkEvent::Enter(f(it)),
      Self::Leave(it) => WalkEvent::Leave(f(it)),
    }
  }
}

/// There might be zero, one or two leaves at a given offset.
#[derive(Clone, Debug)]
pub enum TokenAtOffset<T> {
  /// No leaves at offset -- possible for the empty file.
  None,
  /// Only a single leaf at offset.
  Single(T),
  /// Offset is exactly between two leaves.
  Between(T, T),
}

impl<T> TokenAtOffset<T> {
  /// Map every token while retaining both sides of a boundary.
  #[allow(
    clippy::same_name_method,
    reason = "Upstream map preserves token boundaries while Iterator::map returns a lazy adapter."
  )]
  pub fn map<F: Fn(T) -> U, U>(self, f: F) -> TokenAtOffset<U> {
    self.map_tokens(f)
  }

  /// Transform tokens without losing the distinction between a single token and a boundary.
  pub fn map_tokens<F: Fn(T) -> U, U>(self, f: F) -> TokenAtOffset<U> {
    match self {
      Self::None => TokenAtOffset::None,
      Self::Single(it) => TokenAtOffset::Single(f(it)),
      Self::Between(left, right) => TokenAtOffset::Between(f(left), f(right)),
    }
  }

  /// Convert to option, preferring the right leaf in case of a tie.
  pub fn right_biased(self) -> Option<T> {
    self.last()
  }

  /// Convert to option, preferring the left leaf in case of a tie.
  pub fn left_biased(mut self) -> Option<T> {
    self.next()
  }
}

impl<T> Iterator for TokenAtOffset<T> {
  type Item = T;

  fn next(&mut self) -> Option<T> {
    match mem::replace(self, Self::None) {
      Self::None => None,
      Self::Single(node) => Some(node),
      Self::Between(left, right) => {
        *self = Self::Single(right);
        Some(left)
      }
    }
  }

  fn size_hint(&self) -> (usize, Option<usize>) {
    match *self {
      Self::None => (0, Some(0)),
      Self::Single(_) => (1, Some(1)),
      Self::Between(..) => (2, Some(2)),
    }
  }
}

impl<T> ExactSizeIterator for TokenAtOffset<T> {}
