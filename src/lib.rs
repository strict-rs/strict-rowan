//! A generic library for lossless syntax trees.
//! See `examples/s_expressions.rs` for a tutorial.
#![forbid(unsafe_code)]

pub mod cursor;
/// Immutable storage, construction, and interning.
mod green;
pub mod strict;

/// Language-specific syntax nodes, tokens, and traversal.
pub mod api;
/// Views over the text of an immutable subtree.
mod syntax_text;
#[cfg(test)]
mod tests;
/// Shared element, traversal, and offset types.
mod utility_types;

pub mod ast;
/// Serialize typed syntax trees when requested.
#[cfg(feature = "serde")]
mod serde_impls;

pub use syntax_text::SyntaxTextRange;
pub use text_size::TextLen;
pub use text_size::TextRange;
pub use text_size::TextSize;

pub use crate::api::Language;
pub use crate::api::Preorder;
pub use crate::api::PreorderWithTokens;
pub use crate::api::SyntaxEditor;
pub use crate::api::SyntaxElement;
pub use crate::api::SyntaxElementChildren;
pub use crate::api::SyntaxNode;
pub use crate::api::SyntaxNodeChildren;
pub use crate::api::SyntaxToken;
pub use crate::ast::AstError;
pub use crate::ast::ResolveError;
pub use crate::cursor::CursorError;
pub use crate::cursor::EditError;
pub use crate::cursor::EditorElementId;
pub use crate::cursor::EditorNodeId;
pub use crate::cursor::EditorTokenId;
pub use crate::cursor::RangeError;
pub use crate::cursor::SpliceOutcome;
pub use crate::green::BuildError;
pub use crate::green::Checkpoint;
pub use crate::green::Children;
pub use crate::green::GreenElement;
pub use crate::green::GreenElementRef;
pub use crate::green::GreenError;
pub use crate::green::GreenNode;
pub use crate::green::GreenNodeBuilder;
pub use crate::green::GreenNodeData;
pub use crate::green::GreenToken;
pub use crate::green::GreenTokenData;
pub use crate::green::NodeCache;
pub use crate::green::SyntaxKind;
pub use crate::syntax_text::SyntaxText;
pub use crate::utility_types::Direction;
pub use crate::utility_types::NodeOrToken;
pub use crate::utility_types::TokenAtOffset;
pub use crate::utility_types::WalkEvent;

/// Green construction and transactional edits share one source coordinate space.
fn checked_text_add(accumulated: TextSize, next: TextSize) -> Result<TextSize, GreenError> {
  accumulated.checked_add(next).ok_or(GreenError::TextLengthOverflow {
    accumulated,
    next,
  })
}

/// Convert a byte length into the source coordinate space.
#[allow(
  clippy::single_call_fn,
  reason = "The token boundary reports the original byte count when it cannot fit source coordinates."
)]
fn text_size_from_usize(byte_len: usize) -> Result<TextSize, GreenError> {
  let Ok(length) = TextSize::try_from(byte_len) else {
    return Err(GreenError::TokenTextTooLong {
      byte_len,
    });
  };
  Ok(length)
}
