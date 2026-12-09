//! Example that takes the input
//! 1 + 2 * 3 + 4
//! and builds the tree
//! - Marker(Root)
//!   - Marker(Operation)
//!     - Marker(Operation)
//!       - "1" Token(Number)
//!       - "+" Token(Add)
//!       - Marker(Operation)
//!         - "2" Token(Number)
//!         - "*" Token(Mul)
//!         - "3" Token(Number)
//!     - "+" Token(Add)
//!     - "4" Token(Number)

use std::io;
use std::io::Write;
use std::iter::Peekable;

use rowan::BuildError;
use rowan::CursorError;
use rowan::GreenNodeBuilder;
use rowan::NodeOrToken;
use thiserror::Error;

/// Failure to build or print the example tree.
#[derive(Debug, Error)]
enum ExampleError {
  /// The syntax tree could not be built.
  #[error(transparent)]
  Build(#[from] BuildError),
  /// A step through the syntax tree failed.
  #[error(transparent)]
  Cursor(#[from] CursorError),
  /// The rendered tree could not be written.
  #[error(transparent)]
  Io(#[from] io::Error),
  /// The tree is nested too deeply to indent.
  #[error("syntax-tree indentation overflow")]
  IndentationOverflow,
}

#[path = "support/language.rs"]
mod language_support;

language_support::define_language!(Lang, SyntaxKind, Error, [
  Whitespace, Add, Sub, Mul, Div, Number, Error, Operation, Root,
]);

/// Syntax node of the arithmetic language.
type SyntaxNode = rowan::SyntaxNode<Lang>;
/// Syntax node or token of the arithmetic language.
type SyntaxElement = rowan::SyntaxElement<Lang>;

/// Precedence-climbing parser over lexed tokens.
struct Parser<I: Iterator<Item = (SyntaxKind, String)>> {
  /// In-progress green tree.
  builder: GreenNodeBuilder<'static>,
  /// Remaining tokens in source order.
  iter:    Peekable<I>,
}

impl<I: Iterator<Item = (SyntaxKind, String)>> Parser<I> {
  /// Consume whitespace and return the next significant kind.
  fn peek(&mut self) -> Result<Option<SyntaxKind>, BuildError> {
    while self.iter.peek().is_some_and(|&(kind, _)| kind == SyntaxKind::Whitespace) {
      self.bump()?;
    }
    Ok(self.iter.peek().map(|&(kind, _)| kind))
  }

  /// Move one token into the tree.
  fn bump(&mut self) -> Result<(), BuildError> {
    if let Some((token, string)) = self.iter.next() {
      self.builder.token(token.into(), string.as_str())?;
    }
    Ok(())
  }

  /// Parse a number, wrapping any other token in an error node.
  #[allow(
    clippy::single_call_fn,
    reason = "This function parses one operand and recovers from unexpected tokens."
  )]
  fn parse_val(&mut self) -> Result<(), BuildError> {
    match self.peek()? {
      Some(SyntaxKind::Number) => self.bump()?,
      Some(_) => {
        self.builder.start_node(SyntaxKind::Error.into())?;
        self.bump()?;
        self.builder.finish_node()?;
      }
      None => {}
    }
    Ok(())
  }

  /// Parse a left-associative chain of `tokens` whose operands come from `next`.
  fn handle_operation(&mut self, tokens: &[SyntaxKind], next: fn(&mut Self) -> Result<(), BuildError>) -> Result<(), BuildError> {
    let checkpoint = self.builder.checkpoint();
    next(self)?;
    while self.peek()?.is_some_and(|kind| tokens.contains(&kind)) {
      self.builder.start_node_at(&checkpoint, SyntaxKind::Operation.into())?;
      self.bump()?;
      next(self)?;
      self.builder.finish_node()?;
    }
    Ok(())
  }

  /// Parse multiplication and division.
  #[allow(
    clippy::single_call_fn,
    reason = "This function parses the multiplication level of the grammar."
  )]
  fn parse_mul(&mut self) -> Result<(), BuildError> {
    self.handle_operation(&[SyntaxKind::Mul, SyntaxKind::Div], Self::parse_val)
  }

  /// Parse addition and subtraction.
  fn parse_add(&mut self) -> Result<(), BuildError> {
    self.handle_operation(&[SyntaxKind::Add, SyntaxKind::Sub], Self::parse_mul)
  }

  /// Parse the complete input into a root node.
  fn parse(mut self) -> Result<SyntaxNode, ExampleError> {
    self.builder.start_node(SyntaxKind::Root.into())?;
    self.parse_add()?;
    self.builder.finish_node()?;

    Ok(SyntaxNode::new_root(self.builder.finish()?)?)
  }
}

