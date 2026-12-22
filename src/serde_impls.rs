use std::fmt;

use serde::ser::Serialize;
use serde::ser::SerializeMap as _;
use serde::ser::SerializeSeq as _;
use serde::ser::Serializer;

use crate::NodeOrToken;
use crate::api::Language;
use crate::api::SyntaxNode;
use crate::api::SyntaxToken;

/// Stream formatted kinds directly into the serializer.
struct SerDisplay<T>(T);
impl<T: fmt::Display> Serialize for SerDisplay<T> {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer,
  {
    serializer.collect_str(&self.0)
  }
}

/// Render the language's debug spelling for a kind.
struct DisplayDebug<T>(T);
impl<T: fmt::Debug> fmt::Display for DisplayDebug<T> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(&self.0, f)
  }
}

/// Nodes and tokens share a wire format with one variant-specific field.
macro_rules! serialize_syntax {
  ($element:ident, $name:literal, $payload:path) => {
    impl<L: Language> Serialize for $element<L> {
      fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut state = serializer.serialize_map(Some(3))?;
        state.serialize_entry("kind", &SerDisplay(DisplayDebug(self.kind())))?;
        state.serialize_entry("text_range", &self.text_range())?;
        state.serialize_entry($name, &$payload(self))?;
        state.end()
      }
    }
  };
}

/// Serialize child nodes and tokens in source order.
struct Children<T>(T);

serialize_syntax!(SyntaxNode, "children", Children);
serialize_syntax!(SyntaxToken, "text", SyntaxToken::text);

impl<L: Language> Serialize for Children<&'_ SyntaxNode<L>> {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer,
  {
    let mut state = serializer.serialize_seq(None)?;
    self.0.children_with_tokens().try_for_each(|element| match element {
      NodeOrToken::Node(it) => state.serialize_element(&it),
      NodeOrToken::Token(it) => state.serialize_element(&it),
    })?;
    state.end()
  }
}
