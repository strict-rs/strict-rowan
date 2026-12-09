//! Shared language fixture for typed API tests.

use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher as _;

use strict_test_support::ComparisonFailure;
use strict_test_support::ResultFailure;
use strict_test_support::ensure_eq;
use strict_test_support::ensure_ok;
use thiserror::Error;

use crate::CursorError;
use crate::GreenElement;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenToken;
use crate::Language;
use crate::SyntaxKind;
use crate::SyntaxNode;
use crate::WalkEvent;
use crate::cursor;

/// Native actual and expected handle sizes, or their complete mismatch.
pub(in crate::internal) type WordSizeComparison = Result<(usize, usize), ComparisonFailure<usize, usize>>;

/// Native hash values, or their complete mismatch.
pub(in crate::internal) type HashComparison = Result<(u64, u64), ComparisonFailure<u64, u64>>;

/// Identity language used to compare raw and typed behavior without conversion noise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::internal) struct TestLanguage;

impl Language for TestLanguage {
  type Kind = SyntaxKind;

  fn kind_from_raw(raw: SyntaxKind) -> Self::Kind {
    raw
  }

  fn kind_to_raw(kind: Self::Kind) -> SyntaxKind {
    kind
  }
}

/// Assert a locked one-machine-word representation for one handle type.
pub(in crate::internal) fn ensure_one_word<Value>(message: &'static str) -> WordSizeComparison {
  ensure_eq(size_of::<Value>(), size_of::<usize>(), message)
}

/// Compare two hashes produced by a caller-selected semantic or identity hash function.
pub(in crate::internal) fn ensure_same_hash<Value>(
  left: &Value,
  right: &Value,
  hash: impl Fn(&Value, &mut DefaultHasher),
  message: &'static str,
) -> HashComparison {
  let mut left_hash = DefaultHasher::new();
  hash(left, &mut left_hash);
  let mut right_hash = DefaultHasher::new();
  hash(right, &mut right_hash);
  ensure_eq(left_hash.finish(), right_hash.finish(), message)
}

/// Failure to build a syntax-tree fixture.
#[derive(Debug, Error)]
pub(in crate::internal) enum FixtureError {
  /// A green node or token could not be built.
  #[error(transparent)]
  Green(#[from] ResultFailure<GreenError>),
  /// The root cursor could not be created.
  #[error(transparent)]
  Cursor(#[from] ResultFailure<CursorError>),
}

/// Create the raw root cursor of a green fixture.
pub(in crate::internal) fn raw_root(green: GreenNode) -> Result<cursor::SyntaxNode, FixtureError> {
  ensure_ok(cursor::SyntaxNode::new_root(green), "the fixture root cursor must allocate").map_err(FixtureError::from)
}

/// Create the typed root cursor of a green fixture.
pub(in crate::internal) fn typed_root(green: GreenNode) -> Result<SyntaxNode<TestLanguage>, FixtureError> {
  raw_root(green).map(SyntaxNode::from)
}

/// Build a typed root containing one direct token for cross-module typed tests.
pub(in crate::internal) fn typed_token_root(
  root_kind: SyntaxKind,
  token_kind: SyntaxKind,
  text: &str,
) -> Result<SyntaxNode<TestLanguage>, FixtureError> {
  let token = ensure_ok(GreenToken::new(token_kind, text), "the shared typed token must allocate")?;
  let root = ensure_ok(
    GreenNode::new(root_kind, [GreenElement::from(token)]),
    "the shared typed root must allocate",
  )?;
  typed_root(root)
}

/// Convert preorder events into an observable enter/leave and kind trace, or return the failed
/// step.
pub(in crate::internal) fn event_trace<Element>(
  steps: impl IntoIterator<Item = Result<WalkEvent<Element>, CursorError>>,
  kind: impl Fn(Element) -> SyntaxKind,
) -> Result<Vec<(bool, SyntaxKind)>, CursorError> {
  steps
    .into_iter()
    .map(|step| {
      step.map(|event| match event {
        WalkEvent::Enter(element) => (true, kind(element)),
        WalkEvent::Leave(element) => (false, kind(element)),
      })
    })
    .collect()
}
