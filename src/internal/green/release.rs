//! Releasing uniquely owned green subtrees without recursion or working storage.
//!
//! Dropping a node that holds the last handle to a child would otherwise drop that child inside
//! the parent's drop, one stack frame per tree level. The functions here instead move every
//! uniquely owned descendant into a chain that runs through the first child of each node, and free
//! that chain one node at a time. The nodes being freed hold the chain, so nothing is allocated.
//!
//! A node that another handle shares is left alone. When its last handle is dropped later, that
//! drop releases it the same way. A node can be shared inside one tree only while the count of
//! elements stays representable, which bounds how deeply such drops can nest.

use std::mem;

use crate::internal::green::GreenChild;
use crate::internal::green::GreenNode;

/// Free every subtree that only the children of a dying node keep alive.
#[allow(
  clippy::single_call_fn,
  reason = "The Drop implementation of GreenNode calls this with the children of a node that no other handle can reach."
)]
pub(super) fn release_children(children: &mut [GreenChild]) {
  for place in children {
    while let Some(successor) = release_head(place) {
      *place = successor;
    }
  }
}

/// Prepare the node at `place` to be freed, and return the child record that replaces it.
///
/// Every uniquely owned child after the first is moved into the chain behind the node. The first
/// child is the next link of that chain, so it is returned. Returns `None` when `place` holds a
/// token, a shared node or a node without children, which are all freed without deep recursion.
#[allow(
  clippy::single_call_fn,
  reason = "This function handles one node of the chain that release_children frees."
)]
fn release_head(place: &mut GreenChild) -> Option<GreenChild> {
  let GreenChild::Node {
    ref mut node, ..
  } = *place
  else {
    return None;
  };
  node
    .with_unique_children(|children| {
      let (successor, others) = children.split_first_mut()?;
      for slot in others {
        while let Some(detached) = detach(slot) {
          splice(successor, detached);
        }
      }
      Some(successor.clone())
    })
    .flatten()
}

/// Take a uniquely owned node that has children out of `slot`, leaving its first child there.
#[allow(
  clippy::single_call_fn,
  reason = "This function removes one child from its parent before splice adds it to the chain."
)]
fn detach(slot: &mut GreenChild) -> Option<GreenNode> {
  let GreenChild::Node {
    ref node, ..
  } = *slot
  else {
    return None;
  };
  if !node.is_unique() {
    return None;
  }
  let first = node.child_records().first()?.clone();
  let detached = node.clone();
  *slot = first;
  Some(detached)
}

/// Put `detached` in front of `successor`, and make the old successor its first child.
#[allow(
  clippy::single_call_fn,
  reason = "This function adds one detached child to the chain behind the node that is being freed."
)]
fn splice(successor: &mut GreenChild, mut detached: GreenNode) {
  let rel_offset = successor.rel_offset();
  detached
    .with_unique_children(|children| {
      for first in children.iter_mut().take(1) {
        mem::swap(first, successor);
      }
    })
    .unwrap_or_default();
  *successor = GreenChild::Node {
    rel_offset,
    node: detached,
  };
}

