use std::fmt;

use triomphe::AllocError;
use triomphe::UniqueArc;

use crate::GreenError;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::green::GreenNode;
use crate::green::SyntaxKind;
use crate::green::node_cache::Child;
use crate::green::node_cache::NodeCache;
use crate::strict::Identity;

/// A checkpoint for maybe wrapping a node. See `GreenNodeBuilder::checkpoint` for details.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint(usize);

/// Construction or parser protocol error.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BuildError {
  /// The completed tree would exceed the coordinate space.
  #[error(transparent)]
  Green(#[from] GreenError),
  /// Finishing a branch requires an open frame.
  #[error("no syntax node is open")]
  NoOpenNode,
  /// A checkpoint was created by a different builder.
  #[error("checkpoint belongs to another builder")]
  ForeignCheckpoint,
  /// The checkpoint precedes the current branch.
  #[error("checkpoint is outside the current frame")]
  StaleCheckpoint,
  /// The builder no longer has this many elements.
  #[error("checkpoint index {index} is out of bounds for {child_count} children")]
  CheckpointOutOfBounds {
    /// Checkpoint position.
    index:       usize,
    /// Number of completed children.
    child_count: usize,
  },
  /// The caller requested a root before closing all branches.
  #[error("builder has {count} unclosed nodes")]
  UnclosedNodes {
    /// Remaining frames.
    count: usize,
  },
  /// The builder needs one completed root.
  #[error("builder produced {count} root elements instead of one")]
  InvalidRootArity {
    /// Actual number of completed roots.
    count: usize,
  },
  /// A lone token cannot be the root.
  #[error("builder root must be a node")]
  RootMustBeNode,
}

/// Cache ownership for standalone and incremental parses.
enum BuilderCache<'cache> {
  /// Private to a single parse.
  Owned(UniqueArc<NodeCache>),
  /// Reuse the caller's previously interned elements.
  Borrowed(&'cache mut NodeCache),
}

impl fmt::Debug for BuilderCache<'_> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match *self {
      Self::Owned(ref cache) => formatter.debug_tuple("Owned").field(&**cache).finish(),
      Self::Borrowed(ref cache) => formatter.debug_tuple("Borrowed").field(cache).finish(),
    }
  }
}

impl Default for BuilderCache<'_> {
  fn default() -> Self {
    Self::Owned(UniqueArc::new(NodeCache::default()))
  }
}

impl BuilderCache<'_> {
  /// Select the cache used by every token and completed node.
  fn get_mut(&mut self) -> &mut NodeCache {
    match *self {
      Self::Owned(ref mut cache) => cache,
      Self::Borrowed(ref mut cache) => cache,
    }
  }
}

/// Position and optional checkpoint scope of an unfinished branch.
#[derive(Debug)]
struct Frame {
  /// Requested node tag.
  kind:        SyntaxKind,
  /// Slots before this position belong to ancestors.
  first_child: usize,
  /// Strict checkpoints include a unique frame identity even for empty branches.
  scope:       Option<Identity>,
}

/// A builder for a green tree.
#[derive(Default, Debug)]
pub struct GreenNodeBuilder<'cache> {
  /// Interning storage for this parse.
  cache:    BuilderCache<'cache>,
  /// Kind and first child position of each open node.
  parents:  Vec<Frame>,
  /// Completed elements, including those of enclosing nodes.
  children: Vec<Child>,
}

