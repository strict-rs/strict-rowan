/// Collect parser events into a tree.
mod builder;
/// Enum views over nodes and tokens.
mod element;
/// Shared nodes and child offsets.
mod node;
mod node_cache;
mod release;
/// Token text and attached trivia.
mod token;

use std::collections::TryReserveError;

pub use self::builder::BuildError;
pub use self::builder::Checkpoint;
pub use self::builder::GreenNodeBuilder;
pub(super) use self::builder::checked_token_events;
pub use self::element::GreenElement;
pub use self::element::GreenElementRef;
pub use self::node::Children;
pub use self::node::GreenNode;
pub use self::node::GreenNodeData;
pub use self::node_cache::NodeCache;
pub use self::token::GreenToken;
pub use self::token::GreenTokenData;
use crate::TextSize;

/// `SyntaxKind` is a type tag for each token or node.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxKind(pub u16);

/// Errors validating the contents of a green tree.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GreenError {
  /// A replacement would change the selected element's kind.
  #[error("replacement kind {actual:?} does not match expected kind {expected:?}")]
  KindMismatch {
    /// Kind selected for replacement.
    expected: SyntaxKind,
    /// Kind supplied by the caller.
    actual:   SyntaxKind,
  },
  /// Attached trivia has no child slot in the containing node.
  #[error("replace trivia by replacing its owning token")]
  AttachedTrivia,
  /// A shared allocation could not be created.
  #[error("green-tree allocation failed")]
  AllocationFailed,
  /// A working list could not grow.
  #[error("working storage could not be reserved")]
  StorageReservationFailed(#[from] TryReserveError),
  /// A token or node interning table could not grow.
  #[error("node-cache storage could not be reserved")]
  CacheReservationFailed(#[from] hashbrown::TryReserveError),
  /// The token exceeds the source coordinate space.
  #[error("token text length {byte_len} does not fit in TextSize")]
  TokenTextTooLong {
    /// Byte length of the rejected string.
    byte_len: usize,
  },
  /// A child would put the end of this element outside the coordinate space.
  #[error("text length overflow while adding {next:?} to {accumulated:?}")]
  TextLengthOverflow {
    /// Length preceding the rejected child.
    accumulated: TextSize,
    /// Length of the rejected child.
    next:        TextSize,
  },
  /// Only plain tokens can serve as trivia.
  #[error("trivia at position {index} has trivia of its own")]
  NestedTrivia {
    /// Index across the leading and trailing trivia lists.
    index: usize,
  },
  /// A child edit exceeds the bounds of the existing node.
  #[error("child range {start}..{end} is invalid for {child_count} children")]
  InvalidChildRange {
    /// Inclusive start of the edit.
    start:       usize,
    /// Exclusive end of the edit.
    end:         usize,
    /// Existing child count.
    child_count: usize,
  },
}

#[cfg(test)]
mod tests {
  use std::borrow::Borrow as _;
  use std::collections::HashSet;
  use std::ops::Bound;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;

  use super::BuildError;
  use super::GreenElement;
  use super::GreenElementRef;
  use super::GreenError;
  use super::GreenNode;
  use super::GreenNodeBuilder;
  use super::GreenNodeData;
  use super::GreenToken;
  use super::GreenTokenData;
  use super::NodeCache;
  use super::SyntaxKind;
  use crate::NodeOrToken;
  use crate::TextRange;
  use crate::TextSize;
  use crate::cursor::SyntaxNode;

  /// Borrow through the public data types without cloning either handle.
  fn first_token(green: &GreenNodeData) -> Option<&GreenTokenData> {
    green.children().next()?.into_token()
  }

  /// Parse with a caller-owned cache.
  fn cached(cache: &mut NodeCache, trailing: &str) -> GreenNode {
    let mut builder = GreenNodeBuilder::with_cache(cache);
    builder.start_node(SyntaxKind(0));
    builder.token_with_trivia(SyntaxKind(1), "\u{3bb}", [(SyntaxKind(2), " ")], [(SyntaxKind(2), trailing)]);
    builder.finish_node();
    builder.finish()
  }

  #[test]
  fn cache_distinguishes_trivia_and_shares_borrowed_contents() -> Result<(), PredicateFailure<[GreenNode; 3]>> {
    let mut cache = NodeCache::default();
    let trees = [cached(&mut cache, " "), cached(&mut cache, " "), cached(&mut cache, "\n")];
    ensure_that(
      trees,
      "cache hits preserve identity and changed trivia selects different storage",
      |group| {
        let [first, same, changed] = group.each_ref();
        first.ptr_eq(same)
          && !first.ptr_eq(changed)
          && first.to_owned().ptr_eq(first)
          && first_token(first)
            .zip(first_token(same))
            .is_some_and(|(left, right)| left.to_owned().ptr_eq(&right.to_owned()))
          && first_token(first)
            .zip(first_token(changed))
            .is_some_and(|(left, right)| left != right)
          && first_token(&GreenNode::new(SyntaxKind(0), [NodeOrToken::Node(first.clone())])).is_none()
      },
    )
    .map(drop)
  }

  #[test]
  fn builder_rejects_invalid_frames_without_consuming_children() -> Result<(), PredicateFailure<GreenNode>> {
    let mut builder = GreenNodeBuilder::new();
    let before = builder.checkpoint();
    builder.start_node(SyntaxKind(0));
    builder.token(SyntaxKind(1), "x");
    builder.start_node(SyntaxKind(2));
    let rejected = builder.try_start_node_at(before, SyntaxKind(3));
    builder.finish_node();
    let after = builder.checkpoint();
    builder.finish_node();
    let invalid = builder.try_start_node_at(after, SyntaxKind(3));
    let close = builder.try_finish_node();
    ensure_that(
      builder.finish(),
      "rejected operations preserve the completed root and child order",
      |root| {
        rejected == Err(BuildError::StaleCheckpoint)
          && invalid
            == Err(BuildError::CheckpointOutOfBounds {
              index:       2,
              child_count: 1,
            })
          && close == Err(BuildError::NoOpenNode)
          && root.children().len() == 2
          && root.to_string() == "x"
      },
    )
    .map(drop)
  }

  /// A checked construction preserves the precise root or the protocol failure.
  type Root = Result<GreenNode, BuildError>;

  #[test]
  fn checked_finish_distinguishes_missing_open_and_token_roots() -> Result<(), ComparisonFailure<Root, Root>> {
    let mut builder = GreenNodeBuilder::new();
    builder.start_node(SyntaxKind(0));
    ensure_eq(
      builder.try_finish(),
      Err(BuildError::UnclosedNodes {
        count: 1
      }),
      "reject an open branch",
    )
    .map(drop)?;
    let mut leaf = GreenNodeBuilder::new();
    leaf.token(SyntaxKind(1), "root");
    ensure_eq(leaf.try_finish(), Err(BuildError::RootMustBeNode), "a token cannot be a tree root").map(drop)?;
    ensure_eq(
      GreenNodeBuilder::default().try_finish(),
      Err(BuildError::InvalidRootArity {
        count: 0
      }),
      "an empty builder has no root",
    )
    .map(drop)
  }

  #[test]
  fn borrowed_green_data_works_as_a_key_and_keeps_the_original_allocation() -> Result<(), PredicateFailure<GreenNode>> {
    let leaf = GreenToken::new(SyntaxKind(1), "x");
    let tokens = HashSet::from([leaf.clone()]);
    let root = GreenNode::new(SyntaxKind(0), [leaf.clone().into()]);
    let nodes = HashSet::from([root.clone()]);
    ensure_that(root, "borrowed keys must compare and hash like owned keys", |node| {
      let borrowed: &GreenNodeData = node.borrow();
      let token: &GreenTokenData = leaf.borrow();
      nodes.get(borrowed).is_some_and(|found| found.ptr_eq(&borrowed.to_owned()))
        && tokens.get(token).is_some_and(|found| found.ptr_eq(&token.to_owned()))
        && !tokens.contains::<GreenTokenData>(&GreenToken::new(SyntaxKind(1), "y"))
        && format!("{node:?}") == "GreenNode { kind: SyntaxKind(0), text_len: 1, n_children: 1 }"
        && format!("{leaf:?}") == "GreenToken { kind: SyntaxKind(1), text: \"x\", leading: [], trailing: [] }"
        && leaf.to_string() == "x"
    })
    .map(drop)
  }

  #[test]
  fn iterating_after_a_prefix_preserves_direction_and_exclusive_splice_bounds() -> Result<(), PredicateFailure<GreenNode>> {
    let tag = SyntaxKind(1);
    let leaves = ["a", "b", "c", "d"].map(|text| GreenElement::from(GreenToken::new(tag, text)));
    let parent = GreenNode::new(SyntaxKind(0), leaves);
    ensure_that(
      parent,
      "fold only the remaining slots and keep the excluded left boundary",
      |root| {
        let mut stream = root.children();
        let head = stream.nth(1);
        let append = |mut text: String, child: GreenElementRef<'_>| {
          text.push_str(&child.to_string());
          text
        };
        head.and_then(NodeOrToken::into_token).is_some_and(|token| token.text() == "b")
          && stream.clone().count() == 2
          && stream.clone().fold(String::new(), append) == "cd"
          && stream.rfold(String::new(), append) == "dc"
          && root.splice_children((Bound::Excluded(0), Bound::Unbounded), []).to_string() == "a"
          && root
            .try_splice_children((Bound::Excluded(usize::MAX), Bound::Unbounded), [])
            .is_err()
      },
    )
    .map(drop)
  }

  #[test]
  fn mixed_children_retain_offsets_and_sharing_through_immutable_edits() -> Result<(), PredicateFailure<GreenNode>> {
    let left = cached(&mut NodeCache::default(), " ");
    let right = GreenToken::new(SyntaxKind(3), "z");
    let children = [GreenElement::from(left.clone()), GreenElement::from(right.clone())];
    let original = GreenNode::new(SyntaxKind(8), children.clone());
    let inserted = original.insert_child(1, GreenToken::new(SyntaxKind(4), ",").into());
    let restored = inserted.remove_child(1);
    let replaced = inserted.replace_child(1, GreenToken::new(SyntaxKind(5), "!").into());
    ensure_that(original, "offsets include trivia and only the edited slot changes", |root| {
      let mut iter = root.children();
      let expected = [GreenElementRef::from(&left), GreenElementRef::from(&right)];
      root.to_string() == " \u{3bb} z"
        && inserted.to_string() == " \u{3bb} ,z"
        && replaced.to_string() == " \u{3bb} !z"
        && restored == *root
        && !restored.ptr_eq(root)
        && restored
          .children()
          .next()
          .and_then(NodeOrToken::into_node)
          .is_some_and(|node| node.to_owned().ptr_eq(&left))
        && replaced.child_at(2) == Some((5.into(), GreenElementRef::from(&right)))
        && replaced.child_at(3).is_none()
        && iter.size_hint() == (2, Some(2))
        && iter.next_back() == expected.last().copied()
        && iter.next() == expected.first().copied()
        && iter.next_back().is_none()
        && root.children().nth_back(1) == expected.first().copied()
        && root.children().eq(expected)
        && children
          .iter()
          .map(|element| (element.kind(), element.text_len()))
          .eq([(SyntaxKind(0), 4.into()), (SyntaxKind(3), 1.into())])
        && root
          .children()
          .map(|child| (child.kind(), child.text_len()))
          .eq([(SyntaxKind(0), 4.into()), (SyntaxKind(3), 1.into())])
    })
    .map(drop)
  }

  #[test]
  fn equivalent_shared_subtrees_compare_by_contents_across_allocations() -> Result<(), PredicateFailure<GreenNode>> {
    let shared = |spelling| {
      let leaf = GreenToken::new(SyntaxKind(1), spelling);
      let base = GreenNode::new(SyntaxKind(0), [GreenElement::from(leaf)]);
      (0..28).fold(base, |child, _| GreenNode::new(SyntaxKind(0), [child.clone().into(), child.into()]))
    };
    let equivalent = shared("a");
    let different = shared("b");
    ensure_that(
      shared("a"),
      "compare independent trees with repeated child pairs without expanding the entire text",
      |root| !root.ptr_eq(&equivalent) && *root == equivalent && *root != different,
    )
    .map(drop)
  }

  #[test]
  fn sharing_cannot_hide_text_width_overflow() -> Result<(), PredicateFailure<GreenNode>> {
    let tag = SyntaxKind(1);
    let mut tree = GreenNode::new(tag, [GreenElement::from(GreenToken::new(tag, "a"))]);
    for _ in 0..31 {
      tree = GreenNode::new(tag, [GreenElement::from(tree.clone()), GreenElement::from(tree)]);
    }
    let width = TextSize::from(2_147_483_648);
    ensure_that(tree, "a shared subtree contributes its full width at each occurrence", |root| {
      root.text_len() == width
        && GreenNode::try_new(tag, [GreenElement::from(root.clone()), GreenElement::from(root.clone())])
          == Err(GreenError::TextLengthOverflow {
            accumulated: width,
            next:        width,
          })
    })
    .map(drop)
  }

  #[test]
  fn a_long_token_retains_its_text_and_rejects_nested_trivia() -> Result<(), PredicateFailure<GreenToken>> {
    let tag = SyntaxKind(1);
    let spelling = "a_long_identifier_that_requires_shared_storage";
    let leaf = GreenToken::with_trivia(tag, spelling, vec![GreenToken::new(tag, " ")], Vec::new());
    ensure_that(leaf, "trivia must be a flat list of plain tokens", |owner| {
      owner.text() == spelling
        && GreenToken::try_with_trivia(tag, "x", Vec::new(), vec![owner.clone()])
          == Err(GreenError::NestedTrivia {
            index: 0
          })
    })
    .map(drop)
  }

  #[test]
  fn checked_replacement_requires_a_slot_and_shares_untouched_siblings() -> Result<(), PredicateFailure<GreenNode>> {
    let child = cached(&mut NodeCache::default(), "\n");
    let root = GreenNode::new(SyntaxKind(3), [child.clone().into(), child.clone().into()]);
    ensure_that(root, "an invalid slot is observable without changing the source tree", |original| {
      let leaf = GreenElement::from(GreenToken::new(SyntaxKind(1), "x"));
      let changed = original.replace_child(0, leaf.clone());
      original.try_replace_child(0, leaf.clone()) == Ok(changed.clone())
        && changed.to_string() == "x \u{3bb}\n"
        && changed
          .children()
          .last()
          .and_then(NodeOrToken::into_node)
          .is_some_and(|last| last.to_owned().ptr_eq(&child))
        && original.try_replace_child(2, leaf.clone())
          == Err(GreenError::InvalidChildRange {
            start:       2,
            end:         3,
            child_count: 2,
          })
        && original.replace_child(2, leaf) == *original
        && original.to_string() == " \u{3bb}\n \u{3bb}\n"
    })
    .map(drop)
  }

  #[test]
  fn splice_checks_bounds_before_rebuilding_a_shared_node() -> Result<(), PredicateFailure<GreenNode>> {
    let original = cached(&mut NodeCache::default(), "\n");
    ensure_that(
      original,
      "check both inclusive and empty ranges without changing the original",
      |root| {
        let replacement = GreenToken::new(SyntaxKind(1), "z");
        let leaf = GreenElement::from(replacement);
        root
          .try_splice_children(..=0, [leaf.clone()])
          .is_ok_and(|node| node.to_string() == "z")
          && root
            .try_splice_children(1..1, [leaf])
            .is_ok_and(|node| node.to_string() == " \u{3bb}\nz")
          && root.try_splice_children(0..2, [])
            == Err(GreenError::InvalidChildRange {
              start:       0,
              end:         2,
              child_count: 1,
            })
          && root.to_string() == " \u{3bb}\n"
      },
    )
    .map(drop)
  }

  #[test]
  fn assert_send_sync() {
    fn f<T: Send + Sync>() {}
    f::<GreenNode>();
    f::<GreenToken>();
    f::<GreenElement>();
  }

  /// Byte sizes of node, token, and element handles.
  type Sizes = [usize; 3];

  #[test]
  fn test_size_of() -> Result<(), ComparisonFailure<Sizes, Sizes>> {
    ensure_eq(
      [size_of::<GreenNode>(), size_of::<GreenToken>(), size_of::<GreenElement>()],
      [size_of::<usize>(), size_of::<usize>(), size_of::<[usize; 2]>()],
      "keep shared handles one word and tagged elements two words wide",
    )
    .map(drop)
  }

  #[test]
  fn covering_element_skips_zero_width() -> Result<(), PredicateFailure<SyntaxNode>> {
    let mut builder = GreenNodeBuilder::new();
    let root = SyntaxKind(0);
    builder.start_node(root);
    let node = SyntaxKind(1);
    builder.start_node(node);
    let ident = SyntaxKind(2);
    builder.token(ident, "x");
    let empty = SyntaxKind(3);
    builder.start_node(empty);
    builder.finish_node();
    builder.finish_node();
    let marker = SyntaxKind(4);
    builder.token(marker, "");
    let ws = SyntaxKind(5);
    builder.token_with_trivia(ident, "", [(ws, " ")], [(ws, "  ")]);
    builder.token(ident, "z");
    builder.finish_node();
    let tree = SyntaxNode::new_root(builder.finish());

    ensure_that(
      tree,
      "prefer a meaningful empty node and nonempty trivia at adjacent boundaries",
      |source| {
        source.covering_element(TextRange::empty(1.into())).kind() == empty
          && source
            .covering_element(TextRange::empty(2.into()))
            .into_token()
            .is_some_and(|token| token.kind() == ws && token.text() == " " && token.index().is_none())
      },
    )
    .map(drop)
  }
}
