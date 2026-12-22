use std::fmt;
use std::hash::Hash;
use std::iter;
use std::marker::PhantomData;

use crate::CursorError;
use crate::Direction;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenNodeData;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::RangeError;
use crate::SyntaxKind;
use crate::SyntaxText;
use crate::TextRange;
use crate::TextSize;
use crate::TokenAtOffset;
use crate::WalkEvent;
use crate::cursor;
use crate::green::GreenTokenData;
use crate::strict;
use crate::utility_types::syntax_element_methods;

mod editor;
pub use self::editor::SyntaxEditor;

/// Visit a sequence starting at the current cursor. A failed step ends the sequence.
fn checked_siblings<T: Clone>(
  start: T,
  next: impl Fn(&T) -> Result<Option<T>, CursorError>,
) -> impl Iterator<Item = Result<T, CursorError>> {
  let mut first = Some(start);
  let mut previous = None;
  iter::from_fn(move || {
    let step = match first.take() {
      Some(initial) => Ok(initial),
      None => next(&previous.take()?).transpose()?,
    };
    if let Ok(ref cursor) = step {
      previous = Some(cursor.clone());
    }
    Some(step)
  })
}

/// Maps the language's syntax kinds to the raw tags in the green tree.
pub trait Language: Sized + Copy + fmt::Debug + Eq + Ord + Hash {
  /// Kind shared by the language's nodes and tokens.
  type Kind: Sized + Copy + fmt::Debug + Eq + Ord + Hash;

  /// Interpret a raw tag in this language.
  fn kind_from_raw(raw: SyntaxKind) -> Self::Kind;
  /// Encode a kind for a green node or token.
  fn kind_to_raw(kind: Self::Kind) -> SyntaxKind;
}

/// A language-specific cursor pointing to a node in a syntax tree.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SyntaxNode<L: Language> {
  /// Position in the immutable tree.
  raw: cursor::SyntaxNode,
  /// Language that interprets the raw kind.
  _p:  PhantomData<L>,
}

/// A language-specific cursor pointing to a token or its attached trivia.
#[derive(Clone, PartialEq, Eq, Hash)]
pub struct SyntaxToken<L: Language> {
  /// Position of the leaf.
  raw: cursor::SyntaxToken,
  /// Language that interprets the raw kind.
  _p:  PhantomData<L>,
}

/// A syntax node or token in the same language.
pub type SyntaxElement<L> = NodeOrToken<SyntaxNode<L>, SyntaxToken<L>>;

/// Preserve absence and the language when projecting a raw child or sibling.
macro_rules! element_queries {
  ($($(#[$doc:meta])* $method:ident),+ $(,)?) => {
    $(
      $(#[$doc])*
      pub fn $method(&self) -> Option<SyntaxElement<L>> {
        self.raw.$method().map(SyntaxElement::from)
      }
    )+
  };
}

impl<L: Language> fmt::Debug for SyntaxNode<L> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    if !f.alternate() {
      return write!(f, "{:?}@{:?}", self.kind(), self.text_range());
    }
    let mut level = 0_usize;
    for event in self.preorder_with_tokens() {
      match event {
        WalkEvent::Enter(element) => {
          (0..level).try_for_each(|_| f.write_str("  "))?;
          match element {
            NodeOrToken::Node(node) => writeln!(f, "{node:?}")?,
            NodeOrToken::Token(token) => writeln!(f, "{token:?}")?,
          }
          level = level.saturating_add(1);
        }
        WalkEvent::Leave(_) => level = level.saturating_sub(1),
      }
    }
    Ok(())
  }
}

impl<L: Language> fmt::Display for SyntaxNode<L> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.raw, f)
  }
}

impl<L: Language> fmt::Debug for SyntaxToken<L> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{:?}@{:?}", self.kind(), self.text_range())?;
    let text = self.text();
    if text.len() < 25 {
      write!(f, " {text:?}")?;
    } else {
      let prefix = text.get(..text.ceil_char_boundary(21)).ok_or(fmt::Error)?;
      write!(f, " {:?}", format!("{prefix} ..."))?;
    }
    if self
      .leading_trivia()
      .chain(self.trailing_trivia())
      .all(|it| it.text().is_empty())
    {
      return Ok(());
    }
    write!(f, " [")?;
    for (idx, trivia) in self.leading_trivia().filter(|it| !it.text().is_empty()).enumerate() {
      if idx > 0 {
        write!(f, ", ")?;
      }
      write!(f, "{:?}({:?})", trivia.kind(), trivia.text())?;
    }
    write!(f, "] [")?;
    for (idx, trivia) in self.trailing_trivia().filter(|it| !it.text().is_empty()).enumerate() {
      if idx > 0 {
        write!(f, ", ")?;
      }
      write!(f, "{:?}({:?})", trivia.kind(), trivia.text())?;
    }
    write!(f, "]")
  }
}

