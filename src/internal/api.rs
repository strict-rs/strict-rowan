//! Strongly typed language wrappers over Rowan's raw cursor API.

use std::fmt;
use std::hash::Hash;
use std::marker::PhantomData;
use std::ops::Range;

use crate::CursorError;
use crate::Direction;
use crate::EditError;
use crate::EditorElementId;
use crate::EditorNodeId;
use crate::EditorTokenId;
use crate::GreenElement;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::RangeError;
use crate::SpliceOutcome;
use crate::SyntaxKind;
use crate::SyntaxText;
use crate::TextRange;
use crate::TextSize;
use crate::TokenAtOffset;
use crate::TraversalError;
use crate::WalkEvent;
use crate::cursor;
use crate::internal::green::Walk;

/// Write one indentation level without nested formatting control flow.
#[allow(
  clippy::single_call_fn,
  reason = "A separate function keeps the indentation loop out of the nested match in the debug output."
)]
fn write_indentation(formatter: &mut fmt::Formatter<'_>, level: usize) -> fmt::Result {
  for _ in 0..level {
    formatter.write_str("  ")?;
  }
  Ok(())
}

/// Convert the cursor found by a raw step into its typed form.
fn typed<Raw, Typed: From<Raw>>(step: Result<Option<Raw>, CursorError>) -> Result<Option<Typed>, CursorError> {
  step.map(|found| found.map(Typed::from))
}

/// Language-specific conversion between raw and typed syntax kinds.
pub trait Language: Sized + Copy + fmt::Debug + Eq + Ord + Hash {
  /// Language-specific syntax kind.
  type Kind: Sized + Copy + fmt::Debug + Eq + Ord + Hash;

  /// Convert a raw Rowan kind into the language's kind.
  fn kind_from_raw(raw: SyntaxKind) -> Self::Kind;

  /// Convert the language's kind into a raw Rowan kind.
  fn kind_to_raw(kind: Self::Kind) -> SyntaxKind;
}

/// Define one typed one-word cursor over its raw storage variant.
macro_rules! define_typed_cursor {
  ($(#[$metadata:meta])* $name:ident => $raw:path) => {
    $(#[$metadata])*
    #[derive(Clone, PartialEq, Eq, Hash)]
    #[repr(transparent)]
    pub struct $name<L: Language> {
      /// Raw cursor carrying the storage and location identity.
      raw: $raw,
      /// Compile-time language marker.
      language: PhantomData<L>,
    }
  };
}

define_typed_cursor!(/// Typed immutable syntax-node cursor.
SyntaxNode => cursor::SyntaxNode);
define_typed_cursor!(/// Typed immutable syntax-token cursor.
SyntaxToken => cursor::SyntaxToken);

/// Typed syntax node or token.
pub type SyntaxElement<L> = NodeOrToken<SyntaxNode<L>, SyntaxToken<L>>;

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

/// Kind, range and a short preview of the text of one token, as its debug output shows them.
struct TokenSummary<'text, Kind> {
  /// Typed token kind.
  kind:  Kind,
  /// Absolute source range.
  range: TextRange,
  /// Complete token text.
  text:  &'text str,
}

impl<Kind: fmt::Debug> fmt::Debug for TokenSummary<'_, Kind> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(formatter, "{:?}@{:?}", self.kind, self.range)?;
    if self.text.len() < 25 {
      return write!(formatter, " {:?}", self.text);
    }
    let boundary = self
      .text
      .char_indices()
      .map(|(byte_index, _)| byte_index)
      .take_while(|byte_index| *byte_index <= 21)
      .last()
      .unwrap_or(0);
    let prefix = self.text.get(..boundary).ok_or(fmt::Error)?;
    write!(formatter, " {prefix:?} ...")
  }
}

impl<L: Language> fmt::Debug for SyntaxNode<L> {
  /// The alternate form prints one line for each element below this node. It reads the green tree
  /// directly, so it creates no cursors.
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    if !formatter.alternate() {
      return write!(formatter, "{:?}@{:?}", self.kind(), self.text_range());
    }
    let mut position = self.text_range().start();
    for visit in Walk::new(self.green()) {
      write_indentation(formatter, visit.depth)?;
      let end = position.checked_add(visit.element.text_len()).ok_or(fmt::Error)?;
      let range = TextRange::new(position, end);
      let kind = L::kind_from_raw(visit.element.kind());
      match visit.element {
        NodeOrToken::Node(_) => writeln!(formatter, "{kind:?}@{range:?}")?,
        NodeOrToken::Token(token) => {
          let summary = TokenSummary {
            kind,
            range,
            text: token.text(),
          };
          writeln!(formatter, "{summary:?}")?;
          position = end;
        }
      }
    }
    Ok(())
  }
}

impl<L: Language> fmt::Display for SyntaxNode<L> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.raw, formatter)
  }
}

impl<L: Language> fmt::Debug for SyntaxToken<L> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    let summary = TokenSummary {
      kind:  self.kind(),
      range: self.text_range(),
      text:  self.text(),
    };
    fmt::Debug::fmt(&summary, formatter)
  }
}

impl<L: Language> fmt::Display for SyntaxToken<L> {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.raw, formatter)
  }
}

impl<L: Language> SyntaxNode<L> {
  /// Create a typed root cursor at absolute offset zero.
  ///
  /// # Errors
  ///
  /// Returns [`CursorError::AllocationFailed`] when the cursor cannot be allocated.
  pub fn new_root(green: GreenNode) -> Result<Self, CursorError> {
    cursor::SyntaxNode::new_root(green).map(Self::from)
  }

  /// Functionally replace this node and rebuild its ancestor spine.
  ///
  /// # Errors
  ///
  /// Returns a [`GreenError`] for a kind mismatch, checked length overflow, or allocation failure.
  pub fn replace_with(&self, replacement: GreenNode) -> Result<GreenNode, GreenError> {
    self.raw.replace_with(replacement)
  }

  /// Return this node's typed syntax kind.
  #[must_use]
  pub fn kind(&self) -> L::Kind {
    L::kind_from_raw(self.raw.kind())
  }

