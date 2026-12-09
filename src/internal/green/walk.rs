//! Preorder traversal of a green tree without recursion or working storage.

use crate::NodeOrToken;
use crate::internal::green::GreenChild;
use crate::internal::green::GreenElementRef;
use crate::internal::green::GreenNode;
use crate::internal::green::GreenToken;
use crate::internal::green::SyntaxKind;

/// Number of tree levels whose position a walk keeps in itself.
///
/// Below these levels a walk finds each element from the element counts stored in the nodes, which
/// costs one descent per element.
const INLINE_LEVELS: usize = 64;

/// One element reached by a walk.
#[derive(Debug, Clone, Copy)]
pub(in crate::internal) struct Visit<'tree> {
  /// Element at this position.
  pub(in crate::internal) element: GreenElementRef<'tree>,
  /// Number of nodes between the element and the start of the walk, counting the starting node.
  pub(in crate::internal) depth:   usize,
}

/// Preorder walk over a node and everything below it.
#[derive(Debug, Clone)]
pub(in crate::internal) struct Walk<'tree> {
  /// Starting node, until it has been yielded.
  root:  Option<&'tree GreenNode>,
  /// Unvisited children of each open node, from the starting node downward.
  open:  [&'tree [GreenChild]; INLINE_LEVELS],
  /// Number of entries of `open` in use.
  depth: usize,
  /// Subtree below the inline levels, with the index of its next element.
  deep:  Option<(&'tree GreenNode, usize)>,
}

/// What two elements at the same position must share for their trees to be equal.
#[derive(PartialEq, Eq)]
enum Shape<'tree> {
  /// A node, with its kind and its number of direct children.
  Node(SyntaxKind, usize),
  /// A token, compared by kind and text.
  Token(&'tree GreenToken),
}

/// Reduce a visited element to what a structural comparison needs.
fn shape<'tree>(visit: &Visit<'tree>) -> Shape<'tree> {
  match visit.element {
    NodeOrToken::Node(node) => Shape::Node(node.kind(), node.children().len()),
    NodeOrToken::Token(token) => Shape::Token(token),
  }
}

/// Compare two subtrees element by element in preorder.
///
/// A preorder sequence that records each node's number of children describes exactly one tree, so
/// equal sequences mean equal trees.
#[allow(
  clippy::single_call_fn,
  reason = "GreenNode::structurally_eq calls this after it has compared the two headers."
)]
pub(super) fn same_structure(left: &GreenNode, right: &GreenNode) -> bool {
  Walk::new(left)
    .map(|visit| shape(&visit))
    .eq(Walk::new(right).map(|visit| shape(&visit)))
}

/// Where a preorder index leads among the children of one node.
enum Step<'tree> {
  /// The index names this child.
  Found(GreenElementRef<'tree>),
  /// The index names an element below this child node, at the given index below it.
  Inside(&'tree GreenNode, usize),
}

/// Follow `index` through the children of `node`, skipping each child that ends before it.
///
/// Returns `None` when `index` is past the last element below `node`.
#[allow(
  clippy::single_call_fn,
  reason = "This function reads the stored element counts of the children of one node."
)]
fn step(node: &GreenNode, index: usize) -> Option<Step<'_>> {
  let mut remaining = index;
  for child in node.child_records() {
    let element = child.as_ref();
    let Some(below) = remaining.checked_sub(1) else {
      return Some(Step::Found(element));
    };
    let inner = match element {
      NodeOrToken::Token(_) => {
        remaining = below;
        continue;
      }
      NodeOrToken::Node(inner) => inner,
    };
    let Some(after) = below.checked_sub(inner.descendants()) else {
      return Some(Step::Inside(inner, below));
    };
    remaining = after;
  }
  None
}

/// Find the element at `index` in the preorder of everything below `subtree`.
///
/// The depth of the returned visit counts from `subtree`. Returns `None` when `index` is past the
/// last element.
#[allow(
  clippy::single_call_fn,
  reason = "This function repeats the descent one level at a time. A test calls it directly."
)]
fn locate(subtree: &GreenNode, index: usize) -> Option<Visit<'_>> {
  let mut node = subtree;
  let mut remaining = index;
  let mut depth = 1_usize;
  loop {
    match step(node, remaining)? {
      Step::Found(element) => {
        return Some(Visit {
          element,
          depth,
        });
      }
      Step::Inside(inner, below) => {
        node = inner;
        remaining = below;
        depth = depth.saturating_add(1);
      }
    }
  }
}