impl<L: Language> fmt::Display for SyntaxToken<L> {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(&self.raw, f)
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

/// A node and a nontrivia token both occupy a slot in their parent.
macro_rules! checked_siblings {
  () => {
    /// Next child slot in this parent, including tokens.
    ///
    /// # Errors
    ///
    /// Reports a failed cursor allocation.
    pub fn try_next_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
      SyntaxElement::from(self.clone()).try_adjacent(Direction::Next)
    }

    /// Previous child slot in this parent, including tokens.
    ///
    /// # Errors
    ///
    /// Reports a failed cursor allocation.
    pub fn try_prev_sibling_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
      SyntaxElement::from(self.clone()).try_adjacent(Direction::Prev)
    }

    /// Walk this element and its siblings, propagating the first failed step.
    pub fn try_siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> + use<L> {
      checked_siblings(SyntaxElement::from(self.clone()), move |element| element.try_adjacent(direction))
    }
  };
}

impl<L: Language> SyntaxNode<L> {
  /// Checked direct child nodes, skipping token slots.
  #[must_use]
  pub fn try_children(&self) -> strict::Children<Self> {
    strict::Children::new(cursor::ChildSlots::new(self.raw.clone()))
  }

  /// Checked direct child nodes and tokens in source order.
  #[must_use]
  pub fn try_children_with_tokens(&self) -> strict::Children<SyntaxElement<L>> {
    strict::Children::new(cursor::ChildSlots::new(self.raw.clone()))
  }

  /// Read a child slot without creating a cursor for unrelated siblings.
  fn try_element_at(&self, index: usize) -> Result<Option<SyntaxElement<L>>, CursorError> {
    Ok(self.raw.try_element_at(index)?.map(SyntaxElement::from))
  }