  /// Return this node's absolute source range.
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    self.raw.text_range()
  }

  /// Return this node's index in its parent, or zero for a root.
  #[must_use]
  pub fn index(&self) -> usize {
    self.raw.index()
  }

  /// Return a chunked text view over this subtree.
  #[must_use]
  pub fn text(&self) -> SyntaxText {
    self.raw.text()
  }

  /// Borrow this cursor's immutable green node handle.
  #[must_use]
  pub fn green(&self) -> &GreenNode {
    self.raw.green()
  }

  /// Return this node's parent.
  pub fn parent(&self) -> Option<Self> {
    self.raw.parent().map(Self::from)
  }

  /// Iterate over this node and all ancestors.
  pub fn ancestors(&self) -> impl Iterator<Item = Self> + use<L> {
    self.raw.ancestors().map(Self::from)
  }

  /// Iterate over direct child nodes.
  #[must_use]
  pub fn children(&self) -> SyntaxNodeChildren<L> {
    SyntaxNodeChildren {
      raw:      self.raw.children(),
      language: PhantomData,
    }
  }

  /// Iterate over direct child nodes and tokens.
  #[must_use]
  pub fn children_with_tokens(&self) -> SyntaxElementChildren<L> {
    SyntaxElementChildren {
      raw:      self.raw.children_with_tokens(),
      language: PhantomData,
    }
  }

  /// Return the first direct child node.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.first_child())
  }

  /// Return the first direct child node whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child_by_kind(&self, matcher: &impl Fn(L::Kind) -> bool) -> Result<Option<Self>, CursorError> {
    typed(self.raw.first_child_by_kind(&|kind| matcher(L::kind_from_raw(kind))))
  }

  /// Return the last direct child node.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn last_child(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.last_child())
  }

  /// Return the first direct child element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.first_child_or_token())
  }

  /// Return the first direct child element whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn first_child_or_token_by_kind(&self, matcher: &impl Fn(L::Kind) -> bool) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.first_child_or_token_by_kind(&|kind| matcher(L::kind_from_raw(kind))))
  }

  /// Return the last direct child element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the child's cursor cannot be created.
  pub fn last_child_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.last_child_or_token())
  }

  /// Return the next sibling node, skipping tokens.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.next_sibling())
  }

  /// Return the next sibling node whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_by_kind(&self, matcher: &impl Fn(L::Kind) -> bool) -> Result<Option<Self>, CursorError> {
    typed(self.raw.next_sibling_by_kind(&|kind| matcher(L::kind_from_raw(kind))))
  }

  /// Return the previous sibling node, skipping tokens.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn prev_sibling(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.prev_sibling())
  }

  /// Return the next direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.next_sibling_or_token())
  }

  /// Return the next sibling element whose kind satisfies `matcher`.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token_by_kind(&self, matcher: &impl Fn(L::Kind) -> bool) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.next_sibling_or_token_by_kind(&|kind| matcher(L::kind_from_raw(kind))))
  }

  /// Return the previous direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn prev_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.prev_sibling_or_token())
  }

  /// Return the leftmost token in this subtree.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn first_token(&self) -> Result<Option<SyntaxToken<L>>, CursorError> {
    typed(self.raw.first_token())
  }

  /// Return the rightmost token in this subtree.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn last_token(&self) -> Result<Option<SyntaxToken<L>>, CursorError> {
    typed(self.raw.last_token())
  }

  /// Iterate over this node and its sibling nodes in `direction`.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn siblings(&self, direction: Direction) -> impl Iterator<Item = Result<Self, CursorError>> + use<L> {
    self.raw.siblings(direction).map(|step| step.map(Self::from))
  }

  /// Iterate over this element and its sibling elements in `direction`.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> + use<L> {
    self
      .raw
      .siblings_with_tokens(direction)
      .map(|step| step.map(SyntaxElement::from))
  }

  /// Iterate over this node and every descendant node in preorder.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn descendants(&self) -> impl Iterator<Item = Result<Self, CursorError>> + use<L> {
    self.raw.descendants().map(|step| step.map(Self::from))
  }

  /// Iterate over this node and every descendant element in preorder.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn descendants_with_tokens(&self) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> + use<L> {
    self.raw.descendants_with_tokens().map(|step| step.map(SyntaxElement::from))
  }

  /// Traverse this subtree in node-only preorder.
  #[must_use]
  pub fn preorder(&self) -> Preorder<L> {
    Preorder {
      raw:      self.raw.preorder(),
      language: PhantomData,
    }
  }

  /// Traverse this subtree in preorder including tokens.
  #[must_use]
  pub fn preorder_with_tokens(&self) -> PreorderWithTokens<L> {
    PreorderWithTokens {
      raw:      self.raw.preorder_with_tokens(),
      language: PhantomData,
    }
  }

  /// Find the token or adjacent token pair touching an absolute offset.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::OffsetOutOfBounds`] when `offset` is outside this node's closed range,
  /// or [`RangeError::Cursor`] when a step through the tree fails.
  pub fn token_at_offset(&self, offset: TextSize) -> Result<TokenAtOffset<SyntaxToken<L>>, RangeError> {
    self
      .raw
      .token_at_offset(offset)
      .map(|tokens| tokens.map_tokens(SyntaxToken::from))
  }

  /// Return the deepest descendant fully containing an absolute range.
  ///
  /// # Errors
  ///
  /// Returns a [`RangeError`] when `range` is invalid for this subtree or a step through the tree
  /// fails.
  pub fn covering_element(&self, range: TextRange) -> Result<SyntaxElement<L>, RangeError> {
    self.raw.covering_element(range).map(SyntaxElement::from)
  }

  /// Return the direct child fully containing an absolute range.
  ///
  /// # Errors
  ///
  /// Returns a [`RangeError`] when `range` is invalid for this subtree or the child's cursor cannot
  /// be created.
  pub fn child_or_token_at_range(&self, range: TextRange) -> Result<Option<SyntaxElement<L>>, RangeError> {
    self
      .raw
      .child_or_token_at_range(range)
      .map(|element| element.map(SyntaxElement::from))
  }

  /// Return an independent root cursor sharing this subtree's green allocation.
  ///
  /// # Errors
  ///
  /// Returns [`CursorError::AllocationFailed`] when the cursor cannot be allocated.
  pub fn clone_subtree(&self) -> Result<Self, CursorError> {
    self.raw.clone_subtree().map(Self::from)
  }
}

