//! Working with abstract syntax trees.
//!
//! In rowan, syntax trees are transient objects. That means that we create
//! trees when we need them, and tear them down to save memory. In this
//! architecture, hanging on to a particular syntax node for a long time is
//! ill-advisable, as that keeps the whole tree resident.
//!
//! Instead, we provide a [`SyntaxNodePtr`] type, which stores information about
//! the _location_ of a particular syntax node in a tree. It's a small type
//! which can be cheaply stored, and which can be resolved to a real
//! [`SyntaxNode`] when necessary.
//!
//! We also provide an [`AstNode`] trait for typed AST wrapper APIs over rowan
//! nodes.

use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::marker::PhantomData;

use crate::CursorError;
use crate::GreenNodeData;
use crate::Language;
use crate::SyntaxKind;
use crate::SyntaxNode;
use crate::SyntaxNodeChildren;
use crate::TextRange;
use crate::cursor;

/// Error cloning a typed AST subtree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AstError {
  /// The root cursor could not be allocated.
  #[error(transparent)]
  Cursor(#[from] CursorError),
  /// The AST implementation rejected its own syntax kind.
  #[error("AST cast rejected cloned syntax kind {kind:?}")]
  CloneCastRejected {
    /// Rejected raw kind.
    kind: SyntaxKind,
  },
}

/// Rejection of a pointer resolution request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ResolveError {
  /// The supplied cursor is inside a tree.
  #[error("pointer resolution requires a root node")]
  RootHasParent,
  /// Following a child slot failed before the location could be resolved.
  #[error(transparent)]
  Cursor(#[from] CursorError),
}

/// Convert an untyped [`SyntaxNode`] to a language-specific AST wrapper.
pub trait AstNode {
  /// Language whose syntax nodes this wrapper accepts.
  type Language: Language;

  /// Whether this wrapper accepts the given kind.
  fn can_cast(kind: <Self::Language as Language>::Kind) -> bool
  where
    Self: Sized;

  /// Wrap a node if its kind is accepted.
  fn cast(node: SyntaxNode<Self::Language>) -> Option<Self>
  where
    Self: Sized;

  /// Borrow the underlying node.
  fn syntax(&self) -> &SyntaxNode<Self::Language>;

  /// Clone the wrapped subtree into an independent root.
  ///
  /// # Panics
  ///
  /// Panics if the wrapper rejects its own node kind.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream promises the same AST wrapper even though an external cast can reject its own cloned node."
  )]
  fn clone_subtree(&self) -> Self
  where
    Self: Sized,
  {
    self.try_clone_subtree().unwrap_or_else(|error| panic!("{error}"))
  }

  /// Clone the subtree and verify that its root retains the AST wrapper's kind.
  ///
  /// # Errors
  ///
  /// Reports an allocation failure or an inconsistent AST cast.
  fn try_clone_subtree(&self) -> Result<Self, AstError>
  where
    Self: Sized,
  {
    let cloned = SyntaxNode::try_new_root(self.syntax().green().to_owned())?;
    let kind = Self::Language::kind_to_raw(cloned.kind());
    Self::cast(cloned).ok_or(AstError::CloneCastRejected {
      kind,
    })
  }
}

/// A "pointer" to a [`SyntaxNode`], via location in the source code.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub struct SyntaxNodePtr<L: Language> {
  /// Expected kind at the saved location.
  kind:  L::Kind,
  /// Absolute range in the original file.
  range: TextRange,
}

