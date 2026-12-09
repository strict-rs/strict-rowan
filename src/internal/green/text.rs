//! Reading the text of a green tree by offset, without recursion or working storage.

use crate::NodeOrToken;
use crate::TextRange;
use crate::TextSize;
use crate::internal::green::GreenNode;
use crate::internal::green::GreenToken;

/// The tokens that hold text, in source order, each with its range relative to the node read.
///
/// Tokens without text are skipped, because they hold no byte of the text.
#[derive(Debug, Clone)]
pub(in crate::internal) struct TextTokens<'tree> {
  /// Node whose text is read.
  node:     &'tree GreenNode,
  /// Offset of the next unread byte, relative to `node`.
  position: TextSize,
}

/// Find the token that holds the byte at `offset`, with the token's start relative to `root`.
///
/// Returns `None` when `offset` is at or past the end of the text.
#[allow(
  clippy::single_call_fn,
  reason = "This function holds the descent by offset. A test calls it directly."
)]
fn token_containing(root: &GreenNode, offset: TextSize) -> Option<(TextSize, &GreenToken)> {
  let mut node = root;
  let mut node_start = TextSize::default();
  let mut relative = offset;
  loop {
    let records = node.child_records();
    let following = records.partition_point(|child| child.rel_offset() <= relative);
    let child = records.get(following.checked_sub(1)?)?;
    let within = relative.checked_sub(child.rel_offset())?;
    let child_start = node_start.checked_add(child.rel_offset())?;
    match child.as_ref() {
      NodeOrToken::Node(inner) => {
        node = inner;
        node_start = child_start;
        relative = within;
      }
      NodeOrToken::Token(token) => return (within < token.text_len()).then_some((child_start, token)),
    }
  }
}

impl<'tree> TextTokens<'tree> {
  /// Read `node` from the token that holds the byte at `position`.
  pub(in crate::internal) const fn starting_at(node: &'tree GreenNode, position: TextSize) -> Self {
    Self {
      node,
      position,
    }
  }
}

impl<'tree> Iterator for TextTokens<'tree> {
  type Item = (TextRange, &'tree GreenToken);

  fn next(&mut self) -> Option<Self::Item> {
    let (start, token) = token_containing(self.node, self.position)?;
    let end = start.checked_add(token.text_len())?;
    self.position = end;
    Some((TextRange::new(start, end), token))
  }
}

#[cfg(test)]
mod tests {
  /// Range and text of every token read, in source order.
  type Chunks = Vec<(TextRange, String)>;
  /// Start and text of the token found at one offset.
  type Found = Option<(TextSize, String)>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native token sequence mismatch.
    #[error(transparent)]
    Chunks(#[from] ComparisonFailure<Chunks, Chunks>),
    /// Native token lookup mismatch.
    #[error(transparent)]
    Found(#[from] ComparisonFailure<Found, Found>),
  }

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;

  use super::TextTokens;
  use super::token_containing;
  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::TextSize;

  /// Construct a token fixture through the public fallible constructor.
  fn token(text: &str) -> Result<GreenElement, ResultFailure<GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(1), text), "the token fixture must allocate").map(GreenElement::from)
  }

  /// Construct a node fixture through the public fallible constructor.
  fn node(children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(GreenNode::new(SyntaxKind(0), children), "the node fixture must allocate")
  }

  /// Build the absolute range of one expected token.
  fn range(start: u32, end: u32) -> TextRange {
    TextRange::new(TextSize::from(start), TextSize::from(end))
  }

  /// Read every token from `position` to the end of `root`.
  fn chunks_from(root: &GreenNode, position: u32) -> Chunks {
    TextTokens::starting_at(root, TextSize::from(position))
      .map(|(token_range, token)| (token_range, token.text().to_owned()))
      .collect()
  }

  #[test]
  fn tokens_are_read_in_order_past_elements_without_text() -> Result<(), TestError> {
    let empty = node(iter::empty())?;
    let branch = node([
      GreenElement::from(empty.clone()),
      token("\u{3b2}c")?,
      token("")?,
      GreenElement::from(empty.clone()),
    ])?;
    let root = node([
      token("a")?,
      GreenElement::from(empty.clone()),
      GreenElement::from(branch),
      GreenElement::from(empty),
      token("d")?,
    ])?;
    ensure_eq(
      chunks_from(&root, 0),
      vec![
        (range(0, 1), "a".to_owned()),
        (range(1, 4), "\u{3b2}c".to_owned()),
        (range(4, 5), "d".to_owned()),
      ],
      "reading from the start must yield every token that holds text, with its range",
    )
    .map(drop)?;
    ensure_eq(
      chunks_from(&root, 2),
      vec![(range(1, 4), "\u{3b2}c".to_owned()), (range(4, 5), "d".to_owned())],
      "reading from inside a token must start with that whole token",
    )
    .map(drop)?;
    ensure_eq(chunks_from(&root, 5), Vec::new(), "reading from the end must yield nothing").map(drop)?;
    ensure_eq(
      chunks_from(&node(iter::empty())?, 0),
      Vec::new(),
      "a node without text must yield nothing",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn the_token_at_an_offset_is_found_through_nested_nodes() -> Result<(), TestError> {
    let mut root = node([token("x")?, token("yz")?])?;
    for _ in 0..200 {
      root = node([GreenElement::from(node(iter::empty())?), GreenElement::from(root)])?;
    }
    let found = |offset: u32| token_containing(&root, TextSize::from(offset)).map(|(start, token)| (start, token.text().to_owned()));
    ensure_eq(
      found(0),
      Some((TextSize::from(0), "x".to_owned())),
      "the first byte must be found below every level of nesting",
    )
    .map(drop)?;
    ensure_eq(
      found(2),
      Some((TextSize::from(1), "yz".to_owned())),
      "a byte inside a token must report the start of that token",
    )
    .map(drop)?;
    ensure_eq(found(3), None, "the end of the text holds no byte")
      .map(drop)
      .map_err(TestError::from)
  }
}
