//! In this tutorial, we will write parser
//! and evaluator of arithmetic S-expressions,
//! which look like this:
//! ```
//! (+ (* 15 2) 62)
//! ```
//!
//! It's suggested to read the conceptual overview of the design
//! alongside this tutorial:
//! <https://rust-analyzer.github.io/book/contributing/syntax.html>

use std::fmt;
use std::io;
use std::io::Write as _;

use rowan::Language as _;

#[path = "support/language.rs"]
mod language_support;

language_support::define_language!(Lang, SyntaxKind, Error, [
  LeftParen, RightParen, Word, Whitespace, Error, List, Atom, Root,
]);

/// `GreenNode` is an immutable tree, which is cheap to change,
/// but doesn't contain offsets and parent pointers.
use rowan::GreenNode;
/// You can construct `GreenNodes` by hand, but a builder
/// is helpful for top-down parsers: it maintains a stack
/// of currently in-progress nodes
use rowan::GreenNodeBuilder;

/// Syntax errors recorded while the parser recovers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParseError {
  /// A `)` without a matching `(`.
  UnmatchedRightParen,
  /// A `(` still open at the end of input.
  MissingRightParen,
}

/// The parse results are stored as a "green tree".
/// We'll discuss working with the results later
struct Parse {
  /// Immutable tree covering the complete input.
  green_node: GreenNode,
  /// Syntax errors in source order.
  errors:     Vec<ParseError>,
}

/// Now, let's write a parser.
struct Parser {
  /// input tokens, including whitespace,
  /// in *reverse* order.
  tokens:  Vec<(SyntaxKind, String)>,
  /// the in-progress tree.
  builder: GreenNodeBuilder<'static>,
  /// the list of syntax errors we've accumulated
  /// so far.
  errors:  Vec<ParseError>,
}

/// The outcome of parsing a single S-expression
enum SexpRes {
  /// An S-expression (i.e. an atom, or a list) was successfully parsed
  Ok,
  /// Nothing was parsed, as no significant tokens remained
  Eof,
  /// An unexpected ')' was found
  RParen,
}

impl Parser {
  /// Parse the complete input into a root node.
  fn parse(mut self) -> Parse {
    self.builder.start_node(SyntaxKind::Root.into());
    while self.parse_root_item() {}
    self.builder.finish_node();
    Parse {
      green_node: self.builder.finish(),
      errors:     self.errors,
    }
  }

  /// Parse or recover one root-level expression and report whether parsing should continue.
  fn parse_root_item(&mut self) -> bool {
    match self.sexp() {
      SexpRes::Eof => false,
      SexpRes::RParen => {
        self.builder.start_node(SyntaxKind::Error.into());
        self.errors.push(ParseError::UnmatchedRightParen);
        self.bump();
        self.builder.finish_node();
        true
      }
      SexpRes::Ok => true,
    }
  }

  /// Parse a parenthesized list, starting at its `(`.
  fn list(&mut self) {
    self.builder.start_node(SyntaxKind::List.into());
    self.bump();
    while self.parse_list_item() {}
    self.builder.finish_node();
  }

  /// Parse one list item and report whether the current list remains open.
  fn parse_list_item(&mut self) -> bool {
    match self.sexp() {
      SexpRes::Eof => {
        self.errors.push(ParseError::MissingRightParen);
        false
      }
      SexpRes::RParen => {
        self.bump();
        false
      }
      SexpRes::Ok => true,
    }
  }

  /// Parse one S-expression after any leading whitespace.
  fn sexp(&mut self) -> SexpRes {
    self.skip_ws();
    let Some(kind) = self.current() else { return SexpRes::Eof };
    match kind {
      SyntaxKind::LeftParen => self.list(),
      SyntaxKind::Word => {
        self.builder.start_node(SyntaxKind::Atom.into());
        self.bump();
        self.builder.finish_node();
      }
      SyntaxKind::Error => self.bump(),
      SyntaxKind::Whitespace => self.skip_ws(),
      SyntaxKind::RightParen => return SexpRes::RParen,
      SyntaxKind::List | SyntaxKind::Atom | SyntaxKind::Root => {
        self.builder.start_node(SyntaxKind::Error.into());
        self.bump();
        self.builder.finish_node();
      }
    }
    SexpRes::Ok
  }