  /// First direct child node.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation.
  #[allow(
    clippy::single_call_fn,
    reason = "Checked preorder and parsers can request one node while skipping token slots."
  )]
  pub fn try_first_child(&self) -> Result<Option<Self>, CursorError> {
    Ok(self.raw.try_child_from(0, Direction::Next)?.map(Self::from))
  }

  /// First direct child accepted by a kind predicate.
  ///
  /// # Errors
  ///
  /// Propagates a failed step encountered before a match.
  pub fn first_child_by_kind(&self, matches: impl FnMut(L::Kind) -> bool) -> Result<Option<Self>, CursorError> {
    self.try_children().by_kind(matches).next().transpose()
  }

  /// First direct child, including tokens.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation.
  #[allow(
    clippy::single_call_fn,
    reason = "Mixed preorder and parser consumers need the first slot including punctuation."
  )]
  pub fn try_first_child_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    self.try_element_at(0)
  }

  /// Last direct child, including tokens.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation.
  pub fn try_last_child_or_token(&self) -> Result<Option<SyntaxElement<L>>, CursorError> {
    let Some(index) = self.green().children().len().checked_sub(1) else {
      return Ok(None);
    };
    self.try_element_at(index)
  }

  /// Next node in the same parent.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation.
  pub fn try_next_sibling(&self) -> Result<Option<Self>, CursorError> {
    self.try_sibling(Direction::Next)
  }

  /// Previous node in the same parent.
  ///
  /// # Errors
  ///
  /// Reports a failed cursor allocation.
  pub fn try_prev_sibling(&self) -> Result<Option<Self>, CursorError> {
    self.try_sibling(Direction::Prev)
  }

  /// Resolve one sibling node, skipping token positions.
  fn try_sibling(&self, direction: Direction) -> Result<Option<Self>, CursorError> {
    let Some(parent) = self.parent() else { return Ok(None) };
    let Some(index) = cursor::adjacent(self.index(), direction) else {
      return Ok(None);
    };
    Ok(parent.raw.try_child_from(index, direction)?.map(Self::from))
  }

  /// Walk this node and its siblings until the first failed cursor allocation.
  pub fn try_siblings(&self, direction: Direction) -> impl Iterator<Item = Result<Self, CursorError>> + use<L> {
    checked_siblings(self.clone(), move |node| node.try_sibling(direction))
  }

  /// Checked node-only preorder events.
  #[must_use]
  pub fn try_preorder(&self) -> strict::Preorder<Self> {
    strict::Preorder::new(self.clone())
  }

  /// Checked preorder events including ordinary tokens.
  #[must_use]
  pub fn try_preorder_with_tokens(&self) -> strict::Preorder<SyntaxElement<L>> {
    strict::Preorder::new(self.clone().into())
  }

  /// Visit all nodes in preorder and propagate a failed step once.
  pub fn try_descendants(&self) -> impl Iterator<Item = Result<Self, CursorError>> + use<L> {
    self.try_preorder().filter_map(WalkEvent::entered)
  }

  /// Visit nodes and tokens in preorder and propagate a failed step once.
  pub fn try_descendants_with_tokens(&self) -> impl Iterator<Item = Result<SyntaxElement<L>, CursorError>> + use<L> {
    self.try_preorder_with_tokens().filter_map(WalkEvent::entered)
  }

  /// Find a direct child or attached trivia by range.
  ///
  /// # Errors
  ///
  /// Returns an allocation failure separately from an absent element.
  #[allow(
    clippy::single_call_fn,
    reason = "Checked pointer resolution needs the language-specific child without losing cursor failures."
  )]
  pub fn try_child_or_token_at_range(&self, range: TextRange) -> Result<Option<SyntaxElement<L>>, CursorError> {
    Ok(self.raw.try_child_or_token_at_range(range)?.map(SyntaxElement::from))
  }

  checked_siblings!();

  /// Attach a new root cursor to a shared green tree at offset zero.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "Both example parsers attach a typed cursor directly to the green root returned by their builder."
  )]
  pub fn new_root(green: GreenNode) -> Self {
    Self::from(cursor::SyntaxNode::new_root(green))
  }

  /// Allocate a typed root with a recoverable allocation failure.
  ///
  /// # Errors
  ///
  /// Returns [`cursor::CursorError`] if the root cannot be allocated.
  #[allow(
    clippy::single_call_fn,
    reason = "Typed AST cloning must preserve the root allocation error without exposing a raw cursor."
  )]
  pub fn try_new_root(green: GreenNode) -> Result<Self, CursorError> {
    cursor::SyntaxNode::try_new_root(green).map(Self::from)
  }
  /// Replace this node and return the reconstructed green root.
  ///
  /// # Panics
  ///
  /// Panics on a kind mismatch or unrepresentable result.
  #[must_use]
  pub fn replace_with(&self, replacement: GreenNode) -> GreenNode {
    self.raw.replace_with(replacement)
  }

  /// Replace this node without changing the source tree.
  ///
  /// # Errors
  ///
  /// Reports a kind mismatch or a failed reconstruction.
  pub fn try_replace_with(&self, replacement: GreenNode) -> Result<GreenNode, GreenError> {
    self.raw.try_replace_with(replacement)
  }

  /// Language kind of this node.
  #[must_use]
  pub fn kind(&self) -> L::Kind {
    L::kind_from_raw(self.raw.kind())
  }

  /// Absolute byte range of this subtree including its trivia.
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    self.raw.text_range()
  }

  /// Range from the first nontrivia token through the last.
  #[must_use]
  pub fn text_range_without_outer_trivia(&self) -> TextRange {
    self.raw.text_range_without_outer_trivia()
  }

  /// Position among all children of the parent, or zero at the root.
  #[must_use]
  pub fn index(&self) -> usize {
    self.raw.index()
  }

  /// View all text covered by this subtree.
  #[must_use]
  pub fn text(&self) -> SyntaxText {
    self.raw.text()
  }

  /// View the subtree text with outer trivia removed.
  #[must_use]
  pub fn text_without_outer_trivia(&self) -> SyntaxText {
    self.raw.text_without_outer_trivia()
  }

  /// Borrow the immutable contents underlying this node.
  #[must_use]
  pub fn green(&self) -> &GreenNodeData {
    self.raw.green()
  }

  /// Parent of this node, if it has one.
  #[allow(
    clippy::single_call_fn,
    reason = "The public parent lookup is also used directly by language-specific AST consumers."
  )]
  pub fn parent(&self) -> Option<Self> {
    self.raw.parent().map(Self::from)
  }

  /// Visit this node and each ancestor up to the root.
  pub fn ancestors(&self) -> impl Iterator<Item = Self> + use<L> {
    self.raw.ancestors().map(Self::from)
  }

  /// Root of the tree containing this node.
  #[must_use]
  pub fn tree_top(&self) -> Self {
    Self::from(self.raw.tree_top())
  }

  /// Iterate over direct children that are nodes.
  #[must_use]
  pub fn children(&self) -> SyntaxNodeChildren<L> {
    SyntaxNodeChildren {
      raw: self.raw.children(),
      _p:  PhantomData,
    }
  }

  /// Iterate over direct child nodes and tokens in source order.
  #[must_use]
  pub fn children_with_tokens(&self) -> SyntaxElementChildren<L> {
    SyntaxElementChildren {
      raw: self.raw.children_with_tokens(),
      _p:  PhantomData,
    }
  }

  /// First direct child node, skipping tokens.
  pub fn first_child(&self) -> Option<Self> {
    self.raw.first_child().map(Self::from)
  }
  /// Last direct child node, skipping tokens.
  pub fn last_child(&self) -> Option<Self> {
    self.raw.last_child().map(Self::from)
  }

  element_queries!(
    /// First direct child of either kind.
    first_child_or_token,
    /// Last direct child of either kind.
    last_child_or_token,
    /// Next adjacent sibling of either kind.
    next_sibling_or_token,
    /// Previous adjacent sibling of either kind.
    prev_sibling_or_token,
  );

  /// Following sibling node, skipping tokens.
  pub fn next_sibling(&self) -> Option<Self> {
    self.raw.next_sibling().map(Self::from)
  }
  /// Preceding sibling node, skipping tokens.
  pub fn prev_sibling(&self) -> Option<Self> {
    self.raw.prev_sibling().map(Self::from)
  }

  /// First token including leading trivia.
  pub fn first_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.first_token().map(SyntaxToken::from)
  }

  /// Last token including trailing trivia.
  pub fn last_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.last_token().map(SyntaxToken::from)
  }

  /// First token in this subtree excluding attached trivia.
  pub fn first_non_trivia_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.first_non_trivia_token().map(SyntaxToken::from)
  }

  /// Last token in this subtree excluding attached trivia.
  pub fn last_non_trivia_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.last_non_trivia_token().map(SyntaxToken::from)
  }

  /// First nontrivia token following this subtree.
  pub fn next_non_trivia_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.next_non_trivia_token().map(SyntaxToken::from)
  }

  /// Last nontrivia token preceding this subtree.
  pub fn prev_non_trivia_token(&self) -> Option<SyntaxToken<L>> {
    self.raw.prev_non_trivia_token().map(SyntaxToken::from)
  }

  /// Trivia immediately preceding the first token.
  pub fn trivia_before(&self) -> impl DoubleEndedIterator<Item = SyntaxToken<L>> + use<L> {
    self.raw.trivia_before().map(SyntaxToken::from)
  }

  /// Trivia immediately following the last token.
  pub fn trivia_after(&self) -> impl DoubleEndedIterator<Item = SyntaxToken<L>> + use<L> {
    self.raw.trivia_after().map(SyntaxToken::from)
  }

  /// Iterate from this node in the given direction, skipping tokens.
  pub fn siblings(&self, direction: Direction) -> impl Iterator<Item = Self> + use<L> {
    self.raw.siblings(direction).map(Self::from)
  }

  /// Iterate from this node through adjacent siblings.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = SyntaxElement<L>> + use<L> {
    self.raw.siblings_with_tokens(direction).map(SyntaxElement::from)
  }

  /// Visit this subtree's nodes in preorder, starting with this node.
  pub fn descendants(&self) -> impl Iterator<Item = Self> + use<L> {
    self.raw.descendants().map(Self::from)
  }

  /// Visit the nodes and tokens of this subtree in preorder.
  pub fn descendants_with_tokens(&self) -> impl Iterator<Item = SyntaxElement<L>> + use<L> {
    self.raw.descendants_with_tokens().map(NodeOrToken::from)
  }

  /// Traverse the subtree rooted at the current node (including the current
  /// node) in preorder, excluding tokens.
  #[must_use]
  pub fn preorder(&self) -> Preorder<L> {
    Preorder {
      raw: self.raw.preorder(),
      _p:  PhantomData,
    }
  }

  /// Traverse the subtree rooted at the current node (including the current
  /// node) in preorder, including tokens.
  #[must_use]
  pub fn preorder_with_tokens(&self) -> PreorderWithTokens<L> {
    PreorderWithTokens {
      raw: self.raw.preorder_with_tokens(),
      _p:  PhantomData,
    }
  }

  /// Find the tokens touching an absolute offset.
  ///
  /// # Panics
  ///
  /// Panics if the offset lies outside this node's inclusive bounds.
  pub fn token_at_offset(&self, offset: TextSize) -> TokenAtOffset<SyntaxToken<L>> {
    self.raw.token_at_offset(offset).map(SyntaxToken::from)
  }

  /// Look up tokens at a checked offset, preserving both sides of a boundary.
  ///
  /// # Errors
  ///
  /// Reports an offset outside the current node.
  pub fn try_token_at_offset(&self, offset: TextSize) -> Result<TokenAtOffset<SyntaxToken<L>>, RangeError> {
    self
      .raw
      .try_token_at_offset(offset)
      .map(|tokens| tokens.map_tokens(SyntaxToken::from))
  }

  /// Return the deepest element containing the range.
  ///
  /// # Panics
  ///
  /// Panics if the range extends beyond the current node.
  #[must_use]
  pub fn covering_element(&self, range: TextRange) -> SyntaxElement<L> {
    NodeOrToken::from(self.raw.covering_element(range))
  }

  /// Return the deepest element containing a checked range.
  ///
  /// # Errors
  ///
  /// Reports a range extending beyond the current node.
  pub fn try_covering_element(&self, range: TextRange) -> Result<SyntaxElement<L>, RangeError> {
    self.raw.try_covering_element(range).map(SyntaxElement::from)
  }

  /// Finds a [`SyntaxElement`] which intersects with a given `range`. If
  /// there are several intersecting elements, any one can be returned.
  ///
  /// Binary search selects the child before resolving empty boundaries and trivia.
  pub fn child_or_token_at_range(&self, range: TextRange) -> Option<SyntaxElement<L>> {
    self.raw.child_or_token_at_range(range).map(SyntaxElement::from)
  }

  /// Returns an independent copy of the subtree rooted at this node.
  ///
  /// The parent of the returned node will be `None`, the start offset will be
  /// zero, but, otherwise, it'll be equivalent to the source node.
  #[must_use]
  pub fn clone_subtree(&self) -> Self {
    Self::from(self.raw.clone_subtree())
  }
}

