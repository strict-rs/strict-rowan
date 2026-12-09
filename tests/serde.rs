//! Wire contract of the optional `serde` feature.

#[cfg(feature = "serde")]
#[cfg(test)]
mod tests {
  use rowan::GreenNodeBuilder;
  use rowan::Language;
  use rowan::SyntaxKind as RawSyntaxKind;
  use rowan::SyntaxNode;
  use serde_json::Value;
  use serde_json::json;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_that;

  /// Native construction, serialization, and wire-contract assertion failures.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// A syntax fixture failed to build.
    #[error(transparent)]
    Build(#[from] ResultFailure<rowan::BuildError>),
    /// The fixture's root cursor could not be created.
    #[error(transparent)]
    Cursor(#[from] ResultFailure<rowan::CursorError>),
    /// The complete syntax tree failed to serialize.
    #[error(transparent)]
    Serialize(#[from] ResultFailure<serde_json::Error>),
    /// The serialized document differed from the wire contract.
    #[error(transparent)]
    Wire(#[from] ComparisonFailure<Value, Value>),
    /// A node or token acquired fields belonging to the other variant.
    #[error(transparent)]
    Shape(#[from] PredicateFailure<(Value, Value)>),
  }

  /// Syntax kinds used by the serialized fixture.
  #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
  enum TestKind {
    /// Root node.
    Root,
    /// Nested node with one token.
    Branch,
    /// Any token.
    Token,
    /// Node without children.
    Empty,
    /// Fallback for unknown raw kinds.
    Error,
  }

  /// Language marker for the serialized fixture.
  #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
  struct TestLanguage;

  impl Language for TestLanguage {
    type Kind = TestKind;

    fn kind_from_raw(raw: RawSyntaxKind) -> Self::Kind {
      match raw.0 {
        0 => TestKind::Root,
        1 => TestKind::Branch,
        2 => TestKind::Token,
        3 => TestKind::Empty,
        4.. => TestKind::Error,
      }
    }

    fn kind_to_raw(kind: Self::Kind) -> RawSyntaxKind {
      RawSyntaxKind(match kind {
        TestKind::Root => 0,
        TestKind::Branch => 1,
        TestKind::Token => 2,
        TestKind::Empty => 3,
        TestKind::Error => 4,
      })
    }
  }

  #[test]
  fn serde_feature_serializes_nested_nodes_tokens_and_empty_nodes() -> Result<(), TestError> {
    let mut builder = ensure_ok(GreenNodeBuilder::new(), "the builder must allocate")?;
    ensure_ok(builder.start_node(TestLanguage::kind_to_raw(TestKind::Root)), "the root must open")?;
    ensure_ok(
      builder.token(TestLanguage::kind_to_raw(TestKind::Token), "a"),
      "the first token must build",
    )?;
    ensure_ok(
      builder.start_node(TestLanguage::kind_to_raw(TestKind::Branch)),
      "the branch must open",
    )?;
    ensure_ok(
      builder.token(TestLanguage::kind_to_raw(TestKind::Token), "\u{3b2}"),
      "the Unicode token must build",
    )?;
    ensure_ok(builder.finish_node(), "the branch must finish")?;
    ensure_ok(
      builder.start_node(TestLanguage::kind_to_raw(TestKind::Empty)),
      "the empty node must open",
    )?;
    ensure_ok(builder.finish_node(), "the empty node must finish")?;
    ensure_ok(builder.finish_node(), "the root must finish")?;
    let green = ensure_ok(builder.finish(), "the green root must finish")?;
    let root = ensure_ok(SyntaxNode::<TestLanguage>::new_root(green), "the root cursor must allocate")?;

    let actual = ensure_ok(serde_json::to_value(root), "the typed syntax root must serialize")?;
    let expected = json!({
      "kind": "Root",
      "text_range": [0, 3],
      "children": [
        {
          "kind": "Token",
          "text_range": [0, 1],
          "text": "a"
        },
        {
          "kind": "Branch",
          "text_range": [1, 3],
          "children": [
            {
              "kind": "Token",
              "text_range": [1, 3],
              "text": "\u{3b2}"
            }
          ]
        },
        {
          "kind": "Empty",
          "text_range": [3, 3],
          "children": []
        }
      ]
    });

    let wire = ensure_eq(
      actual,
      expected,
      "serialization must preserve the complete node and token wire contract",
    )?;
    ensure_that(
      wire,
      "nodes must omit token text fields and tokens must omit node children fields",
      |compared| {
        compared.0.as_object().is_some_and(|root_fields| {
          !root_fields.contains_key("text")
            && root_fields
              .get("children")
              .and_then(Value::as_array)
              .and_then(|children| children.first())
              .and_then(Value::as_object)
              .is_some_and(|token| !token.contains_key("children"))
        })
      },
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