#[cfg(test)]
mod tests {
  /// Whether each observed node was the only handle to its allocation.
  type Uniqueness = Vec<bool>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native handle-count mismatch.
    #[error(transparent)]
    Uniqueness(#[from] ComparisonFailure<Uniqueness, Uniqueness>),
    /// Native node mismatch.
    #[error(transparent)]
    Node(#[from] ComparisonFailure<GreenNode, GreenNode>),
    /// Native text mismatch.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
  }

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;

  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;

  /// Construct a token fixture through the public fallible constructor.
  fn token(text: &str) -> Result<GreenElement, ResultFailure<GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(1), text), "the token fixture must allocate").map(GreenElement::from)
  }

  /// Construct a node fixture through the public fallible constructor.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(GreenNode::new(SyntaxKind(kind), children), "the node fixture must allocate")
  }

  /// Build a small subtree that is shared with the test through a second handle.
  fn observed(text: &str) -> Result<GreenNode, ResultFailure<GreenError>> {
    let inner = node(3, [token(text)?])?;
    node(2, [token("(")?, GreenElement::from(inner), token(")")?])
  }

  /// Wrap `inner` in `levels` single-child nodes.
  fn wrapped(inner: GreenNode, levels: usize) -> Result<GreenNode, ResultFailure<GreenError>> {
    let mut current = inner;
    for _ in 0..levels {
      current = node(4, [GreenElement::from(current)])?;
    }
    Ok(current)
  }

  /// Report whether each observed node is the only handle to its allocation.
  fn uniqueness(nodes: &[&GreenNode]) -> Uniqueness {
    nodes.iter().map(|shared| shared.is_unique()).collect()
  }

  #[test]
  fn dropping_a_deeply_nested_tree_releases_the_subtree_at_its_bottom() -> Result<(), TestError> {
    let bottom = observed("x")?;
    let tree = wrapped(bottom.clone(), 200_000)?;
    ensure_eq(
      uniqueness(&[&bottom]),
      vec![false],
      "the tree must hold a second handle to its bottom subtree",
    )
    .map(drop)?;
    drop(tree);
    ensure_eq(
      uniqueness(&[&bottom]),
      vec![true],
      "dropping the tree must release its handle to the bottom subtree",
    )
    .map(drop)?;
    ensure_eq(bottom, observed("x")?, "the bottom subtree must be unchanged")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn dropping_a_tree_releases_shared_children_in_every_position() -> Result<(), TestError> {
    let first = observed("a")?;
    let middle = observed("b")?;
    let nested = observed("c")?;
    let last = observed("d")?;
    let chain = wrapped(nested.clone(), 40)?;
    let comb = node(5, [
      token("t")?,
      GreenElement::from(wrapped(node(6, iter::empty())?, 3)?),
      GreenElement::from(chain),
      GreenElement::from(node(7, [
        GreenElement::from(middle.clone()),
        GreenElement::from(wrapped(observed("e")?, 5)?),
      ])?),
    ])?;
    let tree = node(0, [
      GreenElement::from(first.clone()),
      GreenElement::from(comb.clone()),
      GreenElement::from(comb),
      GreenElement::from(node(6, iter::empty())?),
      GreenElement::from(last.clone()),
    ])?;
    let shared = [&first, &middle, &nested, &last];
    ensure_eq(
      tree.to_string(),
      "(a)t(c)(b)(e)t(c)(b)(e)(d)".to_owned(),
      "the fixture must hold the expected text",
    )
    .map(drop)?;
    ensure_eq(
      uniqueness(&shared),
      vec![false, false, false, false],
      "the tree must hold a second handle to every observed subtree",
    )
    .map(drop)?;
    drop(tree);
    ensure_eq(
      uniqueness(&shared),
      vec![true, true, true, true],
      "dropping the tree must release its handle to every observed subtree",
    )
    .map(drop)?;
    ensure_eq(first, observed("a")?, "a shared first child must be unchanged").map(drop)?;
    ensure_eq(middle, observed("b")?, "a shared child of a uniquely owned node must be unchanged").map(drop)?;
    ensure_eq(nested, observed("c")?, "a shared subtree below a chain must be unchanged").map(drop)?;
    ensure_eq(last, observed("d")?, "a shared last child must be unchanged")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn dropping_one_owner_of_a_shared_tree_leaves_the_other_owner_intact() -> Result<(), TestError> {
    let kept = wrapped(observed("x")?, 50)?;
    let other_owner = node(0, [GreenElement::from(kept.clone()), token("y")?])?;
    drop(other_owner);
    ensure_eq(
      uniqueness(&[&kept]),
      vec![true],
      "dropping the other owner must release its handle to the shared tree",
    )
    .map(drop)?;
    ensure_eq(kept.to_string(), "(x)".to_owned(), "the shared tree must keep its text").map(drop)?;
    ensure_eq(kept, wrapped(observed("x")?, 50)?, "the shared tree must keep its structure")
      .map(drop)
      .map_err(TestError::from)
  }
}