impl<L: Language> SyntaxToken<L> {
  checked_siblings!();

  /// Replace this token and return the reconstructed green root.
  ///
  /// # Panics
  ///
  /// Panics on a kind mismatch, attached trivia, or an unrepresentable result.
  #[must_use]
  pub fn replace_with(&self, new_token: GreenToken) -> GreenNode {
    self.raw.replace_with(new_token)
  }

  /// Replace an ordinary token while keeping the source tree intact.
  ///
  /// # Errors
  ///
  /// Rejects kind changes, attached trivia, and failed reconstruction.
  pub fn try_replace_with(&self, new_token: GreenToken) -> Result<GreenNode, GreenError> {
    self.raw.try_replace_with(new_token)
  }

  /// Language kind of the token.
  #[must_use]
  pub fn kind(&self) -> L::Kind {
    L::kind_from_raw(self.raw.kind())
  }

  /// Byte range of the text excluding attached trivia.
  #[must_use]
  pub fn text_range(&self) -> TextRange {
    self.raw.text_range()
  }

  /// Byte range including attached trivia.
  #[must_use]
  pub fn text_range_including_trivia(&self) -> TextRange {
    self.raw.text_range_including_trivia()
  }

  /// Position in the enclosing node, absent for attached trivia.
  #[must_use]
  pub fn index(&self) -> Option<usize> {
    self.raw.index()
  }