impl<L: Language> SyntaxToken<L> {
  /// Functionally replace this token and rebuild its ancestor spine.
  ///
  /// # Errors
  ///
  /// Returns a [`GreenError`] for a kind mismatch, checked length overflow, or allocation failure.
  pub fn replace_with(&self, replacement: GreenToken) -> Result<GreenNode, GreenError> {
    self.raw.replace_with(replacement)
  }

  /// Return this token's typed syntax kind.
  #[must_use]
  pub fn kind(&self) -> L::Kind {
    L::kind_from_raw(self.raw.kind())
  }

  /// Return this token's absolute source range.
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    self.raw.text_range()
  }

  /// Return this token's index in its parent.
  #[must_use]
  pub fn index(&self) -> usize {
    self.raw.index()
  }

  /// Borrow this token's exact UTF-8 text.
  #[allow(
    clippy::single_call_fn,
    reason = "The serde implementation calls this public method to serialize a token's text."
  )]
  #[must_use]
  pub fn text(&self) -> &str {
    self.raw.text()
  }

  /// Borrow this cursor's immutable green token handle.
  #[must_use]
  pub fn green(&self) -> &GreenToken {
    self.raw.green()
  }

  /// Return this token's parent node.
  pub fn parent(&self) -> Option<SyntaxNode<L>> {
    self.raw.parent().map(SyntaxNode::from)
  }

  /// Iterate over this token's parent and all higher ancestors.
  pub fn parent_ancestors(&self) -> impl Iterator<Item = SyntaxNode<L>> + use<L> {
    self.raw.ancestors().map(SyntaxNode::from)
  }

  /// Return the next direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.next_sibling_or_token())
  }

  /// Return the previous direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn prev_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    typed(self.raw.prev_sibling_or_token())
  }

  /// Iterate over this token and its sibling elements in `direction`.
  ///
  /// A failed step is yielded once and ends the iteration.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> + use<L> {
    self
      .raw
      .siblings_with_tokens(direction)
      .map(|step| step.map(SyntaxElement::from))
  }

  /// Return the next token in source order.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn next_token(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.next_token())
  }

  /// Return the previous token in source order.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn prev_token(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw.prev_token())
  }
}

impl<L: Language> SyntaxElement<L> {
  /// Clone the one-word raw handle behind either typed element variant.
  fn raw_clone(&self) -> cursor::SyntaxElement {
    match *self {
      Self::Node(ref node) => cursor::SyntaxElement::Node(node.raw.clone()),
      Self::Token(ref token) => cursor::SyntaxElement::Token(token.raw.clone()),
    }
  }

  /// Return this element's absolute source range.
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    self.raw_clone().text_range()
  }

  /// Return this element's index in its parent, or zero for a root node.
  #[must_use]
  pub fn index(&self) -> usize {
    self.raw_clone().index()
  }

  /// Return this element's typed syntax kind.
  #[must_use]
  pub fn kind(&self) -> L::Kind {
    L::kind_from_raw(self.raw_clone().kind())
  }

  /// Return this element's parent node.
  pub fn parent(&self) -> Option<SyntaxNode<L>> {
    self.raw_clone().parent().map(SyntaxNode::from)
  }

  /// Iterate over this node and ancestors, or a token's parent ancestors.
  pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode<L>> + use<L> {
    self.raw_clone().ancestors().map(SyntaxNode::from)
  }

  /// Return this element's leftmost token.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn first_token(&self) -> Result<Option<SyntaxToken<L>>, CursorError> {
    typed(self.raw_clone().first_token())
  }

  /// Return this element's rightmost token.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when a cursor on the way to the token cannot be created.
  pub fn last_token(&self) -> Result<Option<SyntaxToken<L>>, CursorError> {
    typed(self.raw_clone().last_token())
  }

  /// Return the next direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn next_sibling_or_token(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw_clone().next_sibling_or_token())
  }

  /// Return the previous direct sibling element.
  ///
  /// # Errors
  ///
  /// Returns a [`CursorError`] when the sibling's cursor cannot be created.
  pub fn prev_sibling_or_token(&self) -> Result<Option<Self>, CursorError> {
    typed(self.raw_clone().prev_sibling_or_token())
  }
}

/// Typed direct child-node iterator. A failed step is yielded once and ends the iteration.
#[derive(Debug, Clone)]
pub struct SyntaxNodeChildren<L: Language> {
  /// Raw child iterator.
  raw:      cursor::SyntaxNodeChildren,
  /// Compile-time language marker.
  language: PhantomData<L>,
}

impl<L: Language> Iterator for SyntaxNodeChildren<L> {
  type Item = Result<SyntaxNode<L>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|step| step.map(SyntaxNode::from))
  }
}

impl<L: Language> SyntaxNodeChildren<L> {
  /// Keep only nodes whose typed kind satisfies `matcher`, and any failed step.
  pub fn by_kind(self, matcher: impl Fn(L::Kind) -> bool) -> impl Iterator<Item = Result<SyntaxNode<L>, CursorError>> {
    self.filter(move |step| step.as_ref().map_or(true, |node| matcher(node.kind())))
  }
}

/// Typed direct child-element iterator. A failed step is yielded once and ends the iteration.
#[derive(Debug, Clone)]
pub struct SyntaxElementChildren<L: Language> {
  /// Raw child iterator.
  raw:      cursor::SyntaxElementChildren,
  /// Compile-time language marker.
  language: PhantomData<L>,
}

impl<L: Language> Iterator for SyntaxElementChildren<L> {
  type Item = Result<SyntaxElement<L>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|step| step.map(SyntaxElement::from))
  }
}

impl<L: Language> SyntaxElementChildren<L> {
  /// Keep only elements whose typed kind satisfies `matcher`, and any failed step.
  pub fn by_kind(self, matcher: impl Fn(L::Kind) -> bool) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> {
    self.filter(move |step| step.as_ref().map_or(true, |element| matcher(element.kind())))
  }
}