  /// Advance one token, adding it to the current branch of the tree builder.
  fn bump(&mut self) {
    if let Some((kind, text)) = self.tokens.pop() {
      self.builder.token(kind.into(), text.as_str());
    }
  }

  /// Peek at the first unprocessed token
  fn current(&self) -> Option<SyntaxKind> {
    self.tokens.last().map(|&(kind, _)| kind)
  }

  /// Move any whitespace at the current position into the tree.
  fn skip_ws(&mut self) {
    while self.current() == Some(SyntaxKind::Whitespace) {
      self.bump();
    }
  }
}

/// Run the parser over a complete input.
/// The resulting tree retains malformed tokens alongside syntax diagnostics.
#[allow(
  clippy::single_call_fn,
  reason = "This function lexes and parses one input. The parser tests call it directly."
)]
fn parse(text: &str) -> Parse {
  let mut tokens = lex(text);
  tokens.reverse();
  Parser {
    tokens,
    builder: GreenNodeBuilder::new(),
    errors: Vec::new(),
  }
  .parse()
}

/// To work with the parse results we need a view into the
/// green tree - the Syntax tree.
/// It is also immutable, like a `GreenNode`,
/// but it contains parent pointers, offsets, and
/// has identity semantics.
type SyntaxNode = rowan::SyntaxNode<Lang>;
/// Syntax token of the S-expression language.
type SyntaxToken = rowan::SyntaxToken<Lang>;

impl Parse {
  /// View the green tree as a syntax tree.
  fn syntax(&self) -> SyntaxNode {
    SyntaxNode::new_root(self.green_node.clone())
  }

  /// Borrow the recorded syntax errors.
  fn errors(&self) -> &[ParseError] {
    &self.errors
  }

  /// View the syntax tree as a typed AST root.
  fn root(&self) -> Option<Root> {
    Root::cast(self.syntax())
  }
}

impl fmt::Debug for Parse {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter
      .debug_struct("Parse")
      .field("green_node", &self.green_node)
      .field("errors", &self.errors())
      .finish()
  }
}

/// So far, we've been working with a homogeneous untyped tree.
/// It's nice to provide generic tree operations, like traversals,
/// but it's a bad fit for semantic analysis.
/// This crate itself does not provide AST facilities directly,
/// but it is possible to layer AST on top of `SyntaxNode` API.
/// Let's write a function to evaluate S-expression.
///
/// For that, let's define AST nodes.
/// It'll be quite a bunch of repetitive code, so we'll use a macro.
///
/// For a real language, you'd want to generate an AST. I find a
/// combination of `serde`, `ron` and `tera` crates invaluable for that!
macro_rules! ast_node {
  ($ast:ident, $kind:ident) => {
    #[derive(PartialEq, Eq, Hash)]
    #[repr(transparent)]
    struct $ast(SyntaxNode);

    impl $ast {
      /// Wrap a syntax node of the matching kind.
      #[allow(
        clippy::single_call_fn,
        reason = "This function checks a node's kind before wrapping it."
      )]
      fn cast(node: SyntaxNode) -> Option<Self> {
        if node.kind() == SyntaxKind::$kind {
          Some(Self(node))
        } else {
          None
        }
      }
    }
  };
}

ast_node!(Root, Root);
ast_node!(Atom, Atom);
ast_node!(List, List);

/// One expression: an atom or a list.
enum Sexp {
  /// Number or operator.
  Atom(Atom),
  /// Parenthesized operation.
  List(List),
}

impl Sexp {
  /// Wrap an atom or list node.
  #[allow(
    clippy::single_call_fn,
    reason = "This function tries both expression types for one node."
  )]
  fn cast(node: SyntaxNode) -> Option<Self> {
    Atom::cast(node.clone())
      .map(Self::Atom)
      .or_else(|| List::cast(node).map(Self::List))
  }

  /// Evaluate the expression, or return `None` when it has no value.
  fn eval(&self) -> Option<i64> {
    match *self {
      Self::Atom(ref atom) => atom.eval(),
      Self::List(ref list) => list.eval(),
    }
  }
}

/// Iterate over the expressions directly inside a root or list node.
fn sexps(parent: &SyntaxNode) -> impl Iterator<Item = Sexp> + use<> {
  parent.children().filter_map(Sexp::cast)
}