/// Both builders accept the same checked token events. Only the method names
/// and the location of the shared parser state differ.
macro_rules! checked_token_events {
  ($plain:ident, $with_trivia:ident $(, $inner:ident)?) => {
    /// Append a plain token.
    ///
    /// # Errors
    ///
    /// Reports invalid widths and allocation failures before appending the token.
    pub fn $plain(&mut self, kind: SyntaxKind, text: &str) -> Result<(), BuildError> {
      self$(.$inner)?.append_token(|cache| cache.token(kind, text))
    }

    /// Append a leaf and its source-ordered leading and trailing trivia.
    ///
    /// # Errors
    ///
    /// Reports invalid widths and allocation failures without changing the open branch.
    pub fn $with_trivia<'a, 'b>(
      &mut self,
      kind: SyntaxKind,
      text: &str,
      leading: impl IntoIterator<Item = (SyntaxKind, &'a str)>,
      trailing: impl IntoIterator<Item = (SyntaxKind, &'b str)>,
    ) -> Result<(), BuildError> {
      self$(.$inner)?.append_token(|cache| cache.token_with_trivia(kind, text, leading, trailing))
    }
  };
}

pub(crate) use checked_token_events;

impl GreenNodeBuilder<'_> {
  /// Creates new builder.
  #[must_use]
  pub fn new() -> GreenNodeBuilder<'static> {
    GreenNodeBuilder::default()
  }

  /// Allocate the private cache before accepting any parser events.
  ///
  /// # Errors
  ///
  /// Returns an allocation failure if the cache cannot be created.
  #[allow(
    clippy::single_call_fn,
    reason = "The Strict builder must reserve its private cache before it can accept a parser event."
  )]
  pub fn try_new() -> Result<GreenNodeBuilder<'static>, BuildError> {
    let cache = UniqueArc::try_new(NodeCache::default()).map_err(|AllocError| GreenError::AllocationFailed)?;
    Ok(GreenNodeBuilder {
      cache:    BuilderCache::Owned(cache),
      parents:  Vec::new(),
      children: Vec::new(),
    })
  }

  /// Reusing `NodeCache` between different `GreenNodeBuilder`s saves memory.
  /// It allows to structurally share underlying trees.
  #[allow(
    clippy::single_call_fn,
    reason = "Parsers sharing interned nodes across parses need to supply the cache at construction."
  )]
  pub const fn with_cache(cache: &mut NodeCache) -> GreenNodeBuilder<'_> {
    GreenNodeBuilder {
      cache:    BuilderCache::Borrowed(cache),
      parents:  Vec::new(),
      children: Vec::new(),
    }
  }

  /// Adds new token to the current branch.
  ///
  /// # Panics
  ///
  /// Panics on an unrepresentable token length.
  #[inline]
  pub fn token(&mut self, kind: SyntaxKind, text: &str) {
    self.token_with_trivia(kind, text, [], []);
  }

  checked_token_events!(try_token, try_token_with_trivia);

  /// Append a token and its source-ordered leading and trailing trivia.
  ///
  /// # Panics
  ///
  /// Panics if the token and trivia exceed the source coordinate space.
  #[inline]
  #[allow(
    clippy::panic,
    reason = "The upstream parser event returns unit and cannot accept an unrepresentable leaf."
  )]
  pub fn token_with_trivia<'a, 'b>(
    &mut self,
    kind: SyntaxKind,
    text: &str,
    leading: impl IntoIterator<Item = (SyntaxKind, &'a str)>,
    trailing: impl IntoIterator<Item = (SyntaxKind, &'b str)>,
  ) {
    self
      .try_token_with_trivia(kind, text, leading, trailing)
      .unwrap_or_else(|error| panic!("{error}"));
  }

  /// Reserve a child slot before interning the leaf, then commit the complete event.
  pub(crate) fn append_token(
    &mut self,
    intern: impl FnOnce(&mut NodeCache) -> Result<(Option<u64>, GreenToken), GreenError>,
  ) -> Result<(), BuildError> {
    self.children.try_reserve(1).map_err(GreenError::from)?;
    let (hash, token) = intern(self.cache.get_mut())?;
    self.children.push((hash, token.into()));
    Ok(())
  }

  /// Start new node and make it current.
  #[inline]
  pub fn start_node(&mut self, kind: SyntaxKind) {
    self.parents.push(Frame {
      kind,
      first_child: self.children.len(),
      scope: None,
    });
  }

  /// Scope of a checkpoint in the innermost open branch.
  pub(crate) fn frame_scope(&self) -> Option<&Identity> {
    self.parents.last()?.scope.as_ref()
  }

  /// Start a branch with checked storage reservation.
  ///
  /// # Errors
  ///
  /// Reports a reservation failure before opening the branch.
  pub fn try_start_node(&mut self, kind: SyntaxKind) -> Result<(), BuildError> {
    self.try_start_node_at(self.checkpoint(), kind)
  }

  /// Finish the current branch and resume the enclosing node.
  ///
  /// # Panics
  ///
  /// Panics if there is no open branch.
  #[inline]
  #[allow(
    clippy::panic,
    reason = "Upstream requires a matching open branch and returns unit on success."
  )]
  pub fn finish_node(&mut self) {
    self.try_finish_node().unwrap_or_else(|error| panic!("{error}"));
  }

  /// Close a branch only after its contents have been validated.
  ///
  /// # Errors
  ///
  /// Reports a missing branch, a stale frame, or an unrepresentable node width.
  pub fn try_finish_node(&mut self) -> Result<(), BuildError> {
    let (open, enclosing) = self.parents.split_last().ok_or(BuildError::NoOpenNode)?;
    let first_child = open.first_child;
    if first_child == self.children.len() {
      self.children.try_reserve(1).map_err(GreenError::from)?;
    }
    let frame = self.children.get(first_child..).ok_or(BuildError::StaleCheckpoint)?;
    let (hash, node) = self.cache.get_mut().node(open.kind, frame)?;
    self.parents.truncate(enclosing.len());
    self.children.truncate(first_child);
    self.children.push((hash, node.into()));
    Ok(())
  }

  /// Prepare for maybe wrapping the next node.
  /// The way wrapping works is that you first of all get a checkpoint,
  /// then you place all tokens you want to wrap, and then *maybe* call
  /// `start_node_at`.
  /// Example:
  /// ```rust
  /// # use rowan::{GreenNodeBuilder, SyntaxKind};
  /// # const PLUS: SyntaxKind = SyntaxKind(0);
  /// # const OPERATION: SyntaxKind = SyntaxKind(1);
  /// # struct Parser;
  /// # impl Parser {
  /// #     fn peek(&self) -> Option<SyntaxKind> { None }
  /// #     fn parse_expr(&mut self) {}
  /// # }
  /// # let mut builder = GreenNodeBuilder::new();
  /// # let mut parser = Parser;
  /// let checkpoint = builder.checkpoint();
  /// parser.parse_expr();
  /// if parser.peek() == Some(PLUS) {
  ///   // 1 + 2 = Add(1, 2)
  ///   builder.start_node_at(checkpoint, OPERATION);
  ///   parser.parse_expr();
  ///   builder.finish_node();
  /// }
  /// ```
  /// Capture the current child position for a later wrap.
  #[inline]
  #[must_use]
  pub const fn checkpoint(&self) -> Checkpoint {
    Checkpoint(self.children.len())
  }

  /// Wrap the elements since the checkpoint in a new branch.
  ///
  /// # Panics
  ///
  /// Panics if the checkpoint lies outside the currently open branch.
  #[inline]
  #[allow(
    clippy::panic,
    reason = "Upstream rejects an inaccessible checkpoint without returning a parser error."
  )]
  pub fn start_node_at(&mut self, checkpoint: Checkpoint, kind: SyntaxKind) {
    self
      .try_start_node_at(checkpoint, kind)
      .unwrap_or_else(|error| panic!("{error}"));
  }

  /// Open a branch at a position still accessible in the current frame.
  ///
  /// # Errors
  ///
  /// Rejects positions outside the current frame before opening the branch.
  pub fn try_start_node_at(&mut self, checkpoint: Checkpoint, kind: SyntaxKind) -> Result<(), BuildError> {
    self.open_at(checkpoint, kind, None)
  }

  /// Validate the slot and reserve the frame before committing either kind of checkpoint.
  pub(crate) fn open_at(&mut self, checkpoint: Checkpoint, kind: SyntaxKind, scope: Option<Identity>) -> Result<(), BuildError> {
    let Checkpoint(position) = checkpoint;
    if position > self.children.len() {
      return Err(BuildError::CheckpointOutOfBounds {
        index:       position,
        child_count: self.children.len(),
      });
    }
    if self.parents.last().is_some_and(|frame| position < frame.first_child) {
      return Err(BuildError::StaleCheckpoint);
    }

    self.parents.try_reserve(1).map_err(GreenError::from)?;
    self.parents.push(Frame {
      kind,
      first_child: position,
      scope,
    });
    Ok(())
  }

  /// Return the completed root of the tree.
  ///
  /// # Panics
  ///
  /// Panics unless the completed elements consist of one node.
  #[inline]
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream requires a single completed node and provides no return value for an invalid root."
  )]
  pub fn finish(self) -> GreenNode {
    self.completed_root().unwrap_or_else(|error| panic!("{error}"))
  }

  /// Require all branches to be closed before returning a single root.
  ///
  /// # Errors
  ///
  /// Reports unfinished frames, missing or multiple roots, or a token root.
  pub fn try_finish(self) -> Result<GreenNode, BuildError> {
    if !self.parents.is_empty() {
      return Err(BuildError::UnclosedNodes {
        count: self.parents.len()
      });
    }
    self.completed_root()
  }

  /// The upstream finish operation inspects only the completed elements.
  fn completed_root(mut self) -> Result<GreenNode, BuildError> {
    let count = self.children.len();
    match (self.children.pop(), count) {
      (Some((_, NodeOrToken::Node(node))), 1) => Ok(node),
      (Some((_, NodeOrToken::Token(_))), 1) => Err(BuildError::RootMustBeNode),
      _ => Err(BuildError::InvalidRootArity {
        count,
      }),
    }
  }
}
