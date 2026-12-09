//! Small public enums shared by the green, cursor, and typed APIs.

use std::fmt;
use std::mem;

/// A value that is either a syntax node or a syntax token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeOrToken<Node, Token> {
  /// Node variant.
  Node(Node),
  /// Token variant.
  Token(Token),
}

impl<Node, Token> NodeOrToken<Node, Token> {
  /// Extract the node variant.
  #[allow(
    clippy::single_call_fn,
    reason = "SyntaxEditor::into_syntax calls this public method to get the finished root node."
  )]
  pub fn into_node(self) -> Option<Node> {
    match self {
      Self::Node(node) => Some(node),
      Self::Token(_) => None,
    }
  }

  /// Extract the token variant.
  pub fn into_token(self) -> Option<Token> {
    match self {
      Self::Node(_) => None,
      Self::Token(token) => Some(token),
    }
  }

  /// Borrow the node variant.
  pub const fn as_node(&self) -> Option<&Node> {
    match *self {
      Self::Node(ref node) => Some(node),
      Self::Token(_) => None,
    }
  }

  /// Borrow the token variant.
  pub const fn as_token(&self) -> Option<&Token> {
    match *self {
      Self::Node(_) => None,
      Self::Token(ref token) => Some(token),
    }
  }

  /// Borrow either contained value while preserving its variant.
  pub const fn as_ref(&self) -> NodeOrToken<&Node, &Token> {
    match *self {
      Self::Node(ref node) => NodeOrToken::Node(node),
      Self::Token(ref token) => NodeOrToken::Token(token),
    }
  }

  /// Map both variants independently.
  pub fn map<NewNode, NewToken>(
    self,
    map_node: impl FnOnce(Node) -> NewNode,
    map_token: impl FnOnce(Token) -> NewToken,
  ) -> NodeOrToken<NewNode, NewToken> {
    match self {
      Self::Node(node) => NodeOrToken::Node(map_node(node)),
      Self::Token(token) => NodeOrToken::Token(map_token(token)),
    }
  }

  /// Dispatch borrowed variants into one common output type.
  pub fn either<Output>(&self, node: impl FnOnce(&Node) -> Output, token: impl FnOnce(&Token) -> Output) -> Output {
    match *self {
      Self::Node(ref node_value) => node(node_value),
      Self::Token(ref token_value) => token(token_value),
    }
  }
}

impl<Node: fmt::Display, Token: fmt::Display> fmt::Display for NodeOrToken<Node, Token> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match *self {
      Self::Node(ref node) => fmt::Display::fmt(node, formatter),
      Self::Token(ref token) => fmt::Display::fmt(token, formatter),
    }
  }
}

/// Direction used by sibling iterators.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Direction {
  /// Move toward later siblings.
  Next,
  /// Move toward earlier siblings.
  Prev,
}

/// An event emitted while walking a tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalkEvent<Element> {
  /// Emitted before traversing an element's descendants.
  Enter(Element),
  /// Emitted after traversing an element's descendants.
  Leave(Element),
}

impl<Element> WalkEvent<Element> {
  /// Map the event's element without changing enter/leave polarity.
  pub fn map<Mapped>(self, map_element: impl FnOnce(Element) -> Mapped) -> WalkEvent<Mapped> {
    match self {
      Self::Enter(element) => WalkEvent::Enter(map_element(element)),
      Self::Leave(element) => WalkEvent::Leave(map_element(element)),
    }
  }
}

/// Zero, one, or two tokens touching a source offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TokenAtOffset<Token> {
  /// No token touches the offset, as in an empty tree.
  None,
  /// Exactly one token touches the offset.
  Single(Token),
  /// The offset is a boundary between a left and right token.
  Between(Token, Token),
}

impl<Token> TokenAtOffset<Token> {
  /// Map every contained token and keep the same variant.
  pub fn map_tokens<Mapped>(self, map_token: impl Fn(Token) -> Mapped) -> TokenAtOffset<Mapped> {
    match self {
      Self::None => TokenAtOffset::None,
      Self::Single(token) => TokenAtOffset::Single(map_token(token)),
      Self::Between(left, right) => TokenAtOffset::Between(map_token(left), map_token(right)),
    }
  }