/// Define one typed preorder wrapper with shared skip delegation.
macro_rules! define_typed_preorder {
  ($(#[$metadata:meta])* $name:ident => $raw:path) => {
    $(#[$metadata])*
    #[derive(Debug, Clone)]
    pub struct $name<L: Language> {
      /// Raw preorder iterator.
      raw: $raw,
      /// Compile-time language marker.
      language: PhantomData<L>,
    }

    impl<L: Language> $name<L> {
      /// Skip descendants of the node most recently entered.
      ///
      /// # Errors
      ///
      /// Returns a [`TraversalError`] when no node-entry window is active or a skip was already
      /// requested.
      pub fn skip_subtree(&mut self) -> Result<(), TraversalError> {
        self.raw.skip_subtree()
      }
    }
  };
}

define_typed_preorder!(/// Typed node-only preorder traversal. A failed step is yielded once and ends the traversal.
Preorder => cursor::Preorder);

impl<L: Language> Iterator for Preorder<L> {
  type Item = Result<WalkEvent<SyntaxNode<L>>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|step| step.map(|event| event.map(SyntaxNode::from)))
  }
}

define_typed_preorder!(/// Typed preorder traversal including tokens. A failed step is yielded once and ends the traversal.
PreorderWithTokens => cursor::PreorderWithTokens);

impl<L: Language> Iterator for PreorderWithTokens<L> {
  type Item = Result<WalkEvent<SyntaxElement<L>>, CursorError>;

  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|step| step.map(|event| event.map(SyntaxElement::from)))
  }
}

