//! Owned and borrowed green-element unions.

use crate::NodeOrToken;
use crate::TextSize;
use crate::green::GreenNode;
use crate::green::GreenToken;
use crate::green::SyntaxKind;

/// An owned immutable green node or token.
pub type GreenElement = NodeOrToken<GreenNode, GreenToken>;

/// A borrowed immutable green node or token handle.
pub type GreenElementRef<'a> = NodeOrToken<&'a GreenNode, &'a GreenToken>;

impl From<GreenNode> for GreenElement {
  fn from(node: GreenNode) -> Self {
    NodeOrToken::Node(node)
  }
}

impl From<GreenToken> for GreenElement {
  fn from(token: GreenToken) -> Self {
    NodeOrToken::Token(token)
  }
}

impl<'a> From<&'a GreenNode> for GreenElementRef<'a> {
  fn from(node: &'a GreenNode) -> Self {
    NodeOrToken::Node(node)
  }
}

impl<'a> From<&'a GreenToken> for GreenElementRef<'a> {
  fn from(token: &'a GreenToken) -> Self {
    NodeOrToken::Token(token)
  }
}

impl GreenElement {
  /// Return this element's raw syntax kind.
  pub fn kind(&self) -> SyntaxKind {
    self.either(GreenNode::kind, GreenToken::kind)
  }

  /// Return this element's UTF-8 byte length.
  pub fn text_len(&self) -> TextSize {
    self.either(GreenNode::text_len, GreenToken::text_len)
  }

  /// Test whether two elements name the same backing allocation and variant.
  pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
    match (self, other) {
      (NodeOrToken::Node(left), NodeOrToken::Node(right)) => left.ptr_eq(right),
      (NodeOrToken::Token(left), NodeOrToken::Token(right)) => left.ptr_eq(right),
      (NodeOrToken::Node(_), NodeOrToken::Token(_)) | (NodeOrToken::Token(_), NodeOrToken::Node(_)) => false,
    }
  }
}

impl GreenElementRef<'_> {
  /// Clone the referenced shared handle into an owned green element.
  pub fn to_owned(self) -> GreenElement {
    match self {
      NodeOrToken::Node(node) => NodeOrToken::Node(node.clone()),
      NodeOrToken::Token(token) => NodeOrToken::Token(token.clone()),
    }
  }

  /// Return this element's raw syntax kind.
  pub fn kind(self) -> SyntaxKind {
    match self {
      NodeOrToken::Node(node) => node.kind(),
      NodeOrToken::Token(token) => token.kind(),
    }
  }

  /// Return this element's UTF-8 byte length.
  pub fn text_len(self) -> TextSize {
    match self {
      NodeOrToken::Node(node) => node.text_len(),
      NodeOrToken::Token(token) => token.text_len(),
    }
  }
}

#[cfg(test)]
mod tests {
  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native owners whose borrowed conversions changed variant.
    #[error(transparent)]
    BorrowedVariants(#[from] PredicateFailure<(GreenNode, GreenToken)>),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<crate::GreenError>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<crate::TextSize, crate::TextSize>),
    /// Native shared element assertion or fixture failure.
    #[error(transparent)]
    SharedElement(#[from] PredicateFailure<(crate::GreenElement, crate::GreenElement)>),
    /// Native shared token assertion or fixture failure.
    #[error(transparent)]
    SharedToken(#[from] PredicateFailure<(GreenToken, GreenToken)>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<GreenToken>),
  }

  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use crate::GreenElement;
  use crate::GreenElementRef;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::NodeOrToken;
  use crate::SyntaxKind;
  use crate::TextSize;

  #[test]
  fn owned_and_borrowed_elements_preserve_variant_metadata_and_identity() -> Result<(), TestError> {
    let token = ensure_ok(GreenToken::new(SyntaxKind(1), "text"), "the element token fixture must allocate")?;
    let node = ensure_ok(
      GreenNode::new(SyntaxKind(2), [GreenElement::from(token.clone())]),
      "the element node fixture must allocate",
    )?;
    let owned_node = GreenElement::from(node.clone());
    let owned_token = GreenElement::from(token.clone());

    ensure_eq(owned_node.kind(), SyntaxKind(2), "owned node metadata must retain its kind")?;
    ensure_eq(
      owned_node.text_len(),
      TextSize::from(4),
      "owned node metadata must retain its aggregate byte length",
    )?;
    ensure_eq(owned_token.kind(), SyntaxKind(1), "owned token metadata must retain its kind")?;
    ensure_eq(
      owned_token.text_len(),
      TextSize::from(4),
      "owned token metadata must retain its byte length",
    )?;
    ensure_that(
      (owned_node.to_owned(), owned_token.to_owned()),
      "allocation identity must never cross node and token variants",
      |(left, right)| !left.ptr_eq(right),
    )?;

    let borrowed_node = GreenElementRef::from(&node);
    ensure_eq(borrowed_node.kind(), SyntaxKind(2), "borrowed node metadata must retain its kind")?;
    ensure_eq(
      borrowed_node.text_len(),
      TextSize::from(4),
      "borrowed node metadata must retain its byte length",
    )?;
    ensure_that(
      (borrowed_node.to_owned(), owned_node.to_owned()),
      "owning a borrowed node must clone its shared handle",
      |(left, right)| left.ptr_eq(right),
    )?;

    let borrowed_token = GreenElementRef::from(&token);
    ensure_eq(borrowed_token.kind(), SyntaxKind(1), "borrowed token metadata must retain its kind")?;
    ensure_eq(
      borrowed_token.text_len(),
      TextSize::from(4),
      "borrowed token metadata must retain its byte length",
    )?;
    let cloned_token = ensure_some(
      borrowed_token.to_owned().into_token(),
      "owning a borrowed token must preserve the token variant",
    )?;
    ensure_that(
      (cloned_token.to_owned(), token.to_owned()),
      "owning a borrowed token must clone its shared handle",
      |(left, right)| left.ptr_eq(right),
    )?;
    ensure_that(
      (node, token),
      "borrowed conversion must preserve both discriminants",
      |(node, token)| {
        matches!(GreenElementRef::from(node), NodeOrToken::Node(_)) && matches!(GreenElementRef::from(token), NodeOrToken::Token(_))
      },
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
