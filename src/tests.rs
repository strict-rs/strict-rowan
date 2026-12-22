//! End-to-end contracts shared by the typed API, AST wrappers, and editor.

use std::collections::HashSet;

use strict_test_support::ComparisonFailure;
use strict_test_support::OptionFailure;
use strict_test_support::PredicateFailure;
use strict_test_support::ensure_eq;
use strict_test_support::ensure_some;
use strict_test_support::ensure_that;

use crate::Direction;
use crate::EditError;
use crate::EditorElementId;
use crate::GreenElement;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenNodeBuilder;
use crate::GreenToken;
use crate::Language;
use crate::NodeOrToken;
use crate::SyntaxEditor;
use crate::SyntaxKind;
use crate::TextRange;
use crate::WalkEvent;
use crate::ast::AstNode;
use crate::ast::AstPtr;
use crate::ast::SyntaxNodePtr;
use crate::ast::support;
use crate::cursor;
use crate::strict;
use crate::strict::TraversalError;

/// Identify parser tags directly to compare typed and raw cursor results.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
struct Lang;

impl Language for Lang {
  type Kind = SyntaxKind;

  fn kind_from_raw(raw: SyntaxKind) -> Self::Kind {
    raw
  }

  fn kind_to_raw(kind: Self::Kind) -> SyntaxKind {
    kind
  }
}

/// A branch in the example language.
type Node = crate::SyntaxNode<Lang>;
/// An ordinary or attached token.
type Token = crate::SyntaxToken<Lang>;
/// Either child variant.
type Element = crate::SyntaxElement<Lang>;
/// A full set of selected node cursors.
type Nodes = Vec<Node>;
/// Source-ordered token cursors.
type Tokens = Vec<Token>;
/// Source-ordered child slots.
type Elements = Vec<Element>;

