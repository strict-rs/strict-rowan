//! Intern immutable tokens and small nodes by previously computed child hashes.

use std::hash::Hash as _;
use std::hash::Hasher as _;

use hashbrown::HashTable;
use hashbrown::hash_table::Entry;
use rustc_hash::FxHasher;

use crate::GreenElement;
use crate::GreenElementRef;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::SyntaxKind;

/// One cache entry. Rehashing reads the stored key without traversing a subtree.
#[derive(Debug)]
struct Cached<T> {
  /// Hash used to select the table bucket.
  hash:  u64,
  /// Shared immutable element.
  value: T,
}

/// Complete a cache lookup without inserting a partially constructed element.
fn intern<T: Clone>(
  entry: Entry<'_, Cached<T>>,
  hash: u64,
  build: impl FnOnce() -> Result<T, GreenError>,
) -> Result<(Option<u64>, T), GreenError> {
  let stored = match entry {
    Entry::Occupied(existing) => existing,
    Entry::Vacant(slot) => slot.insert(Cached {
      hash,
      value: build()?,
    }),
  };
  Ok((Some(hash), stored.get().value.clone()))
}

/// The builder can intern a node only when every child was interned.
pub(super) type Child = (Option<u64>, GreenElement);

/// Reuse green allocations across trees built with the same cache.
#[derive(Default, Debug)]
pub struct NodeCache {
  /// Nodes whose children all have known identities.
  nodes:  HashTable<Cached<GreenNode>>,
  /// Tokens including their attached trivia.
  tokens: HashTable<Cached<GreenToken>>,
}

/// Compare both the child variant and the allocation that backs it.
#[allow(
  clippy::single_call_fn,
  reason = "This comparison distinguishes shared allocations from structurally equal children on cache hits."
)]
fn same_child(left: GreenElementRef<'_>, right: &GreenElement) -> bool {
  match (left, right.as_deref()) {
    (NodeOrToken::Node(node), NodeOrToken::Node(other)) => node.identity() == other.identity(),
    (NodeOrToken::Token(token), NodeOrToken::Token(other)) => token.identity() == other.identity(),
    (NodeOrToken::Node(_), NodeOrToken::Token(_)) | (NodeOrToken::Token(_), NodeOrToken::Node(_)) => false,
  }
}

/// Limit interning to small nodes. A hash of zero is a valid key.
#[allow(
  clippy::single_call_fn,
  reason = "The cache key policy decides which complete frames are eligible for interning."
)]
fn node_hash(kind: SyntaxKind, children: &[Child]) -> Option<u64> {
  if children.len() > 3 {
    return None;
  }
  let mut hasher = FxHasher::default();
  kind.hash(&mut hasher);
  for &(hash, _) in children {
    hash?.hash(&mut hasher);
  }
  Some(hasher.finish())
}

impl NodeCache {
  /// Borrow the open frame until a complete node is available.
  pub(super) fn node(&mut self, kind: SyntaxKind, inputs: &[Child]) -> Result<(Option<u64>, GreenNode), GreenError> {
    let build = || GreenNode::try_new(kind, inputs.iter().map(|child| child.1.clone()));
    let Some(hash) = node_hash(kind, inputs) else {
      return Ok((None, build()?));
    };
    self.nodes.try_reserve(1, |cached| cached.hash)?;
    let entry = self.nodes.entry(
      hash,
      |cached| {
        let node = &cached.value;
        node.kind() == kind
          && node.children().len() == inputs.len()
          && node.children().zip(inputs).all(|(child, other)| same_child(child, &other.1))
      },
      |cached| cached.hash,
    );
    intern(entry, hash, build)
  }

  /// Intern a token without attached trivia.
  pub(crate) fn token(&mut self, kind: SyntaxKind, text: &str) -> Result<(Option<u64>, GreenToken), GreenError> {
    self.intern_token(kind, text, Vec::new(), Vec::new())
  }

  /// Intern trivia before its owner so equivalent lists reuse their leaves.
  pub(crate) fn token_with_trivia<'a, 'b>(
    &mut self,
    kind: SyntaxKind,
    text: &str,
    leading: impl IntoIterator<Item = (SyntaxKind, &'a str)>,
    trailing: impl IntoIterator<Item = (SyntaxKind, &'b str)>,
  ) -> Result<(Option<u64>, GreenToken), GreenError> {
    let before = self.trivia(leading)?;
    let after = self.trivia(trailing)?;
    self.intern_token(kind, text, before, after)
  }

  /// Reuse plain token storage in each trivia list.
  fn trivia<'a>(&mut self, pieces: impl IntoIterator<Item = (SyntaxKind, &'a str)>) -> Result<Vec<GreenToken>, GreenError> {
    let input = pieces.into_iter();
    let mut trivia = Vec::new();
    trivia.try_reserve(input.size_hint().0)?;
    for (kind, text) in input {
      trivia.try_reserve(1)?;
      trivia.push(self.token(kind, text)?.1);
    }
    Ok(trivia)
  }

  /// Match the exact text, kind, and both trivia lists before sharing a token.
  fn intern_token(
    &mut self,
    kind: SyntaxKind,
    text: &str,
    leading: Vec<GreenToken>,
    trailing: Vec<GreenToken>,
  ) -> Result<(Option<u64>, GreenToken), GreenError> {
    let mut hasher = FxHasher::default();
    (kind, text, &leading, &trailing).hash(&mut hasher);
    let hash = hasher.finish();
    self.tokens.try_reserve(1, |cached| cached.hash)?;
    let entry = self.tokens.entry(
      hash,
      |cached| {
        let token = &cached.value;
        token.kind() == kind && token.text() == text && token.leading_trivia() == leading && token.trailing_trivia() == trailing
      },
      |cached| cached.hash,
    );
    intern(entry, hash, || GreenToken::try_with_trivia(kind, text, leading, trailing))
  }
}

#[cfg(test)]
mod tests {
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::NodeCache;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;

  /// Keep allocation failures distinct from incorrect interning.
  #[derive(Debug, thiserror::Error)]
  enum Failure {
    /// A cache input or parent could not be built.
    #[error(transparent)]
    Green(#[from] GreenError),
    /// Equal child hashes selected the wrong shared allocation.
    #[error(transparent)]
    Intern(#[from] PredicateFailure<[GreenNode; 4]>),
  }

  #[test]
  fn equal_child_hashes_require_matching_variants_and_identities() -> Result<(), Failure> {
    let mut cache = NodeCache::default();
    let tag = SyntaxKind(1);
    let first = GreenToken::try_new(tag, "a")?;
    let second = GreenToken::try_new(tag, "b")?;
    let child = GreenNode::try_new(tag, [first.clone().into()])?;
    let colliding = Some(7);
    let (_, original) = cache.node(tag, &[(colliding, first.clone().into())])?;
    let (_, other) = cache.node(tag, &[(colliding, second.into())])?;
    let (_, branch) = cache.node(tag, &[(colliding, child.into())])?;
    let (_, repeated) = cache.node(tag, &[(colliding, first.into())])?;
    ensure_that(
      [original, other, branch, repeated],
      "only the same child may reuse the first cache entry",
      |roots| {
        let [leaf, different, nested, same] = roots.each_ref();
        leaf.ptr_eq(same)
          && !leaf.ptr_eq(different)
          && !leaf.ptr_eq(nested)
          && different.to_string() == "b"
          && nested.children().next().is_some_and(|entry| entry.as_node().is_some())
      },
    )
    .map(drop)
    .map_err(Failure::from)
  }
}