impl<L: Language> SyntaxNodePtr<L> {
  /// Returns a [`SyntaxNodePtr`] for the node.
  #[allow(
    clippy::single_call_fn,
    reason = "Syntax consumers also construct untyped pointers directly from their parser nodes."
  )]
  #[must_use]
  pub fn new(node: &SyntaxNode<L>) -> Self {
    Self {
      kind:  node.kind(),
      range: node.text_range(),
    }
  }

  /// Resolve a pointer known to belong to this tree.
  ///
  /// # Panics
  ///
  /// Panics if [`Self::try_to_node`] cannot resolve the location.
  #[allow(
    clippy::wrong_self_convention,
    reason = "Upstream callers can pass this method as a function taking a borrowed location."
  )]
  #[allow(
    clippy::panic,
    reason = "Upstream requires the location to resolve to a node in this root."
  )]
  pub fn to_node(&self, root: &SyntaxNode<L>) -> SyntaxNode<L> {
    self
      .try_to_node(root)
      .unwrap_or_else(|| panic!("can't resolve {self:?} with {root:?}"))
  }

  /// "Dereferences" the pointer to get the [`SyntaxNode`] it points to.
  ///
  /// Lookup compares kind and range. A same-width edit can leave those unchanged.
  /// Use [`Self::resolve_equivalent`] when the subtree contents must also match.
  ///
  /// Also returns `None` if `root` is not actually a root (i.e. it has a
  /// parent).
  ///
  /// The complexity is linear in the depth of the tree and logarithmic in
  /// tree width. As most trees are shallow, thinking about this as
  /// `O(log(N))` in the size of the tree is not too wrong!
  pub fn try_to_node(&self, root: &SyntaxNode<L>) -> Option<SyntaxNode<L>> {
    if root.parent().is_some() {
      return None;
    }
    cursor::direct(self.locate(root, |node, range| Ok(node.child_or_token_at_range(range))))
  }

  /// Resolve a location without retaining the source tree.
  ///
  /// # Errors
  ///
  /// Rejects a non-root cursor and propagates an allocation failure during descent.
  /// A missing location in a valid root produces `Ok(None)`.
  pub fn resolve(self, root: &SyntaxNode<L>) -> Result<Option<SyntaxNode<L>>, ResolveError> {
    if root.parent().is_some() {
      return Err(ResolveError::RootHasParent);
    }
    Ok(self.locate(root, SyntaxNode::try_child_or_token_at_range)?)
  }

  /// Compare the same kind and absolute range under either cursor allocation policy.
  fn locate<E>(
    self,
    root: &SyntaxNode<L>,
    child: impl Fn(&SyntaxNode<L>, TextRange) -> Result<Option<crate::SyntaxElement<L>>, E>,
  ) -> Result<Option<SyntaxNode<L>>, E> {
    let mut current = Some(root.clone());
    while let Some(node) = current {
      if node.text_range() == self.range && node.kind() == self.kind {
        return Ok(Some(node));
      }
      current = child(&node, self.range)?.and_then(crate::NodeOrToken::into_node);
    }
    Ok(None)
  }

  /// Resolve a location only when the subtree matches the supplied original contents.
  ///
  /// Keeping the expected tree at the call site lets the location remain copyable.
  ///
  /// # Errors
  ///
  /// Returns [`ResolveError::RootHasParent`] for a non-root cursor. A missing
  /// location or different contents produce `Ok(None)`.
  pub fn resolve_equivalent(&self, root: &SyntaxNode<L>, expected: &GreenNodeData) -> Result<Option<SyntaxNode<L>>, ResolveError> {
    Ok(self.resolve(root)?.filter(|node| node.green() == expected))
  }

  /// Casts this to an [`AstPtr`] to the given node type if possible.
  pub fn cast<N: AstNode<Language = L>>(self) -> Option<AstPtr<N>> {
    if !N::can_cast(self.kind) {
      return None;
    }
    Some(AstPtr {
      raw: self
    })
  }

  /// Returns the kind of the syntax node this points to.
  pub const fn kind(&self) -> L::Kind {
    self.kind
  }

  /// Returns the range of the syntax node this points to.
  pub const fn text_range(&self) -> TextRange {
    self.range
  }
}

/// Like [`SyntaxNodePtr`], but remembers the type of node.
pub struct AstPtr<N: AstNode> {
  /// Underlying location and expected kind.
  raw: SyntaxNodePtr<N::Language>,
}

impl<N: AstNode> AstPtr<N> {
  /// Returns an [`AstPtr`] for the node.
  pub fn new(node: &N) -> Self {
    Self {
      raw: SyntaxNodePtr::new(node.syntax()),
    }
  }