  /// Whether this token is attached to another token.
  #[must_use]
  pub fn is_trivia(&self) -> bool {
    self.raw.is_trivia()
  }

  /// Borrow just the text of the token.
  #[must_use]
  #[allow(
    clippy::single_call_fn,
    reason = "The serializer and language-specific AST clients need the exact token spelling without attached trivia."
  )]
  pub fn text(&self) -> &str {
    self.raw.text()
  }

  /// Collect the token text together with its leading and trailing trivia.
  #[must_use]
  pub fn text_including_trivia(&self) -> String {
    self.raw.text_including_trivia()
  }

  /// Trivia attached immediately before the token.
  pub fn leading_trivia(&self) -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator + use<L> {
    self.raw.leading_trivia().map(Self::from)
  }

  /// Trivia attached immediately after the token.
  pub fn trailing_trivia(&self) -> impl DoubleEndedIterator<Item = Self> + ExactSizeIterator + use<L> {
    self.raw.trailing_trivia().map(Self::from)
  }

  /// Borrow the underlying immutable token.
  #[must_use]
  pub fn green(&self) -> &GreenTokenData {
    self.raw.green()
  }

  /// Immediate enclosing node, skipping the owner token of any trivia.
  pub fn parent(&self) -> Option<SyntaxNode<L>> {
    self.raw.parent().map(SyntaxNode::from)
  }

  /// Node enclosing the token or the neighbors of a trivia token.
  pub fn owning_node(&self) -> Option<SyntaxNode<L>> {
    self.raw.owning_node().map(SyntaxNode::from)
  }

  /// Iterator over all the ancestors of this token excluding itself.
  #[deprecated = "use `SyntaxToken::parent_ancestors` instead"]
  pub fn ancestors(&self) -> impl Iterator<Item = SyntaxNode<L>> + use<L> {
    self.parent_ancestors()
  }

  /// Iterator over all the ancestors of this token excluding itself.
  pub fn parent_ancestors(&self) -> impl Iterator<Item = SyntaxNode<L>> + use<L> {
    self.raw.ancestors().map(SyntaxNode::from)
  }

  /// Root of the tree containing this token.
  #[must_use]
  pub fn tree_top(&self) -> SyntaxNode<L> {
    SyntaxNode::from(self.raw.tree_top())
  }

  element_queries!(
    /// Following child of the same parent.
    next_sibling_or_token,
    /// Preceding child of the same parent.
    prev_sibling_or_token,
  );

  /// Traverse adjacent children starting at this token.
  pub fn siblings_with_tokens(&self, direction: Direction) -> impl Iterator<Item = SyntaxElement<L>> + use<L> {
    self.raw.siblings_with_tokens(direction).map(SyntaxElement::from)
  }

  /// Next token in the tree (i.e, not necessary a sibling).
  pub fn next_token(&self) -> Option<Self> {
    self.raw.next_token().map(Self::from)
  }
  /// Previous token in the tree (i.e, not necessary a sibling).
  pub fn prev_token(&self) -> Option<Self> {
    self.raw.prev_token().map(Self::from)
  }

  /// Following token excluding attached trivia.
  pub fn next_non_trivia_token(&self) -> Option<Self> {
    self.raw.next_non_trivia_token().map(Self::from)
  }

  /// Preceding token excluding attached trivia.
  pub fn prev_non_trivia_token(&self) -> Option<Self> {
    self.raw.prev_non_trivia_token().map(Self::from)
  }

  /// All trivia between the preceding token and this one.
  pub fn trivia_before(&self) -> impl DoubleEndedIterator<Item = Self> + use<L> {
    self.raw.trivia_before().map(Self::from)
  }

  /// All trivia between this token and the next.
  pub fn trivia_after(&self) -> impl DoubleEndedIterator<Item = Self> + use<L> {
    self.raw.trivia_after().map(Self::from)
  }

  /// Visit the trivia before this ordinary token, including its neighbor's trailing pieces.
  ///
  /// # Errors
  ///
  /// Rejects an attached token and reports failed neighbor or trivia allocations.
  pub fn try_trivia_before(&self) -> Result<impl Iterator<Item = Result<Self, CursorError>> + use<L>, CursorError> {
    self.try_trivia(Direction::Prev)
  }

  /// Visit the trivia after this ordinary token, including its neighbor's leading pieces.
  ///
  /// # Errors
  ///
  /// Rejects an attached token and reports failed neighbor or trivia allocations.
  pub fn try_trivia_after(&self) -> Result<impl Iterator<Item = Result<Self, CursorError>> + use<L>, CursorError> {
    self.try_trivia(Direction::Next)
  }

  /// Preserve both the setup failure and individual cursor outcomes.
  fn try_trivia(&self, side: Direction) -> Result<impl Iterator<Item = Result<Self, CursorError>> + use<L>, CursorError> {
    Ok(self.raw.try_trivia(side)?.map(|piece| piece.map(Self::from)))
  }
}