impl<'tree> Walk<'tree> {
  /// Start a walk at `root`.
  pub(in crate::internal) const fn new(root: &'tree GreenNode) -> Self {
    Self {
      root:  Some(root),
      open:  [&[]; INLINE_LEVELS],
      depth: 0,
      deep:  None,
    }
  }

  /// Start reading the children of `node`.
  fn enter(&mut self, node: &'tree GreenNode) {
    match self.open.get_mut(self.depth) {
      Some(level) => {
        *level = node.child_records();
        self.depth = self.depth.saturating_add(1);
      }
      None => self.deep = Some((node, 0)),
    }
  }

  /// Yield the next element of the subtree below the inline levels, when one is being walked.
  fn next_deep(&mut self) -> Option<Visit<'tree>> {
    let (subtree, index) = self.deep?;
    let found = locate(subtree, index);
    self.deep = found.is_some().then_some((subtree, index.saturating_add(1)));
    found.map(|visit| Visit {
      element: visit.element,
      depth:   INLINE_LEVELS.saturating_add(visit.depth),
    })
  }
}

impl<'tree> Iterator for Walk<'tree> {
  type Item = Visit<'tree>;

  fn next(&mut self) -> Option<Self::Item> {
    if let Some(root) = self.root.take() {
      self.enter(root);
      return Some(Visit {
        element: NodeOrToken::Node(root),
        depth:   0,
      });
    }
    loop {
      if let Some(visit) = self.next_deep() {
        return Some(visit);
      }
      let level = self.depth.checked_sub(1)?;
      let unvisited = self.open.get_mut(level)?;
      let current: &'tree [GreenChild] = unvisited;
      let Some((child, rest)) = current.split_first() else {
        self.depth = level;
        continue;
      };
      *unvisited = rest;
      let visit = Visit {
        element: child.as_ref(),
        depth:   self.depth,
      };
      if let NodeOrToken::Node(node) = visit.element {
        self.enter(node);
      }
      return Some(visit);
    }
  }
}