  /// Convert to an option, preferring the right token at a boundary.
  pub fn right_biased(self) -> Option<Token> {
    match self {
      Self::None => None,
      Self::Single(token) | Self::Between(_, token) => Some(token),
    }
  }

  /// Convert to an option, preferring the left token at a boundary.
  pub fn left_biased(self) -> Option<Token> {
    match self {
      Self::None => None,
      Self::Single(token) | Self::Between(token, _) => Some(token),
    }
  }
}

impl<Token> Iterator for TokenAtOffset<Token> {
  type Item = Token;

  fn next(&mut self) -> Option<Self::Item> {
    match mem::replace(self, Self::None) {
      Self::None => None,
      Self::Single(token) => Some(token),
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

impl<Token> ExactSizeIterator for TokenAtOffset<Token> {}

#[cfg(test)]
mod tests {
  /// Native mapped element retained on both sides of a comparison.
  type MappedElement = NodeOrToken<u16, usize>;
  /// Native token size hint retained on both sides of a comparison.
  type TokenSizeHint = (usize, Option<usize>);

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native mapped element assertion or fixture failure.
    #[error(transparent)]
    MappedElement(#[from] ComparisonFailure<MappedElement, MappedElement>),
    /// Native optional number assertion or fixture failure.
    #[error(transparent)]
    OptionalNumber(#[from] ComparisonFailure<Option<u8>, Option<u8>>),
    /// Native optional text assertion or fixture failure.
    #[error(transparent)]
    OptionalText(#[from] ComparisonFailure<Option<&'static str>, Option<&'static str>>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native offset tokens assertion or fixture failure.
    #[error(transparent)]
    OffsetTokens(#[from] ComparisonFailure<TokenAtOffset<u16>, TokenAtOffset<u16>>),
    /// Native size hint assertion or fixture failure.
    #[error(transparent)]
    SizeHint(#[from] ComparisonFailure<TokenSizeHint, TokenSizeHint>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native mapped tokens assertion or fixture failure.
    #[error(transparent)]
    MappedTokens(#[from] ComparisonFailure<Vec<u16>, Vec<u16>>),
    /// Native event assertion or fixture failure.
    #[error(transparent)]
    Event(#[from] ComparisonFailure<WalkEvent<u16>, WalkEvent<u16>>),
    /// Native borrow assertion or fixture failure.
    #[error(transparent)]
    Borrow(#[from] PredicateFailure<NodeOrToken<u8, &'static str>>),
  }

  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;

  use super::NodeOrToken;
  use super::TokenAtOffset;
  use super::WalkEvent;

  #[test]
  fn node_or_token_preserves_variant_through_access_and_mapping() -> Result<(), TestError> {
    let node = NodeOrToken::<u8, &str>::Node(3);
    ensure_that(
      node,
      "borrowing a node must retain its value and variant without inventing a token",
      |subject| subject.as_node() == Some(&3) && subject.as_token().is_none() && subject.as_ref() == NodeOrToken::Node(&3),
    )
    .map(drop)?;
    ensure_eq(
      node.map(u16::from, str::len),
      NodeOrToken::<u16, usize>::Node(3),
      "node mapping must use only the node mapper",
    )
    .map(drop)?;
    ensure_eq(node.into_node(), Some(3), "node extraction must return the node").map(drop)?;
    ensure_eq(node.into_token(), None, "extracting a token from the node variant must return None").map(drop)?;

    let token = NodeOrToken::<u8, &str>::Token("text");
    ensure_that(
      token,
      "borrowing a token must retain its value and variant without inventing a node",
      |subject| subject.as_token() == Some(&"text") && subject.as_node().is_none() && subject.as_ref() == NodeOrToken::Token(&"text"),
    )
    .map(drop)?;
    ensure_eq(
      token.map(u16::from, str::len),
      NodeOrToken::<u16, usize>::Token(4),
      "token mapping must use only the token mapper",
    )
    .map(drop)?;
    ensure_eq(token.into_token(), Some("text"), "token extraction must return the token").map(drop)?;
    ensure_eq(token.into_node(), None, "extracting a node from the token variant must return None").map(drop)?;
    ensure_eq(
      format!("{}", NodeOrToken::<u8, &str>::Node(7)),
      "7".to_owned(),
      "node display must delegate to the contained node",
    )
    .map(drop)?;
    ensure_eq(
      format!("{}", NodeOrToken::<u8, &str>::Token("shown")),
      "shown".to_owned(),
      "display must delegate to the active variant",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn token_at_offset_bias_and_iteration_preserve_left_to_right_order() -> Result<(), TestError> {
    ensure_eq(
      TokenAtOffset::<u8>::Between(1, 2).left_biased(),
      Some(1),
      "left bias must select the left boundary token",
    )
    .map(drop)?;
    ensure_eq(
      TokenAtOffset::<u8>::Between(1, 2).right_biased(),
      Some(2),
      "right bias must select the right boundary token",
    )
    .map(drop)?;
    ensure_eq(
      TokenAtOffset::<u8>::Single(3).left_biased(),
      Some(3),
      "either bias must preserve a single token",
    )
    .map(drop)?;
    ensure_eq(
      TokenAtOffset::<u8>::Single(3).right_biased(),
      Some(3),
      "right bias must preserve a single token",
    )
    .map(drop)?;
    ensure_eq(TokenAtOffset::<u8>::None.right_biased(), None, "biasing no token must remain None").map(drop)?;
    ensure_eq(
      TokenAtOffset::<u8>::None.left_biased(),
      None,
      "left-biasing no token must remain None",
    )
    .map(drop)?;
    ensure_eq(
      TokenAtOffset::<u8>::None.map_tokens(u16::from),
      TokenAtOffset::None,
      "mapping an empty result must remain empty",
    )
    .map(drop)?;
    ensure_eq(
      TokenAtOffset::Single(4_u8).map_tokens(u16::from),
      TokenAtOffset::Single(4_u16),
      "mapping a single result must preserve its value",
    )
    .map(drop)?;
    let none = TokenAtOffset::<u8>::None;
    ensure_eq(
      none.size_hint(),
      (0, Some(0)),
      "an empty result must report an exact zero iterator size",
    )
    .map(drop)?;
    let single = TokenAtOffset::Single(3_u8);
    ensure_eq(
      single.size_hint(),
      (1, Some(1)),
      "a single result must report an exact one-token iterator size",
    )
    .map(drop)?;
    let mut between = TokenAtOffset::Between("left", "right");
    ensure_eq(
      between.size_hint(),
      (2, Some(2)),
      "a boundary result must report an exact two-token iterator size",
    )
    .map(drop)?;
    ensure_eq(between.len(), 2, "a boundary iterator must begin with two tokens").map(drop)?;
    ensure_eq(between.next(), Some("left"), "boundary iteration must yield the left token first").map(drop)?;
    ensure_eq(between.len(), 1, "yielding left must retain one token").map(drop)?;
    ensure_eq(
      between.next(),
      Some("right"),
      "boundary iteration must yield the right token second",
    )
    .map(drop)?;
    ensure_eq(between.next(), None, "an exhausted boundary iterator must stay empty").map(drop)?;
    let mapped = TokenAtOffset::Between(1_u8, 2_u8).map_tokens(u16::from).collect::<Vec<_>>();
    ensure_eq(mapped, vec![1_u16, 2_u16], "mapping must preserve boundary order")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn walk_event_mapping_preserves_enter_leave_polarity() -> Result<(), TestError> {
    ensure_eq(
      WalkEvent::Enter(2_u8).map(u16::from),
      WalkEvent::Enter(2_u16),
      "enter mapping must remain Enter",
    )
    .map(drop)?;
    ensure_eq(
      WalkEvent::Leave(3_u8).map(u16::from),
      WalkEvent::Leave(3_u16),
      "leave mapping must remain Leave",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