impl<L: Language> SyntaxElement<L> {
  syntax_element_methods!(L::Kind, L);

  /// Move to an adjacent child slot without interpreting trivia as a child.
  fn try_adjacent(&self, direction: Direction) -> Result<Option<Self>, CursorError> {
    let Some(index) = self.index().and_then(|slot| cursor::adjacent(slot, direction)) else {
      return Ok(None);
    };
    let Some(parent) = self.parent() else { return Ok(None) };
    parent.try_element_at(index)
  }

  checked_siblings!();
}

/// Direct node children of a typed syntax node.
#[derive(Debug, Clone)]
pub struct SyntaxNodeChildren<L: Language> {
  /// Raw child nodes.
  raw: cursor::SyntaxNodeChildren,
  /// Language of the returned nodes.
  _p:  PhantomData<L>,
}

impl<L: Language> Iterator for SyntaxNodeChildren<L> {
  type Item = SyntaxNode<L>;
  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(SyntaxNode::from)
  }
}

/// Direct children including tokens.
#[derive(Debug, Clone)]
pub struct SyntaxElementChildren<L: Language> {
  /// Raw nodes and tokens.
  raw: cursor::SyntaxElementChildren,
  /// Language of the returned elements.
  _p:  PhantomData<L>,
}

impl<L: Language> Iterator for SyntaxElementChildren<L> {
  type Item = SyntaxElement<L>;
  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(NodeOrToken::from)
  }
}