  /// Resolve a location and cast it to the expected AST wrapper.
  ///
  /// # Panics
  ///
  /// Panics if the location is absent or the cast fails.
  #[allow(
    clippy::panic,
    reason = "Upstream requires this location to resolve and cast to the requested AST type."
  )]
  pub fn to_node(&self, root: &SyntaxNode<N::Language>) -> N {
    self
      .try_to_node(root)
      .unwrap_or_else(|| panic!("can't resolve {self:?} with {root:?}"))
  }

  /// Given the root node containing the node `n` that `self` is a pointer to,
  /// returns `n` if possible. See [`SyntaxNodePtr::try_to_node`].
  pub fn try_to_node(&self, root: &SyntaxNode<N::Language>) -> Option<N> {
    N::cast(self.raw.try_to_node(root)?)
  }

  /// Resolve a typed pointer and retain the reason a root could not be searched.
  ///
  /// # Errors
  ///
  /// Reports a non-root input or a failed cursor allocation.
  pub fn resolve(&self, root: &SyntaxNode<N::Language>) -> Result<Option<N>, ResolveError> {
    Ok(self.raw.resolve(root)?.and_then(N::cast))
  }

  /// Resolve and cast a location whose subtree still has the expected contents.
  ///
  /// # Errors
  ///
  /// Returns [`ResolveError::RootHasParent`] for a non-root cursor.
  pub fn resolve_equivalent(&self, root: &SyntaxNode<N::Language>, expected: &GreenNodeData) -> Result<Option<N>, ResolveError> {
    Ok(self.raw.resolve_equivalent(root, expected)?.and_then(N::cast))
  }

  /// Returns the underlying [`SyntaxNodePtr`].
  pub const fn syntax_node_ptr(&self) -> SyntaxNodePtr<N::Language> {
    self.raw
  }

  /// Casts this to an [`AstPtr`] to the given node type if possible.
  pub fn cast<U: AstNode<Language = N::Language>>(self) -> Option<AstPtr<U>> {
    if !U::can_cast(self.raw.kind) {
      return None;
    }
    Some(AstPtr {
      raw: self.raw
    })
  }
}

impl<N: AstNode> fmt::Debug for AstPtr<N> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.debug_struct("AstPtr").field("raw", &self.raw).finish()
  }
}

impl<N: AstNode> Clone for AstPtr<N> {
  fn clone(&self) -> Self {
    Self {
      raw: self.raw
    }
  }
}

impl<N: AstNode> PartialEq for AstPtr<N> {
  fn eq(&self, other: &Self) -> bool {
    self.raw == other.raw
  }
}

impl<N: AstNode> Eq for AstPtr<N> {}

impl<N: AstNode> Hash for AstPtr<N> {
  fn hash<H: Hasher>(&self, state: &mut H) {
    self.raw.hash(state);
  }
}

impl<N: AstNode> From<AstPtr<N>> for SyntaxNodePtr<N::Language> {
  fn from(ptr: AstPtr<N>) -> Self {
    ptr.raw
  }
}

/// Direct children accepted by a particular AST wrapper.
#[derive(Debug, Clone)]
pub struct AstChildren<N: AstNode> {
  /// Remaining child nodes.
  inner: SyntaxNodeChildren<N::Language>,
  /// Target wrapper of the cast.
  ph:    PhantomData<N>,
}

impl<N: AstNode> Iterator for AstChildren<N> {
  type Item = N;
  fn next(&mut self) -> Option<N> {
    self.inner.find_map(N::cast)
  }
}

/// Common operations for generated AST accessors.
pub mod support {
  use std::marker::PhantomData;

  use super::AstChildren;
  use super::AstNode;
  use crate::Language;
  use crate::NodeOrToken;
  use crate::SyntaxNode;
  use crate::SyntaxToken;

  /// First direct child accepted by the wrapper.
  #[must_use]
  pub fn child<N: AstNode>(parent: &SyntaxNode<N::Language>) -> Option<N> {
    children(parent).next()
  }

  /// Direct child nodes accepted by the wrapper.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Generated AST accessors use this filtered iterator for repeated fields and child takes its first match."
  )]
  pub fn children<N: AstNode>(parent: &SyntaxNode<N::Language>) -> AstChildren<N> {
    AstChildren {
      inner: parent.children(),
      ph:    PhantomData,
    }
  }

  /// First direct token of the given kind.
  pub fn token<L: Language>(parent: &SyntaxNode<L>, kind: L::Kind) -> Option<SyntaxToken<L>> {
    parent
      .children_with_tokens()
      .filter_map(NodeOrToken::into_token)
      .find(|it| it.kind() == kind)
  }
}
