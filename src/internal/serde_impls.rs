//! Serialization of typed syntax trees as nested node and token maps.

use std::fmt;

use serde::ser::Error as _;
use serde::ser::Serialize;
use serde::ser::SerializeMap as _;
use serde::ser::SerializeSeq as _;
use serde::ser::Serializer;

use crate::NodeOrToken;
use crate::api::Language;
use crate::api::SyntaxNode;
use crate::api::SyntaxToken;

/// Serialize a value through its display text.
struct SerDisplay<T>(T);
impl<T: fmt::Display> Serialize for SerDisplay<T> {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer,
  {
    serializer.collect_str(&self.0)
  }
}

/// Display a value through its debug representation.
struct DisplayDebug<T>(T);
impl<T: fmt::Debug> fmt::Display for DisplayDebug<T> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(&self.0, f)
  }
}

/// Serialize the common syntax-element envelope and one variant-specific payload.
fn serialize_element<SerializerType, Kind, Payload>(
  serializer: SerializerType,
  kind: Kind,
  text_range: crate::TextRange,
  payload_name: &'static str,
  payload: &Payload,
) -> Result<SerializerType::Ok, SerializerType::Error>
where
  SerializerType: Serializer,
  Kind: fmt::Debug,
  Payload: Serialize,
{
  let mut state = serializer.serialize_map(Some(3))?;
  state.serialize_entry("kind", &SerDisplay(DisplayDebug(kind)))?;
  state.serialize_entry("text_range", &text_range)?;
  state.serialize_entry(payload_name, payload)?;
  state.end()
}

/// Serialize a node's direct children as a sequence.
struct Children<T>(T);

/// Implement the common nested node/token wire envelope.
macro_rules! implement_syntax_serialize {
  ($type:ident, $payload_name:literal, $payload:path) => {
    impl<L: Language> Serialize for $type<L> {
      fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
      where
        S: Serializer,
      {
        let payload = $payload(self);
        serialize_element(serializer, self.kind(), self.text_range(), $payload_name, &payload)
      }
    }
  };
}

implement_syntax_serialize!(SyntaxNode, "children", Children);
implement_syntax_serialize!(SyntaxToken, "text", SyntaxToken::text);

impl<L: Language> Serialize for Children<&'_ SyntaxNode<L>> {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer,
  {
    let mut state = serializer.serialize_seq(None)?;
    for step in self.0.children_with_tokens() {
      match step.map_err(S::Error::custom)? {
        NodeOrToken::Node(node) => state.serialize_element(&node),
        NodeOrToken::Token(token) => state.serialize_element(&token),
      }?;
    }
    state.end()
  }
}