/// Build a syntax tree from lexed tokens.
#[allow(
  clippy::single_call_fn,
  reason = "This function parses any list of tokens. The tests pass in empty and invalid input."
)]
fn parse_tokens(tokens: impl IntoIterator<Item = (SyntaxKind, String)>) -> Result<SyntaxNode, ExampleError> {
  Parser {
    builder: GreenNodeBuilder::new()?,
    iter:    tokens.into_iter().peekable(),
  }
  .parse()
}

/// Return the tokens of the expression shown in the module documentation.
#[allow(
  clippy::single_call_fn,
  reason = "This function returns the input shown in the module documentation. A test parses the same input."
)]
fn documented_tokens() -> Vec<(SyntaxKind, String)> {
  [
    (SyntaxKind::Number, "1"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Add, "+"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Number, "2"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Mul, "*"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Number, "3"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Add, "+"),
    (SyntaxKind::Whitespace, " "),
    (SyntaxKind::Number, "4"),
  ]
  .into_iter()
  .map(|(kind, text)| (kind, text.to_owned()))
  .collect()
}

/// Render a tree with one indented line per node or token.
#[allow(
  clippy::single_call_fn,
  reason = "This function writes the tree to any output. A test writes it to a buffer."
)]
fn write_tree(output: &mut impl Write, element: SyntaxElement) -> Result<(), ExampleError> {
  let mut stack = vec![(0_usize, element)];
  while let Some((indent, current)) = stack.pop() {
    let kind = current.kind();
    write!(output, "{:indent$}", "", indent = indent)?;
    match current {
      NodeOrToken::Node(node) => {
        writeln!(output, "- {kind}")?;
        let child_indent = indent.checked_add(2).ok_or(ExampleError::IndentationOverflow)?;
        let mut remaining = node.last_child_or_token()?;
        while let Some(child) = remaining {
          remaining = child.prev_sibling_or_token()?;
          stack.push((child_indent, child));
        }
      }
      NodeOrToken::Token(token) => writeln!(output, "- \"{}\" {kind}", token.text().escape_debug())?,
    }
  }
  Ok(())
}

fn main() -> Result<(), ExampleError> {
  let ast = parse_tokens(documented_tokens())?;
  let stdout = io::stdout();
  let mut output = stdout.lock();
  write_tree(&mut output, ast.into())
}

