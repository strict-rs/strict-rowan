//! Transactional edits on language-specific syntax trees.

use std::fmt;
use std::marker::PhantomData;
use std::ops::Range;

use super::Language;
use super::SyntaxElement;
use super::SyntaxNode;
use super::SyntaxToken;
use crate::EditError;
use crate::EditorElementId;
use crate::EditorNodeId;
use crate::EditorTokenId;
use crate::GreenElement;
use crate::SpliceOutcome;
use crate::TextRange;
use crate::TextSize;
use crate::cursor;

/// Typed, exclusively borrowed transactional syntax editor.
pub struct SyntaxEditor<L: Language> {
  /// Raw editor containing all transactional state.
  raw:      cursor::SyntaxEditor,
  /// Compile-time language marker.
  language: PhantomData<L>,
}

impl<L: Language> fmt::Debug for SyntaxEditor<L> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_tuple("SyntaxEditor").field(&self.raw).finish()
  }
}

impl<L: Language> SyntaxEditor<L> {
  /// Materialize a typed immutable source subtree into a transactional editor.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::Green`] when a child offset is not representable or an allocation fails.
  #[allow(
    clippy::single_call_fn,
    reason = "The typed editor constructor is also used by the Rust syntax integration tests to edit parser output."
  )]
  pub fn new(root: &SyntaxNode<L>) -> Result<Self, EditError> {
    cursor::SyntaxEditor::new(&root.raw).map(|raw| Self {
      raw,
      language: PhantomData,
    })
  }

  /// Return the original source subtree root ID.
  #[must_use]
  pub fn root_id(&self) -> EditorNodeId {
    self.raw.root_id()
  }

  /// Resolve an original source node.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::UnknownSourceElement`] outside the original source subtree.
  pub fn node_id(&self, source: &SyntaxNode<L>) -> Result<EditorNodeId, EditError> {
    self.raw.node_id(&source.raw)
  }

  /// Resolve an original source token.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::UnknownSourceElement`] outside the original source subtree.
  pub fn token_id(&self, source: &SyntaxToken<L>) -> Result<EditorTokenId, EditError> {
    self.raw.token_id(&source.raw)
  }

  /// Import an immutable cursor subtree as a detached component.
  ///
  /// # Errors
  ///
  /// Returns an [`EditError`] if materialization fails.
  pub fn import(&mut self, element: SyntaxElement<L>) -> Result<EditorElementId, EditError> {
    self.raw.import(cursor::SyntaxElement::from(element))
  }

  /// Import an immutable green subtree as a detached component.
  ///
  /// # Errors
  ///
  /// Returns an [`EditError`] if materialization fails.
  pub fn import_green(&mut self, element: GreenElement) -> Result<EditorElementId, EditError> {
    self.raw.import_green(element)
  }

  /// Return an element's typed syntax kind.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn kind(&self, element: &EditorElementId) -> Result<L::Kind, EditError> {
    self.raw.kind(element).map(L::kind_from_raw)
  }

  /// Return an element's current parent.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn parent(&self, element: &EditorElementId) -> Result<Option<EditorNodeId>, EditError> {
    self.raw.parent(element)
  }

  /// Return an element's current index, or `None` for a component root.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn index(&self, element: &EditorElementId) -> Result<Option<usize>, EditError> {
    self.raw.index(element)
  }

  /// Clone a node's current child IDs.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn children(&self, node: &EditorNodeId) -> Result<Vec<EditorElementId>, EditError> {
    self.raw.children(node)
  }

  /// Return an element's current UTF-8 byte length.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn text_len(&self, element: &EditorElementId) -> Result<TextSize, EditError> {
    self.raw.text_len(element)
  }

  /// Return an element's component-relative text range.
  ///
  /// # Errors
  ///
  /// Returns a typed ownership or checked-range error.
  pub fn text_range(&self, element: &EditorElementId) -> Result<TextRange, EditError> {
    self.raw.text_range(element)
  }

  /// Borrow an editor token's exact text.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID from another editor.
  pub fn token_text(&self, token: &EditorTokenId) -> Result<&str, EditError> {
    self.raw.token_text(token)
  }

  /// Detach an attached element.
  ///
  /// # Errors
  ///
  /// Returns a typed ownership or transactional validation error without partial mutation.
  pub fn detach(&mut self, element: &EditorElementId) -> Result<bool, EditError> {
    self.raw.detach(element)
  }

  /// Transactionally splice a node's original child sequence.
  ///
  /// # Errors
  ///
  /// Returns a typed ownership, range, duplicate, cycle, or checked-length error without partial
  /// mutation.
  pub fn splice_children(
    &mut self,
    target: &EditorNodeId,
    range: Range<usize>,
    insertions: impl IntoIterator<Item = EditorElementId>,
  ) -> Result<SpliceOutcome, EditError> {
    self.raw.splice_children(target, range, insertions)
  }

  /// Consume the editor and materialize one detached node component.
  ///
  /// # Errors
  ///
  /// Returns a typed ownership, attachment, or green reconstruction error.
  pub fn into_syntax(self, root: &EditorNodeId) -> Result<SyntaxNode<L>, EditError> {
    self.raw.into_syntax(root).map(SyntaxNode::from)
  }
}
