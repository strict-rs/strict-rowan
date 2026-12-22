use super::GreenTokenData;
use crate::GreenNodeData;
use crate::NodeOrToken;
use crate::TextSize;
use crate::green::GreenNode;
use crate::green::GreenToken;
use crate::green::SyntaxKind;
use crate::strict;

/// A shared child of a green syntax node.
pub type GreenElement = NodeOrToken<GreenNode, GreenToken>;
/// A borrowed child including its underlying green data.
pub type GreenElementRef<'a> = NodeOrToken<&'a GreenNodeData, &'a GreenTokenData>;

impl From<GreenNode> for GreenElement {
  #[inline]
  fn from(node: GreenNode) -> Self {
    Self::Node(node)
  }
}

impl<'a> From<&'a GreenNode> for GreenElementRef<'a> {
  #[inline]
  fn from(node: &'a GreenNode) -> Self {
    NodeOrToken::Node(node)
  }
}

impl From<GreenToken> for GreenElement {
  #[inline]
  fn from(token: GreenToken) -> Self {
    Self::Token(token)
  }
}

impl<'a> From<&'a GreenToken> for GreenElementRef<'a> {
  #[inline]
  fn from(token: &'a GreenToken) -> Self {
    NodeOrToken::Token(token)
  }
}

impl GreenElementRef<'_> {
  /// Share the original allocation in an owned handle.
  #[must_use]
  pub fn to_owned(self) -> GreenElement {
    match self {
      NodeOrToken::Node(it) => NodeOrToken::Node(it.to_owned()),
      NodeOrToken::Token(it) => NodeOrToken::Token(it.to_owned()),
    }
  }

  /// Returns kind of this element.
  #[inline]
  #[must_use]
  #[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "Upstream function pointers and fully qualified calls take a reference to the green view."
  )]
  pub fn kind(&self) -> SyntaxKind {
    strict::kind(*self)
  }

  /// Returns the length of the text covered by this element.
  #[inline]
  #[must_use]
  pub fn text_len(self) -> TextSize {
    match self {
      NodeOrToken::Node(it) => it.text_len(),
      NodeOrToken::Token(it) => it.text_len(),
    }
  }

  /// Full width used to lay out a child within its parent.
  #[inline]
  pub(crate) fn text_len_including_trivia(self) -> TextSize {
    match self {
      NodeOrToken::Node(it) => it.text_len(),
      NodeOrToken::Token(it) => it.text_len_including_trivia(),
    }
  }
}

impl GreenElement {
  /// Kind of this element.
  #[inline]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.as_deref().kind()
  }

  /// Length of the element's text, excluding a token's own attached trivia.
  #[inline]
  #[must_use]
  pub fn text_len(&self) -> TextSize {
    self.as_deref().text_len()
  }
}