#[cfg(test)]
mod tests {
  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// A step through the parsed tree failed.
    #[error(transparent)]
    Step(#[from] rowan::CursorError),
    /// Native example assertion or fixture failure.
    #[error(transparent)]
    Example(#[from] ResultFailure<super::ExampleError>),
    /// Native utf8 assertion or fixture failure.
    #[error(transparent)]
    Utf8(#[from] ResultFailure<std::string::FromUtf8Error>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<rowan::SyntaxNode<Lang>>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<rowan::SyntaxToken<Lang>>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
  }

  use rowan::NodeOrToken;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;

  use super::Lang;
  use super::SyntaxKind;
  use super::documented_tokens;
  use super::parse_tokens;
  use super::write_tree;

  #[test]
  fn parser_preserves_precedence_lossless_text_and_rendered_tree() -> Result<(), TestError> {
    let root = ensure_ok(parse_tokens(documented_tokens()), "the documented tokens must build")?;
    ensure_eq(
      root.to_string(),
      "1 + 2 * 3 + 4".to_owned(),
      "the parsed tree must retain every source token",
    )
    .map(drop)?;

    let mut rendered = Vec::new();
    ensure_ok(write_tree(&mut rendered, root.clone().into()), "the syntax tree must render")?;
    let rendered = ensure_ok(String::from_utf8(rendered), "the rendered syntax tree must be UTF-8")?;
    let expected = concat!(
      "- Root\n", "  - Operation\n", "    - Operation\n", "      - \"1\" Number\n", "      - \" \" Whitespace\n", "      - \"+\" Add\n",
      "      - Operation\n", "        - \" \" Whitespace\n", "        - \"2\" Number\n", "        - \" \" Whitespace\n",
      "        - \"*\" Mul\n", "        - \" \" Whitespace\n", "        - \"3\" Number\n", "      - \" \" Whitespace\n",
      "    - \"+\" Add\n", "    - \" \" Whitespace\n", "    - \"4\" Number\n",
    );
    ensure_eq(
      rendered.to_owned(),
      expected.to_owned(),
      "the documented syntax tree rendering must remain exact",
    )
    .map(drop)?;

    let final_addition = ensure_some(root.children().next().transpose()?, "the root must contain the final addition")?;
    ensure_eq(
      final_addition.kind(),
      SyntaxKind::Operation,
      "the final addition must be the root operation",
    )
    .map(drop)?;
    let left_addition = ensure_some(
      final_addition.children().next().transpose()?,
      "the final addition must contain its left-hand addition",
    )?;
    ensure_eq(
      left_addition.kind(),
      SyntaxKind::Operation,
      "the left-hand addition must remain nested under the final addition",
    )
    .map(drop)?;
    let multiplication = ensure_some(
      left_addition.children().next().transpose()?,
      "the left-hand addition must contain its multiplication operand",
    )?;
    ensure_eq(
      multiplication.kind(),
      SyntaxKind::Operation,
      "multiplication must remain nested inside the left-hand addition",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn parser_wraps_unexpected_values_without_losing_text() -> Result<(), TestError> {
    let root = ensure_ok(parse_tokens([(SyntaxKind::Add, "+".to_owned())]), "recovery input must build")?;
    ensure_eq(root.to_string(), "+".to_owned(), "an unexpected value token must remain lossless").map(drop)?;
    let error = ensure_some(
      root.children().next().transpose()?,
      "an unexpected value must produce an error node",
    )?;
    ensure_eq(error.kind(), SyntaxKind::Error, "the recovery node must have Error kind").map(drop)?;
    let token = ensure_some(
      error
        .children_with_tokens()
        .next()
        .transpose()?
        .and_then(NodeOrToken::into_token),
      "the error node must retain the unexpected token",
    )?;
    ensure_eq(token.kind(), SyntaxKind::Add, "the retained token must preserve its Add kind").map(drop)?;
    ensure_eq(token.text().to_owned(), "+".to_owned(), "the retained token text must remain exact").map(drop)?;

    let empty = ensure_ok(parse_tokens(std::iter::empty()), "empty input must build")?;
    ensure_eq(empty.kind(), SyntaxKind::Root, "empty input must still produce a Root node").map(drop)?;
    ensure_eq(empty.to_string(), String::new(), "empty input must have empty text").map(drop)?;
    ensure_eq(
      empty.children_with_tokens().count(),
      0,
      "empty input must not synthesize an error child",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn language_maps_unknown_raw_kinds_to_error() -> Result<(), PredicateFailure<Vec<(SyntaxKind, SyntaxKind)>>> {
    super::language_support::verify_language::<Lang>().map(drop)
  }
}