#[cfg(test)]
mod tests {
  /// Depth and kind of every visited element, in walk order.
  type Trace = Vec<(usize, SyntaxKind)>;
  /// Depth and kind of one located element, or `None` past the end.
  type Located = Option<(usize, SyntaxKind)>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native walk trace mismatch.
    #[error(transparent)]
    Trace(#[from] ComparisonFailure<Trace, Trace>),
    /// Native located element mismatch.
    #[error(transparent)]
    Located(#[from] ComparisonFailure<Located, Located>),
    /// Native structural comparison mismatch.
    #[error(transparent)]
    Structure(#[from] ComparisonFailure<bool, bool>),
  }

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;

  use super::INLINE_LEVELS;
  use super::Walk;
  use super::locate;
  use super::same_structure;
  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;

  /// Construct a token fixture through the public fallible constructor.
  fn token(kind: u16, text: &str) -> Result<GreenElement, ResultFailure<GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(kind), text), "the token fixture must allocate").map(GreenElement::from)
  }

  /// Construct a node fixture through the public fallible constructor.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(GreenNode::new(SyntaxKind(kind), children), "the node fixture must allocate")
  }

  /// Build a branch with a token on each side of a nested node, ending in `last_text`.
  fn branch(last_text: &str) -> Result<GreenNode, ResultFailure<GreenError>> {
    let nested = node(8, [token(1, "b")?, token(1, "c")?])?;
    node(9, [token(1, "a")?, GreenElement::from(nested), token(1, last_text)?])
  }

  /// Wrap `inner` in `levels` single-child nodes.
  fn wrapped(inner: GreenNode, levels: usize) -> Result<GreenNode, ResultFailure<GreenError>> {
    let mut current = inner;
    for _ in 0..levels {
      current = node(4, [GreenElement::from(current)])?;
    }
    Ok(current)
  }

  /// Record the depth and kind of every element a walk visits.
  fn trace(root: &GreenNode) -> Trace {
    Walk::new(root).map(|visit| (visit.depth, visit.element.kind())).collect()
  }

  #[test]
  fn walk_visits_every_element_in_preorder_with_its_depth() -> Result<(), TestError> {
    let empty = node(3, iter::empty())?;
    let root = node(0, [
      token(1, "a")?,
      GreenElement::from(empty.clone()),
      GreenElement::from(branch("d")?),
      GreenElement::from(empty),
    ])?;
    ensure_eq(
      trace(&root),
      vec![
        (0, SyntaxKind(0)),
        (1, SyntaxKind(1)),
        (1, SyntaxKind(3)),
        (1, SyntaxKind(9)),
        (2, SyntaxKind(1)),
        (2, SyntaxKind(8)),
        (3, SyntaxKind(1)),
        (3, SyntaxKind(1)),
        (2, SyntaxKind(1)),
        (1, SyntaxKind(3)),
      ],
      "a walk must visit nodes before their children, including nodes without text",
    )
    .map(drop)?;
    ensure_eq(
      trace(&node(7, iter::empty())?),
      vec![(0, SyntaxKind(7))],
      "a node without children must be the only element of its walk",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn walk_continues_below_the_inline_levels() -> Result<(), TestError> {
    let levels = INLINE_LEVELS.saturating_add(6);
    let root = wrapped(branch("d")?, levels)?;
    let expected = (0..levels)
      .map(|depth| (depth, SyntaxKind(4)))
      .chain([
        (levels, SyntaxKind(9)),
        (levels.saturating_add(1), SyntaxKind(1)),
        (levels.saturating_add(1), SyntaxKind(8)),
        (levels.saturating_add(2), SyntaxKind(1)),
        (levels.saturating_add(2), SyntaxKind(1)),
        (levels.saturating_add(1), SyntaxKind(1)),
      ])
      .collect::<Trace>();
    ensure_eq(
      trace(&root),
      expected,
      "a walk must keep preorder and depth below the levels it tracks in itself",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn elements_are_located_by_preorder_index_until_the_end() -> Result<(), TestError> {
    let root = node(0, [GreenElement::from(branch("d")?), token(2, "e")?])?;
    let located = |index: usize| locate(&root, index).map(|visit| (visit.depth, visit.element.kind()));
    ensure_eq(located(0), Some((1, SyntaxKind(9))), "index zero must be the first child").map(drop)?;
    ensure_eq(
      located(3),
      Some((3, SyntaxKind(1))),
      "an index inside a nested node must descend into it",
    )
    .map(drop)?;
    ensure_eq(
      located(5),
      Some((2, SyntaxKind(1))),
      "an index after a nested node must skip everything below that node",
    )
    .map(drop)?;
    ensure_eq(located(6), Some((1, SyntaxKind(2))), "the last index must be the last element").map(drop)?;
    ensure_eq(located(7), None, "an index past the last element must find nothing")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn structure_is_compared_inside_and_below_the_inline_levels() -> Result<(), TestError> {
    let levels = INLINE_LEVELS.saturating_add(6);
    let shallow = branch("d")?;
    ensure_eq(
      same_structure(&shallow, &branch("d")?),
      true,
      "separately built equal trees must have the same structure",
    )
    .map(drop)?;
    ensure_eq(
      same_structure(&shallow, &branch("e")?),
      false,
      "a different token text must be a different structure",
    )
    .map(drop)?;
    ensure_eq(
      same_structure(
        &shallow,
        &node(9, [token(1, "a")?, token(1, "b")?, token(1, "c")?, token(1, "d")?])?,
      ),
      false,
      "the same tokens under different nodes must be a different structure",
    )
    .map(drop)?;

    let deep = wrapped(branch("d")?, levels)?;
    ensure_eq(
      same_structure(&deep, &wrapped(branch("d")?, levels)?),
      true,
      "separately built equal deep trees must have the same structure",
    )
    .map(drop)?;
    ensure_eq(
      same_structure(&deep, &wrapped(branch("e")?, levels)?),
      false,
      "a difference below the inline levels must be found",
    )
    .map(drop)?;
    ensure_eq(
      same_structure(&deep, &wrapped(branch("d")?, levels.saturating_add(1))?),
      false,
      "one more level of nesting must be a different structure",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