/// Arithmetic operator at the head of a list.
enum Op {
  /// Addition.
  Add,
  /// Subtraction.
  Sub,
  /// Division.
  Div,
  /// Multiplication.
  Mul,
}

impl Atom {
  /// Return the atom's only token.
  fn token(&self) -> Option<SyntaxToken> {
    self.0.first_token()
  }

  /// Read the atom as a number.
  fn eval(&self) -> Option<i64> {
    self.token()?.text().parse().ok()
  }

  /// Read the atom as an operator.
  fn as_op(&self) -> Option<Op> {
    match self.token()?.text() {
      "+" => Some(Op::Add),
      "-" => Some(Op::Sub),
      "*" => Some(Op::Mul),
      "/" => Some(Op::Div),
      _ => None,
    }
  }
}

impl List {
  /// Apply the operator to its two operands with checked arithmetic.
  fn eval(&self) -> Option<i64> {
    let mut items = sexps(&self.0);
    let Sexp::Atom(head) = items.next()? else {
      return None;
    };
    let operator = head.as_op()?;
    let arg1 = items.next()?.eval()?;
    let arg2 = items.next()?.eval()?;
    match operator {
      Op::Add => arg1.checked_add(arg2),
      Op::Sub => arg1.checked_sub(arg2),
      Op::Mul => arg1.checked_mul(arg2),
      Op::Div => arg1.checked_div(arg2),
    }
  }
}

/// Evaluate every top-level expression in source order.
#[allow(
  clippy::single_call_fn,
  reason = "This function returns the result of each expression. A test compares the results."
)]
fn evaluate(text: &str) -> Vec<Option<i64>> {
  parse(text)
    .root()
    .into_iter()
    .flat_map(|root| sexps(&root.0))
    .map(|sexp| sexp.eval())
    .collect()
}

/// Expressions evaluated by the example binary.
const EXAMPLE_SEXPS: &str = "
92
(+ 62 30)
(/ 92 0)
nan
(+ (* 15 2) 62)
";

fn main() -> io::Result<()> {
  let results = evaluate(EXAMPLE_SEXPS);
  let stderr = io::stderr();
  let mut output = stderr.lock();
  for result in results {
    match result {
      Some(number) => writeln!(output, "{number}")?,
      None => writeln!(output, "no value")?,
    }
  }
  Ok(())
}

/// Split the input string into a flat list of tokens
/// (such as `LeftParen`, Word, and Whitespace)
#[allow(
  clippy::single_call_fn,
  reason = "The tutorial presents lexing as its own function."
)]
fn lex(text: &str) -> Vec<(SyntaxKind, String)> {
  fn tok(kind: SyntaxKind) -> m_lexer::TokenKind {
    m_lexer::TokenKind(rowan::SyntaxKind::from(kind).0)
  }

  let lexer = m_lexer::LexerBuilder::new()
    .error_token(tok(SyntaxKind::Error))
    .tokens(&[
      (tok(SyntaxKind::LeftParen), r"\("),
      (tok(SyntaxKind::RightParen), r"\)"),
      (tok(SyntaxKind::Word), r"[^\s()]+"),
      (tok(SyntaxKind::Whitespace), r"\s+"),
    ])
    .build();

  lexer
    .tokenize(text)
    .into_iter()
    .scan(text, |remaining, token| {
      let token_text = remaining.get(..token.len)?.to_owned();
      *remaining = remaining.get(token.len..)?;
      Some((Lang::kind_from_raw(rowan::SyntaxKind(token.kind.0)), token_text))
    })
    .collect()
}

