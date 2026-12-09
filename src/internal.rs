//! Implementation modules behind the crate's public façade.
//!
//! Items shared between these modules are visible only inside this boundary.

pub mod api;
pub mod ast;
pub mod cursor;
mod cursor_data;
mod cursor_editor;
mod cursor_traversal;
mod debug;
mod green;
mod identity;
#[cfg(feature = "serde")]
mod serde_impls;
mod storage;
mod syntax_text;
#[cfg(test)]
mod test_support;
mod utility_types;

pub use self::cursor_editor::EditError;
pub use self::cursor_editor::EditorElementId;
pub use self::cursor_editor::EditorNodeId;
pub use self::cursor_editor::EditorTokenId;
pub use self::cursor_editor::SpliceOutcome;
pub use self::green::BuildError;
pub use self::green::Checkpoint;
pub use self::green::Children;
pub use self::green::GreenElement;
pub use self::green::GreenElementRef;
pub use self::green::GreenError;
pub use self::green::GreenNode;
pub use self::green::GreenNodeBuilder;
pub use self::green::GreenToken;
pub use self::green::NodeCache;
pub use self::green::SyntaxKind;
pub use self::syntax_text::ChunkError;
pub use self::syntax_text::SyntaxText;
pub use self::syntax_text::SyntaxTextRange;
pub use self::utility_types::Direction;
pub use self::utility_types::NodeOrToken;
pub use self::utility_types::TokenAtOffset;
pub use self::utility_types::WalkEvent;