impl<L: Language> SyntaxEditor<L> {
  /// Materialize a typed immutable source subtree into a transactional editor.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::Green`] when a child offset is not representable or an allocation fails.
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

impl<L: Language> From<cursor::SyntaxNode> for SyntaxNode<L> {
  fn from(raw: cursor::SyntaxNode) -> Self {
    Self {
      raw,
      language: PhantomData,
    }
  }
}

impl<L: Language> From<SyntaxNode<L>> for cursor::SyntaxNode {
  fn from(node: SyntaxNode<L>) -> Self {
    node.raw
  }
}

impl<L: Language> From<cursor::SyntaxToken> for SyntaxToken<L> {
  fn from(raw: cursor::SyntaxToken) -> Self {
    Self {
      raw,
      language: PhantomData,
    }
  }
}

impl<L: Language> From<SyntaxToken<L>> for cursor::SyntaxToken {
  fn from(token: SyntaxToken<L>) -> Self {
    token.raw
  }
}

impl<L: Language> From<cursor::SyntaxElement> for SyntaxElement<L> {
  fn from(element: cursor::SyntaxElement) -> Self {
    element.map(SyntaxNode::from, SyntaxToken::from)
  }
}

impl<L: Language> From<SyntaxElement<L>> for cursor::SyntaxElement {
  fn from(element: SyntaxElement<L>) -> Self {
    element.map(cursor::SyntaxNode::from, cursor::SyntaxToken::from)
  }
}

impl<L: Language> From<SyntaxNode<L>> for SyntaxElement<L> {
  fn from(node: SyntaxNode<L>) -> Self {
    Self::Node(node)
  }
}

impl<L: Language> From<SyntaxToken<L>> for SyntaxElement<L> {
  fn from(token: SyntaxToken<L>) -> Self {
    Self::Token(token)
  }
}

#[cfg(test)]
mod tests {
  /// Native optional test node retained on both sides of a comparison.
  type OptionalTestNode = Option<SyntaxNode<TestLanguage>>;
  /// Native optional test token retained on both sides of a comparison.
  type OptionalTestToken = Option<SyntaxToken<TestLanguage>>;
  /// Native optional test element retained on both sides of a comparison.
  type OptionalTestElement = Option<SyntaxElement<TestLanguage>>;
  /// Native boundary tokens retained on both sides of a comparison.
  type BoundaryTokens = (Option<SyntaxToken<TestLanguage>>, Option<SyntaxToken<TestLanguage>>);
  /// Native green replacement retained on both sides of a comparison.
  type GreenReplacement = Result<GreenNode, GreenError>;
  /// Native optional node event retained on both sides of a comparison.
  type OptionalNodeEvent = Option<WalkEvent<SyntaxNode<TestLanguage>>>;
  /// Native skip result retained on both sides of a comparison.
  type SkipResult = Result<(), TraversalError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native condition assertion or fixture failure.
    #[error(transparent)]
    Condition(#[from] ConditionFailure),
    /// The syntax-tree fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// A step through the fixture failed.
    #[error(transparent)]
    Step(#[from] crate::CursorError),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native range assertion or fixture failure.
    #[error(transparent)]
    Range(#[from] ResultFailure<crate::RangeError>),
    /// Native traversal assertion or fixture failure.
    #[error(transparent)]
    Traversal(#[from] ResultFailure<TraversalError>),
    /// Native edit assertion or fixture failure.
    #[error(transparent)]
    Edit(#[from] ResultFailure<crate::EditError>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<SyntaxNode<TestLanguage>>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<SyntaxToken<TestLanguage>>),
    /// Native element assertion or fixture failure.
    #[error(transparent)]
    Element(#[from] OptionFailure<SyntaxElement<TestLanguage>>),
    /// Native node event assertion or fixture failure.
    #[error(transparent)]
    NodeEvent(#[from] OptionFailure<WalkEvent<SyntaxNode<TestLanguage>>>),
    /// Native element event assertion or fixture failure.
    #[error(transparent)]
    ElementEvent(#[from] OptionFailure<WalkEvent<SyntaxElement<TestLanguage>>>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native range comparison assertion or fixture failure.
    #[error(transparent)]
    RangeComparison(#[from] ComparisonFailure<TextRange, TextRange>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native node comparison assertion or fixture failure.
    #[error(transparent)]
    NodeComparison(#[from] ComparisonFailure<SyntaxNode<TestLanguage>, SyntaxNode<TestLanguage>>),
    /// Native token comparison assertion or fixture failure.
    #[error(transparent)]
    TokenComparison(#[from] ComparisonFailure<SyntaxToken<TestLanguage>, SyntaxToken<TestLanguage>>),
    /// Native element comparison assertion or fixture failure.
    #[error(transparent)]
    ElementComparison(#[from] ComparisonFailure<SyntaxElement<TestLanguage>, SyntaxElement<TestLanguage>>),
    /// Native optional node assertion or fixture failure.
    #[error(transparent)]
    OptionalNode(#[from] ComparisonFailure<OptionalTestNode, OptionalTestNode>),
    /// Native optional token assertion or fixture failure.
    #[error(transparent)]
    OptionalToken(#[from] ComparisonFailure<OptionalTestToken, OptionalTestToken>),
    /// Native optional element assertion or fixture failure.
    #[error(transparent)]
    OptionalElement(#[from] ComparisonFailure<OptionalTestElement, OptionalTestElement>),
    /// Native boundary assertion or fixture failure.
    #[error(transparent)]
    Boundary(#[from] ComparisonFailure<BoundaryTokens, BoundaryTokens>),
    /// Native replacement assertion or fixture failure.
    #[error(transparent)]
    Replacement(#[from] ComparisonFailure<GreenReplacement, GreenReplacement>),
    /// Native optional node event assertion or fixture failure.
    #[error(transparent)]
    OptionalNodeEvent(#[from] ComparisonFailure<OptionalNodeEvent, OptionalNodeEvent>),
    /// Native skip assertion or fixture failure.
    #[error(transparent)]
    Skip(#[from] ComparisonFailure<SkipResult, SkipResult>),
    /// Native parent assertion or fixture failure.
    #[error(transparent)]
    Parent(#[from] ComparisonFailure<Option<crate::EditorNodeId>, Option<crate::EditorNodeId>>),
    /// Native index assertion or fixture failure.
    #[error(transparent)]
    Index(#[from] ComparisonFailure<Option<usize>, Option<usize>>),
    /// Native children assertion or fixture failure.
    #[error(transparent)]
    Children(#[from] ComparisonFailure<Vec<crate::EditorElementId>, Vec<crate::EditorElementId>>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native literal text assertion or fixture failure.
    #[error(transparent)]
    LiteralText(#[from] ComparisonFailure<String, &'static str>),
    /// Native offset tokens assertion or fixture failure.
    #[error(transparent)]
    OffsetTokens(#[from] PredicateFailure<TokenAtOffset<SyntaxToken<TestLanguage>>>),
    /// Native event assertion or fixture failure.
    #[error(transparent)]
    Event(#[from] PredicateFailure<Option<WalkEvent<SyntaxNode<TestLanguage>>>>),
    /// Native text predicate assertion or fixture failure.
    #[error(transparent)]
    TextPredicate(#[from] PredicateFailure<String>),
  }

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ConditionFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::Language as _;
  use super::SyntaxEditor;
  use super::SyntaxElement;
  use super::SyntaxNode;
  use super::SyntaxToken;
  use crate::Direction;
  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::TextSize;
  use crate::TokenAtOffset;
  use crate::TraversalError;
  use crate::WalkEvent;
  use crate::cursor;
  use crate::internal::test_support::FixtureError;
  use crate::internal::test_support::TestLanguage;
  use crate::internal::test_support::ensure_one_word;
  use crate::internal::test_support::typed_root;
  use crate::internal::test_support::typed_token_root;

  /// Build the typed tree `root(token a, branch(token b), token c)`.
  fn typed_tree() -> Result<SyntaxNode<TestLanguage>, FixtureError> {
    let leading = ensure_ok(GreenToken::new(SyntaxKind(1), "a"), "typed token a must allocate")?;
    let nested = ensure_ok(GreenToken::new(SyntaxKind(1), "b"), "typed token b must allocate")?;
    let trailing = ensure_ok(GreenToken::new(SyntaxKind(1), "c"), "typed token c must allocate")?;
    let branch = ensure_ok(
      GreenNode::new(SyntaxKind(2), [GreenElement::from(nested)]),
      "the typed branch must allocate",
    )?;
    let root = ensure_ok(
      GreenNode::new(SyntaxKind(0), [
        GreenElement::from(leading),
        GreenElement::from(branch),
        GreenElement::from(trailing),
      ]),
      "the typed root must allocate",
    )?;
    typed_root(root)
  }

  /// Extract a token from a typed element.
  fn typed_token(element: SyntaxElement<TestLanguage>) -> Result<SyntaxToken<TestLanguage>, OptionFailure<SyntaxToken<TestLanguage>>> {
    ensure_some(element.into_token(), "the typed element must be a token")
  }

  #[test]
  fn typed_cursor_root_and_child_navigation_match_raw_semantics() -> Result<(), TestError> {
    let root = typed_tree()?;
    ensure_eq(root.kind(), SyntaxKind(0), "typed kind conversion must preserve the root kind").map(drop)?;
    ensure_eq(
      root.text_range(),
      TextRange::new(TextSize::from(0), TextSize::from(3)),
      "typed ranges must match raw ranges",
    )
    .map(drop)?;
    ensure_eq(root.index(), 0, "a typed root index must be zero").map(drop)?;
    ensure_eq(root.text().to_string(), "abc".to_owned(), "typed text must retain lossless source").map(drop)?;
    ensure_eq(root.green().kind(), SyntaxKind(0), "typed green access must borrow the root handle").map(drop)?;
    ensure_eq(root.parent(), None, "a typed root must have no parent").map(drop)?;
    ensure_eq(root.ancestors().count(), 1, "typed root ancestors must include the root").map(drop)?;

    let branch = ensure_some(root.first_child()?, "typed node navigation must find the branch")?;
    ensure_eq(branch.kind(), SyntaxKind(2), "typed node navigation must skip direct tokens").map(drop)?;
    ensure_eq(
      ensure_some(root.last_child()?, "the typed last child must exist")?,
      branch,
      "the sole child node must be both first and last",
    )
    .map(drop)?;
    ensure_eq(
      root.first_child_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "typed matcher misses must return None",
    )
    .map(drop)?;
    ensure_some(
      root.first_child_by_kind(&|kind| kind == SyntaxKind(2))?,
      "typed matcher hits must return the node",
    )
    .map(drop)?;
    ensure_eq(root.children().count(), 1, "typed child iteration must expose direct nodes").map(drop)?;
    ensure_eq(
      root.children().by_kind(|kind| kind == SyntaxKind(2)).count(),
      1,
      "typed child filtering must use typed kinds",
    )
    .map(drop)?;
    ensure_eq(
      root.children_with_tokens().count(),
      3,
      "typed element iteration must preserve all children",
    )
    .map(drop)?;
    ensure_eq(
      root.children_with_tokens().by_kind(|kind| kind == SyntaxKind(1)).count(),
      2,
      "typed element filtering must preserve matching tokens",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_token_navigation_matches_raw_semantics() -> Result<(), TestError> {
    let root = typed_tree()?;
    let first = typed_token(ensure_some(root.first_child_or_token()?, "the typed first element must exist")?)?;
    let last = typed_token(ensure_some(root.last_child_or_token()?, "the typed final element must exist")?)?;
    ensure_eq(first.text().to_owned(), "a", "the typed first token text must be exact").map(drop)?;
    ensure_eq(last.text().to_owned(), "c", "the typed final token text must be exact").map(drop)?;
    ensure_eq(first.kind(), SyntaxKind(1), "typed token kinds must convert from raw").map(drop)?;
    ensure_eq(first.index(), 0, "typed token indices must preserve source position").map(drop)?;
    ensure_eq(
      first.green().text().to_owned(),
      "a",
      "typed token green access must borrow the handle",
    )
    .map(drop)?;
    ensure_some(first.parent(), "a direct typed token must have a parent").map(drop)?;
    ensure_eq(
      first.parent_ancestors().count(),
      1,
      "typed token ancestors must begin at its parent",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(first.next_sibling_or_token()?, "the typed first token must have a sibling")?.kind(),
      SyntaxKind(2),
      "typed next-element navigation must cross variants",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(last.prev_sibling_or_token()?, "the typed final token must have a sibling")?.kind(),
      SyntaxKind(2),
      "typed previous-element navigation must cross variants",
    )
    .map(drop)?;
    ensure_eq(
      first.siblings_with_tokens(Direction::Next).count(),
      3,
      "typed sibling iteration must include its start",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(first.next_token()?, "the first typed token must advance")?
        .text()
        .to_owned(),
      "b",
      "typed token navigation must enter nodes",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(last.prev_token()?, "the final typed token must retreat")?
        .text()
        .to_owned(),
      "b",
      "typed token navigation must leave nodes",
    )
    .map(drop)?;
    ensure_eq(root.first_token()?, Some(first), "typed first_token must find the leftmost token").map(drop)?;
    ensure_eq(root.last_token()?, Some(last), "typed last_token must find the rightmost token").map(drop)?;
    ensure_eq(root.descendants().count(), 2, "typed descendants must include root and branch").map(drop)?;
    ensure_eq(
      root.descendants_with_tokens().count(),
      5,
      "typed element descendants must include nodes and tokens",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_queries_formatting_and_traversal_match_raw_semantics() -> Result<(), TestError> {
    let root = typed_tree()?;
    let touching = ensure_ok(root.token_at_offset(TextSize::from(1)), "typed boundary lookup must validate")?;
    ensure_that(touching, "typed boundary lookup must preserve left-to-right polarity", |subject| {
      matches!(subject, TokenAtOffset::Between(_, _))
    })
    .map(drop)?;
    ensure_eq(
      ensure_some(
        ensure_ok(
          root.child_or_token_at_range(TextRange::new(TextSize::from(1), TextSize::from(2))),
          "typed direct-child range lookup must validate",
        )?,
        "the branch range must select a child",
      )?
      .kind(),
      SyntaxKind(2),
      "typed direct-child queries must preserve raw selection",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(
        root.covering_element(TextRange::new(TextSize::from(1), TextSize::from(2))),
        "typed covering lookup must validate",
      )?
      .kind(),
      SyntaxKind(1),
      "typed covering queries must descend to the token",
    )
    .map(drop)?;
    ensure_eq(root.clone_subtree()?.parent(), None, "typed subtree cloning must produce a root").map(drop)?;
    ensure_eq(
      format!("{root:#?}"),
      concat!(
        "SyntaxKind(0)@0..3\n",
        "  SyntaxKind(1)@0..1 \"a\"\n",
        "  SyntaxKind(2)@1..2\n",
        "    SyntaxKind(1)@1..2 \"b\"\n",
        "  SyntaxKind(1)@2..3 \"c\"\n",
      )
      .to_owned(),
      "typed alternate debug must render the complete tree with checked indentation",
    )
    .map(drop)?;

    let events = root.preorder().collect::<Result<Vec<_>, _>>()?;
    ensure_that(
      events.first().cloned(),
      "typed preorder must enter the root first",
      |subject| matches!(subject, Some(WalkEvent::Enter(node)) if node.kind() == SyntaxKind(0)),
    )
    .map(drop)?;
    let token_events = root.preorder_with_tokens().count();
    ensure_eq(
      token_events.to_owned(),
      10,
      "typed element preorder must emit balanced events for five elements",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Assert thread-transfer traits through a generic bound.
  fn send_sync<Value: Send + Sync>() {}

  #[test]
  fn typed_handles_remain_one_word_send_and_sync() -> Result<(), TestError> {
    send_sync::<SyntaxNode<TestLanguage>>();
    send_sync::<SyntaxToken<TestLanguage>>();
    ensure_one_word::<SyntaxNode<TestLanguage>>("a typed node handle must remain one machine word").map(drop)?;
    ensure_one_word::<SyntaxToken<TestLanguage>>("a typed token handle must remain one machine word")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn typed_node_wrappers_cover_matching_and_sibling_polarities() -> Result<(), TestError> {
    ensure_eq(
      TestLanguage::kind_to_raw(SyntaxKind(7)),
      SyntaxKind(7),
      "language conversion must preserve typed kinds in both directions",
    )
    .map(drop)?;
    let root = typed_tree()?;
    ensure_eq(root.to_string(), "abc".to_owned(), "typed node display must preserve source text").map(drop)?;
    let branch = ensure_some(root.first_child()?, "the typed branch must exist")?;
    ensure_eq(
      branch.next_sibling()?,
      None,
      "the sole direct child node must have no next node sibling",
    )
    .map(drop)?;
    ensure_eq(
      branch.prev_sibling()?,
      None,
      "the sole direct child node must have no previous node sibling",
    )
    .map(drop)?;
    ensure_eq(
      branch.next_sibling_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "typed node matcher navigation must return None when no later node matches",
    )
    .map(drop)?;
    ensure_eq(
      branch.siblings(Direction::Next).count(),
      1,
      "typed node sibling iteration must include its starting node",
    )
    .map(drop)?;
    ensure_eq(
      branch.siblings_with_tokens(Direction::Prev).count(),
      2,
      "typed reverse element siblings must cross from the branch to the leading token",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(branch.next_sibling_or_token()?, "the branch must have a trailing token")?.kind(),
      SyntaxKind(1),
      "typed next-element navigation must cross from a node to a token",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(branch.prev_sibling_or_token()?, "the branch must have a leading token")?.kind(),
      SyntaxKind(1),
      "typed previous-element navigation must cross from a node to a token",
    )
    .map(drop)?;
    ensure_some(
      branch.next_sibling_or_token_by_kind(&|kind| kind == SyntaxKind(1))?,
      "typed element matcher navigation must find the trailing token",
    )
    .map(drop)?;
    ensure_some(
      root.first_child_or_token_by_kind(&|kind| kind == SyntaxKind(2))?,
      "typed direct-element matching must find a node across a leading token",
    )
    .map(drop)?;
    ensure_eq(
      root.first_child_or_token_by_kind(&|kind| kind == SyntaxKind(9))?,
      None,
      "typed direct-element matching must return None on a miss",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_element_wrappers_preserve_metadata_and_boundary_tokens() -> Result<(), TestError> {
    let root = typed_tree()?;
    let branch = ensure_some(root.first_child()?, "the typed branch must exist")?;
    let first = typed_token(ensure_some(root.first_child_or_token()?, "the first typed element must exist")?)?;
    let node_element = SyntaxElement::from(branch.clone());
    let token_element = SyntaxElement::from(first.clone());
    ensure_eq(
      node_element.text_range(),
      branch.text_range(),
      "typed node elements must preserve ranges",
    )
    .map(drop)?;
    ensure_eq(
      token_element.text_range(),
      first.text_range(),
      "typed token elements must preserve ranges",
    )
    .map(drop)?;
    ensure_eq(node_element.index(), 1, "typed node elements must preserve indices").map(drop)?;
    ensure_eq(token_element.index(), 0, "typed token elements must preserve indices").map(drop)?;
    ensure_eq(
      node_element.parent(),
      Some(root.clone()),
      "typed node elements must preserve parents",
    )
    .map(drop)?;
    ensure_eq(token_element.parent(), Some(root), "typed token elements must preserve parents").map(drop)?;
    ensure_eq(
      node_element.ancestors().count(),
      2,
      "typed node-element ancestors must include the node and root",
    )
    .map(drop)?;
    ensure_eq(
      token_element.ancestors().count(),
      1,
      "typed token-element ancestors must begin at the parent",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(node_element.first_token()?, "the node element must have a first token")?
        .text()
        .to_owned(),
      "b",
      "typed node-element first_token must descend",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(node_element.last_token()?, "the node element must have a last token")?
        .text()
        .to_owned(),
      "b",
      "typed node-element last_token must descend",
    )
    .map(drop)?;
    ensure_eq(
      (token_element.first_token()?, token_element.last_token()?),
      (Some(first.clone()), Some(first)),
      "typed token elements must return themselves as boundary tokens",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_element_wrappers_preserve_navigation_and_conversion_identity() -> Result<(), TestError> {
    let root = typed_tree()?;
    let branch = ensure_some(root.first_child()?, "the typed branch must exist")?;
    let first = typed_token(ensure_some(root.first_child_or_token()?, "the first typed element must exist")?)?;
    let node_element = SyntaxElement::from(branch);
    let token_element = SyntaxElement::from(first.clone());
    ensure_eq(
      token_element.prev_sibling_or_token()?,
      None,
      "the first typed token element must have no previous sibling",
    )
    .map(drop)?;
    ensure_eq(
      token_element.next_sibling_or_token()?,
      Some(node_element.clone()),
      "typed token-element navigation must cross to the branch",
    )
    .map(drop)?;
    ensure_eq(
      node_element.prev_sibling_or_token()?,
      Some(token_element),
      "typed node-element navigation must cross to the leading token",
    )
    .map(drop)?;
    ensure_some(
      node_element.next_sibling_or_token()?,
      "typed node-element navigation must cross to the trailing token",
    )
    .map(drop)?;

    let raw_root: cursor::SyntaxNode = root.clone().into();
    let reconstructed = SyntaxNode::<TestLanguage>::from(raw_root);
    ensure_eq(reconstructed, root, "typed-to-raw-to-typed node conversion must preserve identity").map(drop)?;
    let raw_element: cursor::SyntaxElement = node_element.clone().into();
    ensure_eq(
      SyntaxElement::<TestLanguage>::from(raw_element),
      node_element,
      "typed-to-raw-to-typed element conversion must preserve variant and identity",
    )
    .map(drop)?;
    let raw_token: cursor::SyntaxToken = first.clone().into();
    ensure_eq(
      SyntaxToken::<TestLanguage>::from(raw_token),
      first,
      "typed-to-raw-to-typed token conversion must preserve identity",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_replacements_preserve_success_and_kind_failure() -> Result<(), TestError> {
    let root = typed_tree()?;
    let branch = ensure_some(root.first_child()?, "the typed branch must exist")?;
    let first = typed_token(ensure_some(root.first_child_or_token()?, "the first typed element must exist")?)?;
    let replacement = ensure_ok(
      GreenNode::new(SyntaxKind(2), [GreenElement::from(ensure_ok(
        GreenToken::new(SyntaxKind(1), "B"),
        "the typed node replacement token must allocate",
      )?)]),
      "the typed node replacement must allocate",
    )?;
    let rebuilt = ensure_ok(branch.replace_with(replacement), "typed node replacement must delegate")?;
    ensure_eq(
      rebuilt.to_string(),
      "aBc".to_owned(),
      "typed node replacement must rebuild its context",
    )
    .map(drop)?;
    let rejected_replacement = ensure_eq(
      branch.replace_with(ensure_ok(
        GreenNode::new(SyntaxKind(9), iter::empty()),
        "the mismatched typed node must allocate",
      )?),
      Err(GreenError::KindMismatch {
        expected: SyntaxKind(2),
        actual:   SyntaxKind(9),
      }),
      "typed node replacement must preserve kind-mismatch errors",
    )?;
    let token_rebuilt = ensure_ok(
      first.replace_with(ensure_ok(
        GreenToken::new(SyntaxKind(1), "A"),
        "the typed token replacement must allocate",
      )?),
      "typed token replacement must delegate",
    )?;
    ensure_eq(
      token_rebuilt.to_string(),
      "Abc".to_owned(),
      "typed token replacement must rebuild its context",
    )
    .map(|final_check| (rejected_replacement, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_preorder_delegates_valid_and_invalid_skip_transitions() -> Result<(), TestError> {
    let root = typed_tree()?;
    let mut node_preorder = root.preorder();
    let _root_enter = ensure_some(node_preorder.next().transpose()?, "typed node preorder must enter the root")?;
    ensure_ok(node_preorder.skip_subtree(), "typed node preorder must delegate a valid skip")?;
    let _root_leave = ensure_some(node_preorder.next().transpose()?, "a typed root skip must retain the leave event")?;
    ensure_eq(node_preorder.next().transpose()?, None, "a typed root skip must omit descendants").map(drop)?;

    let mut element_preorder = root.preorder_with_tokens();
    let _element_root_enter = ensure_some(element_preorder.next().transpose()?, "typed element preorder must enter the root")?;
    let _token_enter = ensure_some(
      element_preorder.next().transpose()?,
      "typed element preorder must enter the first token",
    )?;
    let duplicate_skip = ensure_eq(
      element_preorder.skip_subtree(),
      Err(TraversalError::NoNodeSubtree),
      "typed element preorder must reject a skip after entering a token",
    )?;
    ensure_some(
      element_preorder.next().transpose()?,
      "a rejected typed skip must leave traversal state able to advance",
    )
    .map(|final_check| (duplicate_skip, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_token_debug_truncates_only_at_unicode_boundaries() -> Result<(), TestError> {
    let long_token = ensure_some(
      typed_token_root(SyntaxKind(0), SyntaxKind(1), "abcdefghijklmnopqrstu\u{1f642}tail")?.first_token()?,
      "the long typed debug token must be reachable",
    )?;
    ensure_that(
      format!("{long_token:?}"),
      "typed token debug truncation must stop at a valid UTF-8 boundary",
      |subject| subject.ends_with(" ..."),
    )
    .map(drop)?;
    ensure_eq(
      long_token.to_string(),
      "abcdefghijklmnopqrstu\u{1f642}tail".to_owned(),
      "typed token display must remain untruncated",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_editor_delegates_identity_and_metadata_queries() -> Result<(), TestError> {
    let source = typed_tree()?;
    let branch_source = ensure_some(source.first_child()?, "the typed source branch must exist")?;
    let b_source = ensure_some(branch_source.first_token()?, "the typed source b token must exist")?;
    let editor = ensure_ok(SyntaxEditor::new(&source), "the typed source must load into an editor")?;
    ensure_that(
      format!("{editor:?}"),
      "typed editor diagnostics must identify the transactional editor state",
      |subject| subject.contains("SyntaxEditor"),
    )
    .map(drop)?;
    let root = editor.root_id();
    let branch = ensure_ok(editor.node_id(&branch_source), "typed node source lookup must resolve")?;
    let b_id = ensure_ok(editor.token_id(&b_source), "typed token source lookup must resolve")?;
    let branch_element = crate::EditorElementId::Node(branch.clone());
    let b_element = crate::EditorElementId::Token(b_id.clone());
    ensure_eq(
      ensure_ok(editor.kind(&branch_element), "typed editor kind must resolve")?,
      SyntaxKind(2),
      "typed editor kind must convert",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.parent(&branch_element), "typed editor parent must resolve")?,
      Some(root),
      "typed editor parent must preserve IDs",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.index(&branch_element), "typed editor index must resolve")?,
      Some(1),
      "typed editor index must be exact",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.children(&branch), "typed editor children must resolve")?,
      vec![b_element],
      "typed editor children must preserve order",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.text_len(&branch_element), "typed editor length must resolve")?,
      TextSize::from(1),
      "typed editor length must be exact",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.text_range(&branch_element), "typed editor range must resolve")?,
      TextRange::new(TextSize::from(1), TextSize::from(2)),
      "typed editor range must be exact",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.token_text(&b_id), "typed editor token text must resolve")?.to_owned(),
      "b",
      "typed editor text must be exact",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_editor_delegates_import_splice_and_completion() -> Result<(), TestError> {
    let source = typed_tree()?;
    let branch_source = ensure_some(source.first_child()?, "the typed source branch must exist")?;
    let b_source = ensure_some(branch_source.first_token()?, "the typed source b token must exist")?;
    let mut editor = ensure_ok(SyntaxEditor::new(&source), "the typed source must load into an editor")?;
    let root = editor.root_id();
    let branch = ensure_ok(editor.node_id(&branch_source), "typed node source lookup must resolve")?;
    let b_id = ensure_ok(editor.token_id(&b_source), "typed token source lookup must resolve")?;
    let b_element = crate::EditorElementId::Token(b_id);
    let imported_green = ensure_ok(
      editor.import_green(GreenElement::from(ensure_ok(
        GreenToken::new(SyntaxKind(1), "x"),
        "the typed imported green token must allocate",
      )?)),
      "typed green import must succeed",
    )?;
    let external = typed_tree()?;
    let external_token = ensure_some(external.first_token()?, "the typed external token must exist")?;
    let imported_syntax = ensure_ok(
      editor.import(SyntaxElement::from(external_token)),
      "typed syntax import must succeed",
    )?;
    let outcome = ensure_ok(
      editor.splice_children(&branch, 0..1, [imported_green, imported_syntax]),
      "typed splice must delegate transactionally",
    )?;
    ensure_eq(
      outcome.detached().to_owned(),
      vec![b_element.clone()],
      "typed splice outcomes must expose detached IDs",
    )
    .map(drop)?;
    ensure_eq(
      outcome.into_detached(),
      vec![b_element],
      "consuming a typed splice outcome must preserve the detached ID order",
    )
    .map(drop)?;
    let completed = ensure_ok(editor.into_syntax(&root), "typed completion must succeed")?;
    ensure_eq(
      completed.to_string(),
      "axac".to_owned(),
      "typed completion must preserve delegated edit order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn typed_editor_delegates_detachment() -> Result<(), TestError> {
    let source = typed_tree()?;
    let branch_source = ensure_some(source.first_child()?, "the typed source branch must exist")?;
    let mut detach_editor = ensure_ok(SyntaxEditor::new(&source), "the typed source must load into an editor")?;
    let branch = ensure_ok(detach_editor.node_id(&branch_source), "typed detach source lookup must resolve")?;
    ensure(
      ensure_ok(
        detach_editor.detach(&crate::EditorElementId::Node(branch)),
        "typed detach must delegate",
      )?,
      "typed detach must report removal",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
