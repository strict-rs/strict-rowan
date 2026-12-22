//! Checked construction and traversal over the same trees as the upstream API.
//!
//! Use [`GreenNodeBuilder`] for a parser that must reject checkpoints from an
//! unrelated builder or a closed branch. Its result is an ordinary [`crate::GreenNode`].
//! For navigation, the `try_*` methods on [`crate::SyntaxNode`] and
//! [`crate::SyntaxToken`] retain the language and report failed cursor allocation.
//!
//! ```rust
//! use rowan::BuildError;
//! use rowan::SyntaxKind;
//! use rowan::strict::GreenNodeBuilder;
//!
//! fn build() -> Result<rowan::GreenNode, BuildError> {
//!   let mut builder = GreenNodeBuilder::new()?;
//!   builder.start_node(SyntaxKind(0))?;
//!   let start = builder.checkpoint();
//!   builder.token(SyntaxKind(1), "name")?;
//!   builder.start_node_at(&start, SyntaxKind(2))?;
//!   builder.finish_node()?;
//!   builder.finish_node()?;
//!   builder.finish()
//! }
//!
//! # fn main() -> Result<(), BuildError> {
//! build().map(drop)
//! # }
//! ```

use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::ptr;

use triomphe::AllocError;
use triomphe::Arc;

mod builder;
mod traversal;

pub use self::builder::Checkpoint;
pub use self::builder::GreenNodeBuilder;
pub use self::traversal::Children;
pub use self::traversal::Preorder;
pub use self::traversal::TraversalError;
use crate::GreenElementRef;
use crate::GreenError;
use crate::NodeOrToken;
use crate::SyntaxKind;

/// A live editor, builder, or open builder frame owns one distinct allocation.
#[derive(Clone)]
pub(crate) struct Identity(Arc<()>);

impl Identity {
  /// Allocate a token distinct from every other live token, or report the failed allocation.
  pub(crate) fn try_new() -> Result<Self, GreenError> {
    Arc::try_new(()).map(Self).map_err(|AllocError| GreenError::AllocationFailed)
  }
}

impl PartialEq for Identity {
  fn eq(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.0, &other.0)
  }
}

impl Eq for Identity {}

impl Hash for Identity {
  fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
    ptr::hash(Arc::as_ptr(&self.0), state);
  }
}

impl fmt::Debug for Identity {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_tuple("Identity").finish()
  }
}

/// Read the tag from a copyable green element view passed by value.
#[must_use]
#[allow(
  clippy::single_call_fn,
  reason = "The by-value operation also serves consumers mapping over borrowed green children."
)]
pub fn kind(element: GreenElementRef<'_>) -> SyntaxKind {
  match element {
    NodeOrToken::Node(node) => node.kind(),
    NodeOrToken::Token(token) => token.kind(),
  }
}
