//! Generic, immutable, lossless syntax trees.
//!
//! Rowan separates compact structurally shared green trees from transient immutable red cursors,
//! and provides an exclusively borrowed [`SyntaxEditor`] for transactional mutation.
//!
//! See the [0.17 migration guide](../docs/migration-0.17.md) for the breaking safe-ownership and
//! fallible-API changes.
#![forbid(unsafe_code)]

mod internal;

pub use text_size::TextLen;
pub use text_size::TextRange;
pub use text_size::TextSize;

pub use crate::internal::BuildError;
pub use crate::internal::Checkpoint;
pub use crate::internal::Children;
pub use crate::internal::ChunkError;
pub use crate::internal::Direction;
pub use crate::internal::EditError;
pub use crate::internal::EditorElementId;
pub use crate::internal::EditorNodeId;
pub use crate::internal::EditorTokenId;
pub use crate::internal::GreenElement;
pub use crate::internal::GreenElementRef;
pub use crate::internal::GreenError;
pub use crate::internal::GreenNode;
pub use crate::internal::GreenNodeBuilder;
pub use crate::internal::GreenToken;
pub use crate::internal::NodeCache;
pub use crate::internal::NodeOrToken;
pub use crate::internal::SpliceOutcome;
pub use crate::internal::SyntaxKind;
pub use crate::internal::SyntaxText;
pub use crate::internal::SyntaxTextRange;
pub use crate::internal::TokenAtOffset;
pub use crate::internal::WalkEvent;
pub use crate::internal::api;
pub use crate::internal::api::Language;
pub use crate::internal::api::Preorder;
pub use crate::internal::api::PreorderWithTokens;
pub use crate::internal::api::SyntaxEditor;
pub use crate::internal::api::SyntaxElement;
pub use crate::internal::api::SyntaxElementChildren;
pub use crate::internal::api::SyntaxNode;
pub use crate::internal::api::SyntaxNodeChildren;
pub use crate::internal::api::SyntaxToken;
pub use crate::internal::ast;
pub use crate::internal::ast::AstError;
pub use crate::internal::ast::ResolveError;
pub use crate::internal::cursor;
pub use crate::internal::cursor::CursorError;
pub use crate::internal::cursor::RangeError;
pub use crate::internal::cursor::TraversalError;