#[cfg(test)]
mod tests {
  super::language_support::parser_tests!(Lang, SyntaxKind,
    /// Native parse errors assertion or fixture failure.
    #[error(transparent)]
    ParseErrors(#[from] ComparisonFailure<Vec<ParseError>, [ParseError; 2]>),
    /// Native values assertion or fixture failure.
    #[error(transparent)]
    Values(#[from] ComparisonFailure<Vec<Option<i64>>, [Option<i64>; 5]>),
    /// Native invalid values assertion or fixture failure.
    #[error(transparent)]
    InvalidValues(#[from] ComparisonFailure<Vec<Option<i64>>, [Option<i64>; 3]>),
    /// Native errors assertion or fixture failure.
    #[error(transparent)]
    Errors(#[from] PredicateFailure<Vec<ParseError>>),
  );

  use rowan::NodeOrToken;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::Lang;
  use super::ParseError;
  use super::SyntaxKind;
  use super::evaluate;
  use super::parse;

  #[test]
  fn parser_builds_lossless_nested_tree_without_errors() -> Result<(), TestError> {
    let text = "(+ (* 15 2) 62)";
    let parsed = parse(text);
    ensure_that(
      parsed.errors().to_owned(),
      "balanced input must not produce parse errors",
      |subject| subject.is_empty(),
    )
    .map(drop)?;
    let root = parsed.syntax();
    ensure_eq(root.kind(), SyntaxKind::Root, "the parsed syntax must have a Root node").map(drop)?;
    ensure_eq(root.to_string(), text.to_owned(), "the parsed tree must remain lossless").map(drop)?;
    ensure_eq(format!("{:?}", root), "Root@0..15".to_owned(), "the root range must span the input").map(drop)?;
    ensure_eq(root.children().count(), 1, "the root must contain one top-level list").map(drop)?;

    let list = ensure_some(root.children().next(), "the root must contain its list")?;
    ensure_eq(list.kind(), SyntaxKind::List, "the top-level child must be a List").map(drop)?;
    let children = list
      .children_with_tokens()
      .map(|child| format!("{:?}@{:?}", child.kind(), child.text_range()))
      .collect::<Vec<_>>()
      .join("|");
    let expected = concat!(
      "LeftParen@0..1|", "Atom@1..2|", "Whitespace@2..3|", "List@3..11|", "Whitespace@11..12|", "Atom@12..14|", "RightParen@14..15",
    );
    ensure_eq(
      children.to_owned(),
      expected.to_owned(),
      "the list must preserve token kinds, node kinds, ranges, whitespace, and source order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn parser_recovers_from_unbalanced_parentheses() -> Result<(), TestError> {
    let parsed = parse(") (");
    ensure_eq(
      parsed.errors().to_owned(),
      [ParseError::UnmatchedRightParen, ParseError::MissingRightParen],
      "unbalanced parentheses must produce ordered typed errors",
    )
    .map(drop)?;
    let root = parsed.syntax();
    ensure_eq(root.to_string(), ") (".to_owned(), "recovery must preserve every source byte").map(drop)?;

    let mut recovered_nodes = root.children();
    let unmatched = ensure_some(recovered_nodes.next(), "recovery must retain the unmatched right parenthesis")?;
    ensure_eq(
      unmatched.kind(),
      SyntaxKind::Error,
      "the unmatched right parenthesis must be under Error",
    )
    .map(drop)?;
    let unmatched_token = ensure_some(
      unmatched.children_with_tokens().next().and_then(NodeOrToken::into_token),
      "the Error node must retain the right-parenthesis token",
    )?;
    ensure_eq(
      unmatched_token.kind(),
      SyntaxKind::RightParen,
      "the unmatched token must preserve RightParen kind",
    )
    .map(drop)?;

    let unterminated = ensure_some(recovered_nodes.next(), "recovery must retain the unterminated list")?;
    ensure_eq(
      unterminated.kind(),
      SyntaxKind::List,
      "the unterminated left parenthesis must be under List",
    )
    .map(drop)?;
    let unterminated_token = ensure_some(
      unterminated.children_with_tokens().next().and_then(NodeOrToken::into_token),
      "the List node must retain the left-parenthesis token",
    )?;
    ensure_eq(
      unterminated_token.kind(),
      SyntaxKind::LeftParen,
      "the unterminated token must preserve LeftParen kind",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn evaluator_distinguishes_values_and_invalid_expressions() -> Result<(), TestError> {
    let results = evaluate(super::EXAMPLE_SEXPS);
    ensure_eq(
      results.to_owned(),
      [Some(92), Some(92), None, None, Some(92)],
      "evaluation must distinguish arithmetic values from division-by-zero and non-number failures",
    )
    .map(drop)?;
    let invalid = evaluate("(+ 9223372036854775807 1)\n(% 1 2)\n(/ -9223372036854775808 -1)");
    ensure_eq(
      invalid.to_owned(),
      [None, None, None],
      "checked addition, invalid operators, and checked division overflow must all return None",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