/// Outcomes preserve the original typed cursors and the failed operation.
#[derive(Debug, thiserror::Error)]
enum Failure {
  /// A checked cursor failed during navigation.
  #[error(transparent)]
  Cursor(#[from] crate::CursorError),
  /// A valid traversal request was rejected.
  #[error(transparent)]
  Walk(#[from] TraversalError),
  /// A requested node was missing.
  #[error(transparent)]
  Node(#[from] OptionFailure<Node>),
  /// A requested leaf was missing.
  #[error(transparent)]
  Token(#[from] OptionFailure<Token>),
  /// A cursor had the wrong position or neighbors.
  #[error(transparent)]
  Position(#[from] PredicateFailure<Node>),
  /// The leaf's trivia or navigation changed.
  #[error(transparent)]
  Leaf(#[from] PredicateFailure<Token>),
  /// An AST pointer changed its identity or target.
  #[error(transparent)]
  Pointer(#[from] PredicateFailure<AstPtr<Branch>>),
  /// An expected cast failed.
  #[error(transparent)]
  Cast(#[from] OptionFailure<Branch>),
  /// Branch order differed.
  #[error(transparent)]
  Nodes(#[from] ComparisonFailure<Nodes, Nodes>),
  /// Token order differed.
  #[error(transparent)]
  Tokens(#[from] ComparisonFailure<Tokens, Tokens>),
  /// Element order differed.
  #[error(transparent)]
  Elements(#[from] ComparisonFailure<Elements, Elements>),
  /// Text changed.
  #[error(transparent)]
  Text(#[from] ComparisonFailure<String, String>),
  /// A checked edit failed.
  #[error(transparent)]
  Edit(#[from] EditError),
  /// A range query rejected a byte position.
  #[error(transparent)]
  Range(#[from] crate::RangeError),
  /// A completed edit returned incorrect metadata.
  #[error(transparent)]
  Editor(#[from] Box<PredicateFailure<SyntaxEditor<Lang>>>),
  /// A typed clone failed.
  #[error(transparent)]
  Ast(#[from] crate::AstError),
}

/// Branches share this kind while the root and punctuation use separate tags.
const BRANCH: SyntaxKind = SyntaxKind(1);
/// Leaf inside a branch.
const NAME: SyntaxKind = SyntaxKind(2);
/// Direct root separator.
const COMMA: SyntaxKind = SyntaxKind(3);

/// Native byte counts can exceed the source coordinate space on wide hosts.
#[cfg(target_pointer_width = "64")]
type Width = Result<crate::TextSize, GreenError>;

#[test]
#[cfg(target_pointer_width = "64")]
fn token_length_retains_the_rejected_native_byte_count() -> Result<(), ComparisonFailure<Width, Width>> {
  let limit = usize::from(crate::TextSize::from(u32::MAX));
  ensure_eq(
    crate::text_size_from_usize(limit),
    Ok(u32::MAX.into()),
    "the largest text offset fits",
  )
  .map(drop)?;
  let byte_len = limit.saturating_add(1);
  ensure_eq(
    crate::text_size_from_usize(byte_len),
    Err(GreenError::TokenTextTooLong {
      byte_len,
    }),
    "preserve the first oversized count",
  )
  .map(drop)
}

/// Two branches separated by punctuation, with trivia on each side of the first name.
fn tree() -> Node {
  let mut builder = GreenNodeBuilder::new();
  let space = SyntaxKind(4);
  builder.start_node(SyntaxKind(0));
  builder.start_node(BRANCH);
  builder.token_with_trivia(NAME, "a", [(space, " ")], [(space, "\n")]);
  builder.finish_node();
  builder.token(COMMA, ",");
  builder.start_node(BRANCH);
  builder.token(NAME, "b");
  builder.finish_node();
  builder.finish_node();
  Node::new_root(builder.finish())
}

/// Typed wrapper for the branches only.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Branch(Node);

impl AstNode for Branch {
  type Language = Lang;

  fn can_cast(kind: SyntaxKind) -> bool {
    kind == BRANCH
  }

  fn cast(node: Node) -> Option<Self> {
    Self::can_cast(node.kind()).then_some(Self(node))
  }

  fn syntax(&self) -> &Node {
    &self.0
  }
}

#[test]
fn ast_support_casts_and_resolves_only_direct_matching_kinds() -> Result<(), Failure> {
  let root = tree();
  let branch = ensure_some(support::child::<Branch>(&root), "find the first direct branch")?;
  let last = ensure_some(root.last_child(), "expected a second branch")?;
  let branches = support::children::<Branch>(&root).map(|wrapper| wrapper.0).collect::<Nodes>();
  ensure_eq(
    branches,
    vec![branch.0.clone(), last.clone()],
    "skip punctuation in the AST iterator",
  )
  .map(drop)?;
  let pointer = AstPtr::new(&branch);
  let sibling = ensure_some(Branch::cast(last.clone()), "the sibling must be a second branch")?;
  let other = AstPtr::new(&sibling);
  let raw = SyntaxNodePtr::new(&branch.0);
  let clone = branch.try_clone_subtree()?;
  let copy = branch.clone_subtree();
  ensure_that(
    pointer,
    "resolve typed and untyped locations without accepting another kind",
    |typed| {
      let mut set = HashSet::new();
      let inserted = set.insert(typed.clone());
      typed != &other
        && support::child::<Branch>(&last).is_none()
        && inserted
        && set.contains(typed)
        && typed.syntax_node_ptr() == raw
        && SyntaxNodePtr::from(typed.clone()) == raw
        && raw.kind() == BRANCH
        && raw.text_range() == branch.0.text_range()
        && raw.cast::<Branch>() == Some(typed.clone())
        && typed.clone().cast::<Branch>() == Some(typed.clone())
        && SyntaxNodePtr::new(&root).cast::<Branch>().is_none()
        && typed.to_node(&root) == branch
        && raw.to_node(&root) == branch.0
        && typed.try_to_node(&last).is_none()
        && typed.resolve_equivalent(&root, branch.0.green()) == Ok(Some(branch.clone()))
        && clone.syntax().parent().is_none()
        && clone == copy
        && clone.syntax().green() == branch.syntax().green()
        && support::token(&root, NAME).is_none()
        && support::token(&root, COMMA).is_some_and(|token| token.text() == ",")
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn siblings_distinguish_node_order_from_all_child_slots() -> Result<(), Failure> {
  let root = tree();
  let first = ensure_some(root.first_child(), "expected the first branch")?;
  let last = ensure_some(root.last_child(), "expected the final branch")?;
  let comma = ensure_some(support::token(&root, COMMA), "expected the separator")?;
  let slots: Elements = vec![first.clone().into(), comma.clone().into(), last.clone().into()];
  ensure_eq(
    first.siblings_with_tokens(Direction::Next).collect::<Elements>(),
    slots.clone(),
    "include the separator",
  )
  .map(drop)?;
  ensure_eq(
    last.siblings(Direction::Prev).collect::<Nodes>(),
    vec![last.clone(), first.clone()],
    "skip the separator",
  )
  .map(drop)?;
  ensure_eq(
    comma.siblings_with_tokens(Direction::Prev).collect::<Elements>(),
    vec![Element::from(comma.clone()), Element::from(first.clone())],
    "start at a token",
  )
  .map(drop)?;
  ensure_that(
    root,
    "navigate from the edges and preserve both raw and typed element identities",
    |parent| {
      let raw = cursor::SyntaxElement::from(Element::from(comma.clone()));
      let round_trip = Element::from(raw);
      first.next_sibling() == Some(last.clone())
        && last.prev_sibling() == Some(first.clone())
        && first.prev_sibling().is_none()
        && last.next_sibling().is_none()
        && first.next_sibling_or_token() == last.prev_sibling_or_token()
        && comma.prev_sibling_or_token() == parent.first_child_or_token()
        && comma.next_sibling_or_token() == parent.last_child_or_token()
        && round_trip.as_token() == Some(&comma)
        && round_trip.index() == Some(1)
        && round_trip.parent().as_ref() == Some(parent)
        && round_trip.tree_top() == *parent
        && first.tree_top() == *parent
        && comma.tree_top() == *parent
        && first.ancestors().eq([first.clone(), parent.clone()])
        && comma.parent_ancestors().eq([parent.clone()])
        && parent.children_with_tokens().eq(slots.clone())
        && parent.descendants().count() == 3
        && parent.descendants_with_tokens().count() == 6
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

/// The leading branch and its name have the same full extent but different text ranges.
fn leading_name() -> Result<(Node, Node, Token), Failure> {
  let root = tree();
  let branch = ensure_some(root.first_child(), "the source has a leading branch")?;
  let owner = ensure_some(branch.first_non_trivia_token(), "the branch contains a name")?;
  Ok((root, branch, owner))
}

/// The first branch's outer trivia and the separator immediately following it.
fn name_boundaries(root: &Node, branch: &Node) -> Result<(Token, Token, Token), Failure> {
  let leading = ensure_some(branch.first_token(), "expected leading whitespace")?;
  let trailing = ensure_some(branch.last_token(), "expected trailing whitespace")?;
  let comma = ensure_some(support::token(root, COMMA), "expected punctuation")?;
  Ok((leading, trailing, comma))
}

#[test]
fn checked_pointers_distinguish_a_missing_location_from_an_invalid_root() -> Result<(), Failure> {
  let (root, branch, _) = leading_name()?;
  let wrapper = Branch(branch.clone());
  let typed = AstPtr::new(&wrapper);
  let location = typed.syntax_node_ptr();
  let other = Node::try_new_root(GreenNode::new(NAME, []))?;
  let same_span = Node::try_new_root(GreenNode::new(NAME, [GreenToken::new(NAME, "abc").into()]))?;
  ensure_that(
    root,
    "both pointer families require absolute coordinates and a matching kind",
    |source| {
      location.resolve(source) == Ok(Some(branch.clone()))
        && typed.resolve(source) == Ok(Some(wrapper.clone()))
        && typed.resolve(&branch) == Err(crate::ResolveError::RootHasParent)
        && location.resolve(&other) == Ok(None)
        && typed.resolve(&other) == Ok(None)
        && location.resolve(&same_span) == Ok(None)
        && AstPtr::new(&Branch(source.clone())).cast::<Branch>().is_none()
        && Branch(source.clone()).try_clone_subtree()
          == Err(crate::AstError::CloneCastRejected {
            kind: source.kind()
          })
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn checked_children_and_siblings_retain_their_distinct_slot_rules() -> Result<(), Failure> {
  let (root, first, _) = leading_name()?;
  let last = ensure_some(first.try_next_sibling()?, "a second branch follows the comma")?;
  let comma = ensure_some(support::token(&root, COMMA), "expected punctuation")?;
  let middle = Element::from(comma.clone());
  ensure_eq(
    root.try_children().collect::<Result<Nodes, _>>()?,
    vec![first.clone(), last.clone()],
    "skip the comma for nodes",
  )
  .map(drop)?;
  ensure_eq(
    root
      .try_children_with_tokens()
      .by_kind(|kind| kind == COMMA)
      .collect::<Result<Elements, _>>()?,
    vec![middle.clone()],
    "select punctuation alone",
  )
  .map(drop)?;
  ensure_eq(
    last.try_siblings(Direction::Prev).collect::<Result<Nodes, _>>()?,
    vec![last.clone(), first.clone()],
    "walk back across token slots",
  )
  .map(drop)?;
  ensure_eq(
    comma
      .try_siblings_with_tokens(Direction::Next)
      .collect::<Result<Elements, _>>()?,
    vec![middle.clone(), last.clone().into()],
    "include the starting leaf",
  )
  .map(drop)?;
  ensure_that(root, "retain the selected neighbor, including absence at either edge", |parent| {
    parent.first_child_by_kind(|kind| kind == BRANCH) == Ok(Some(first.clone()))
      && parent.first_child_by_kind(|kind| kind == COMMA) == Ok(None)
      && parent.try_last_child_or_token() == Ok(Some(last.clone().into()))
      && parent.try_next_sibling() == Ok(None)
      && first.try_prev_sibling() == Ok(None)
      && first.try_next_sibling_or_token() == Ok(Some(middle.clone()))
      && last.try_prev_sibling_or_token() == Ok(Some(middle.clone()))
      && comma.try_prev_sibling_or_token() == Ok(Some(first.clone().into()))
      && comma.try_next_sibling_or_token() == Ok(Some(last.clone().into()))
      && middle.try_next_sibling_or_token() == Ok(Some(last.clone().into()))
      && middle.try_prev_sibling_or_token() == Ok(Some(first.clone().into()))
      && parent.try_child_or_token_at_range(comma.text_range()) == Ok(Some(middle.clone()))
      && parent.green().children().map(strict::kind).eq([BRANCH, COMMA, BRANCH])
  })
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn checked_trivia_starts_at_ordinary_tokens_and_preserves_boundaries() -> Result<(), Failure> {
  let (root, branch, owner) = leading_name()?;
  let (leading, trailing, comma) = name_boundaries(&root, &branch)?;
  ensure_eq(
    owner.try_trivia_before()?.collect::<Result<Tokens, _>>()?,
    vec![leading.clone()],
    "start of the file",
  )
  .map(drop)?;
  ensure_eq(
    owner.try_trivia_after()?.collect::<Result<Tokens, _>>()?,
    vec![trailing.clone()],
    "trailing line break",
  )
  .map(drop)?;
  ensure_eq(
    comma.try_trivia_before()?.collect::<Result<Tokens, _>>()?,
    vec![trailing.clone()],
    "look back into the preceding branch",
  )
  .map(drop)?;
  let boundary = root.try_token_at_offset(3.into())?.map_tokens(|token| token.kind());
  ensure_that(
    owner,
    "reject trivia as a starting leaf and retain both sides of the offset",
    |token| {
      matches!(leading.try_trivia_before(), Err(crate::CursorError::AttachedTrivia))
        && matches!(trailing.try_trivia_after(), Err(crate::CursorError::AttachedTrivia))
        && leading.try_next_sibling_or_token() == Ok(None)
        && token.try_prev_sibling_or_token() == Ok(None)
        && boundary.clone().left_biased() == Some(trailing.kind())
        && boundary.clone().right_biased() == Some(COMMA)
        && root.token_at_offset(3.into()).map(|leaf| leaf.kind()).eq(boundary.clone())
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn checked_preorder_rejects_invalid_skips_without_losing_the_next_event() -> Result<(), Failure> {
  let (root, first, _) = leading_name()?;
  let mut nodes = root.try_preorder();
  let inactive = nodes.skip_subtree();
  let entered = nodes.next().transpose()?;
  nodes.skip_subtree()?;
  let repeated = nodes.skip_subtree();
  let left = nodes.next().transpose()?;
  let after_leave = nodes.skip_subtree();
  let mut mixed = root.try_preorder_with_tokens();
  let opening = mixed.next().transpose()?;
  let branch = mixed.next().transpose()?;
  mixed.skip_subtree()?;
  let closing = mixed.next().transpose()?;
  let comma = mixed.next().transpose()?;
  let leaf = mixed.skip_subtree();
  let after = mixed.next().transpose()?;
  let finished = mixed.collect::<Result<Vec<_>, _>>()?;
  ensure_that(
    root,
    "a valid skip emits leave and invalid requests keep the traversal intact",
    |source| {
      inactive == Err(TraversalError::NoNodeSubtree)
        && repeated == Err(TraversalError::SkipAlreadyRequested)
        && after_leave == inactive
        && matches!(entered, Some(WalkEvent::Enter(ref node)) if node == source)
        && matches!(left, Some(WalkEvent::Leave(ref node)) if node == source)
        && nodes.next().is_none()
        && nodes.skip_subtree() == inactive
        && matches!(opening, Some(WalkEvent::Enter(NodeOrToken::Node(ref node))) if node == source)
        && matches!(branch, Some(WalkEvent::Enter(NodeOrToken::Node(ref node))) if node == &first)
        && matches!(closing, Some(WalkEvent::Leave(NodeOrToken::Node(ref node))) if node == &first)
        && matches!(comma, Some(WalkEvent::Enter(ref element)) if element.kind() == COMMA)
        && leaf == inactive
        && matches!(after, Some(WalkEvent::Leave(ref element)) if element.kind() == COMMA)
        && matches!(finished.first(), Some(WalkEvent::Enter(element)) if element.kind() == BRANCH)
        && matches!(finished.last(), Some(WalkEvent::Leave(element)) if element.as_node() == Some(source))
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn node_and_leaf_views_preserve_their_own_trivia_and_ancestor_rules() -> Result<(), Failure> {
  let (root, branch, owner) = leading_name()?;
  let space = ensure_some(owner.prev_token(), "leading space precedes the name")?;
  let newline = ensure_some(owner.next_token(), "trailing newline follows the name")?;
  let leaf = Element::from(owner.clone());
  let node = Element::from(branch.clone());
  let trivia = Element::from(space.clone());
  let raw = cursor::SyntaxElement::from(node.clone());
  let ordinary = cursor::SyntaxToken::from(owner);
  let positions = HashSet::from([raw.clone(), ordinary.into()]);
  ensure_that(root, "the parent includes outer trivia while the name excludes it", |source| {
    let visible = TextRange::new(1.into(), 2.into());
    let complete = TextRange::up_to(3.into());
    node.text_range() == complete
      && leaf.text_range() == visible
      && node.text_range_without_outer_trivia() == visible
      && leaf.text_range_without_outer_trivia() == visible
      && node.text_range_including_trivia() == complete
      && leaf.text_range_including_trivia() == complete
      && trivia.is_trivia()
      && !leaf.is_trivia()
      && !node.is_trivia()
      && node.index() == Some(0)
      && trivia.index().is_none()
      && node.parent().as_ref() == Some(source)
      && node.tree_top() == *source
      && leaf.ancestors().eq(node.ancestors())
      && node.ancestors().eq([branch.clone(), source.clone()])
      && node.trivia_before().eq([space.clone()])
      && leaf.trivia_after().eq([newline.clone()])
      && raw.first_token().map(Token::from) == Some(space.clone())
      && raw.last_token().map(Token::from) == Some(newline.clone())
      && positions.contains(&cursor::SyntaxElement::from(leaf.clone()))
      && positions.len() == 2
      && node.to_string() == " a\n"
      && leaf.to_string() == " a\n"
      && format!("{:?}", branch.text()) == "\" a\\n\""
  })
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn empty_nodes_have_no_offset_token_and_do_not_capture_neighboring_leaves() -> Result<(), Failure> {
  let empty = Node::new_root(GreenNode::new(BRANCH, []));
  let at_start = empty.token_at_offset(0.into());
  ensure_that(empty, "an empty root covers its own empty range and has no leaves", |root| {
    at_start.len() == 0
      && at_start.clone().left_biased().is_none()
      && at_start.clone().right_biased().is_none()
      && root.covering_element(root.text_range()).as_node() == Some(root)
      && root.text_range_without_outer_trivia() == root.text_range()
      && root.first_child().is_none()
      && root.try_last_child_or_token() == Ok(None)
      && root.try_next_sibling_or_token() == Ok(None)
      && root.last_child_or_token().is_none()
      && root.first_token().is_none()
      && root.last_token().is_none()
      && root.text_without_outer_trivia().is_empty()
  })
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn typed_debug_output_keeps_utf8_intact_and_separates_both_trivia_lists() -> Result<(), Failure> {
  let spelling = "12345678901234567890\u{754c}tail";
  let mut builder = GreenNodeBuilder::new();
  let space = SyntaxKind(4);
  builder.start_node(BRANCH);
  builder.token_with_trivia(NAME, spelling, [(space, " "), (space, ""), (space, "\t")], [
    (space, "\n"),
    (space, " "),
  ]);
  builder.token(COMMA, ",");
  builder.finish_node();
  let root = Node::new_root(builder.finish());
  let leaf = ensure_some(root.first_non_trivia_token(), "expected the long name")?;
  let rendered = format!("{root:#?}");
  ensure_eq(
    rendered,
    concat!(
      "SyntaxKind(1)@0..32\n",
      "  SyntaxKind(2)@2..29 \"12345678901234567890\u{754c} ...\" [SyntaxKind(4)(\" \"), SyntaxKind(4)(\"\\t\")] [SyntaxKind(4)(\"\\n\"), \
       SyntaxKind(4)(\" \")]\n",
      "  SyntaxKind(3)@31..32 \",\"\n",
    )
    .to_owned(),
    "the preview ends on the first complete character and skips empty trivia",
  )
  .map(drop)?;
  ensure_eq(leaf.to_string(), format!(" \t{spelling}\n "), "display retains all source bytes")
    .map(drop)
    .map_err(Failure::from)
}

#[test]
fn typed_trivia_queries_preserve_byte_ranges_and_attachment() -> Result<(), Failure> {
  let (root, first, owner) = leading_name()?;
  let (leading, trailing, comma) = name_boundaries(&root, &first)?;
  ensure_eq(
    owner.leading_trivia().collect::<Tokens>(),
    vec![leading.clone()],
    "preserve the leading list",
  )
  .map(drop)?;
  ensure_eq(
    owner.trailing_trivia().collect::<Tokens>(),
    vec![trailing.clone()],
    "preserve the trailing list",
  )
  .map(drop)?;
  let boundary = 3.into();
  let tokens = root.try_token_at_offset(boundary)?;
  ensure_eq(
    tokens.collect::<Tokens>(),
    vec![trailing.clone(), comma.clone()],
    "both leaves touch the boundary",
  )
  .map(drop)?;
  ensure_that(
    owner,
    "trivia is distinct from slots and contiguous with the owning token",
    |token| {
      let touching = root.token_at_offset(boundary);
      let range = TextRange::new(1.into(), 2.into());
      touching.len() == 2
        && touching.clone().left_biased() == Some(trailing.clone())
        && touching.right_biased() == Some(comma.clone())
        && token.text_range() == range
        && token.text_range_including_trivia() == first.text_range()
        && first.text_range_without_outer_trivia() == range
        && first.text_without_outer_trivia() == "a"
        && token.text_including_trivia() == " a\n"
        && token.green().text() == "a"
        && root.covering_element(range).as_token() == Some(token)
        && root.try_covering_element(range) == Ok(token.clone().into())
        && leading.index().is_none()
        && leading.is_trivia()
        && leading.owning_node() == Some(root.clone())
        && token.owning_node() == Some(first.clone())
        && !token.is_trivia()
        && token.prev_token() == Some(leading.clone())
        && token.next_token() == Some(trailing.clone())
        && token.prev_non_trivia_token().is_none()
        && token.next_non_trivia_token() == Some(comma.clone())
        && first.last_non_trivia_token().as_ref() == Some(token)
        && first.next_non_trivia_token() == Some(comma.clone())
        && first.prev_non_trivia_token().is_none()
        && first.trivia_before().eq(token.trivia_before())
        && first.trivia_after().eq(token.trivia_after())
        && root.last_non_trivia_token() == root.last_token()
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn typed_replacement_preserves_the_original_and_rejects_kind_changes() -> Result<(), Failure> {
  let root = tree();
  let last = ensure_some(root.last_child(), "expected a replaceable branch")?;
  let token = ensure_some(last.last_token(), "expected a replaceable name")?;
  let edited = token.replace_with(GreenToken::new(NAME, "changed"));
  let replacement = GreenNode::new(BRANCH, [GreenElement::from(GreenToken::new(NAME, "changed"))]);
  ensure_that(
    root,
    "replace one occurrence while preserving its ancestors and the original tree",
    |source| {
      edited == last.replace_with(replacement.clone())
        && edited.to_string() == " a\n,changed"
        && source.text() == " a\n,b"
        && last.clone_subtree().text_range() == TextRange::up_to(1.into())
        && token.try_replace_with(GreenToken::new(COMMA, ","))
          == Err(GreenError::KindMismatch {
            expected: NAME,
            actual:   COMMA,
          })
        && source.try_replace_with(replacement.clone())
          == Err(GreenError::KindMismatch {
            expected: SyntaxKind(0),
            actual:   BRANCH,
          })
    },
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn typed_editor_rebases_a_detached_branch_and_retains_its_leaf() -> Result<(), Failure> {
  let root = tree();
  let last = ensure_some(root.last_child(), "expected the final branch")?;
  let token = ensure_some(last.last_token(), "expected a leaf")?;
  let mut editor = SyntaxEditor::new(&root)?;
  let branch_id = editor.node_id(&last)?;
  let token_id = editor.token_id(&token)?;
  let branch = EditorElementId::Node(branch_id.clone());
  let leaf = EditorElementId::Token(token_id.clone());
  let imported = editor.import_green(GreenElement::from(token.green().to_owned()))?;
  let detached = editor.detach(&branch)?;
  let inspected = ensure_that(
    editor,
    "detach the branch as an independent component without changing the imported leaf",
    |state| {
      detached
        && state.parent(&branch) == Ok(None)
        && state.index(&branch) == Ok(None)
        && state.parent(&leaf) == Ok(Some(branch_id.clone()))
        && state.children(&branch_id) == Ok(vec![leaf.clone()])
        && state.text_range(&leaf) == Ok(TextRange::up_to(1.into()))
        && state.token_text(&token_id) == Ok("b")
        && state.kind(&leaf) == Ok(NAME)
        && state.text_len(&branch) == Ok(1.into())
        && state.parent(&imported) == Ok(None)
        && imported != leaf
    },
  )
  .map_err(Box::new)?;
  ensure_eq(
    inspected.into_syntax(&branch_id)?.to_string(),
    "b".to_owned(),
    "complete a detached component",
  )
  .map(drop)
  .map_err(Failure::from)
}

#[test]
fn preorder_skips_one_branch_without_losing_its_sibling() -> Result<(), Failure> {
  let root = tree();
  let mut nodes = root.preorder();
  let entered = nodes.next();
  nodes.skip_subtree();
  let mut elements = root.preorder_with_tokens();
  let first = elements.next();
  let second = elements.next();
  elements.skip_subtree();
  ensure_that(
    root,
    "skipping after enter must leave the same node and continue in source order",
    |source| {
      matches!(entered, Some(WalkEvent::Enter(ref node)) if node == source)
        && matches!(nodes.next(), Some(WalkEvent::Leave(node)) if node == *source)
        && nodes.next().is_none()
        && matches!(first, Some(WalkEvent::Enter(NodeOrToken::Node(ref node))) if node == source)
        && matches!(second, Some(WalkEvent::Enter(ref element)) if element.kind() == BRANCH)
        && matches!(elements.next(), Some(WalkEvent::Leave(element)) if element.kind() == BRANCH)
        && matches!(elements.next(), Some(WalkEvent::Enter(element)) if element.kind() == COMMA)
    },
  )
  .map(drop)
  .map_err(Failure::from)
}