/// Preorder traversal of typed nodes.
#[derive(Debug, Clone)]
pub struct Preorder<L: Language> {
  /// Underlying traversal over nodes.
  raw: cursor::Preorder,
  /// Language of the events.
  _p:  PhantomData<L>,
}

impl<L: Language> Preorder<L> {
  /// Skip the children of the node most recently entered.
  pub const fn skip_subtree(&mut self) {
    self.raw.skip_subtree();
  }
}

impl<L: Language> Iterator for Preorder<L> {
  type Item = WalkEvent<SyntaxNode<L>>;
  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|it| it.map(SyntaxNode::from))
  }
}

/// Preorder traversal including tokens.
#[derive(Debug, Clone)]
pub struct PreorderWithTokens<L: Language> {
  /// Underlying traversal over elements.
  raw: cursor::PreorderWithTokens,
  /// Language of the events.
  _p:  PhantomData<L>,
}

impl<L: Language> PreorderWithTokens<L> {
  /// Skip the children of the node most recently entered.
  pub const fn skip_subtree(&mut self) {
    self.raw.skip_subtree();
  }
}

impl<L: Language> Iterator for PreorderWithTokens<L> {
  type Item = WalkEvent<SyntaxElement<L>>;
  fn next(&mut self) -> Option<Self::Item> {
    self.raw.next().map(|it| it.map(SyntaxElement::from))
  }
}

impl<L: Language> From<cursor::SyntaxNode> for SyntaxNode<L> {
  fn from(raw: cursor::SyntaxNode) -> Self {
    Self {
      raw,
      _p: PhantomData,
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
      _p: PhantomData,
    }
  }
}

impl<L: Language> From<SyntaxToken<L>> for cursor::SyntaxToken {
  fn from(token: SyntaxToken<L>) -> Self {
    token.raw
  }
}

impl<L: Language> From<cursor::SyntaxElement> for SyntaxElement<L> {
  fn from(raw: cursor::SyntaxElement) -> Self {
    match raw {
      NodeOrToken::Node(it) => Self::Node(it.into()),
      NodeOrToken::Token(it) => Self::Token(it.into()),
    }
  }
}

impl<L: Language> From<SyntaxElement<L>> for cursor::SyntaxElement {
  fn from(element: SyntaxElement<L>) -> Self {
    match element {
      NodeOrToken::Node(it) => Self::Node(it.into()),
      NodeOrToken::Token(it) => Self::Token(it.into()),
    }
  }
}
