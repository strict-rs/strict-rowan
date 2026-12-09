//! Explicit-hash interning for small immutable green subtrees.

use std::hash::Hash as _;
use std::hash::Hasher as _;

use hashbrown::HashTable;
use hashbrown::hash_table::Entry;
use rustc_hash::FxHasher;

use crate::GreenNode;
use crate::GreenToken;
use crate::SyntaxKind;
use crate::internal::green::GreenElement;
use crate::internal::green::GreenError;

/// A green element paired with its explicit cacheability state.
#[derive(Debug, Clone)]
pub(super) struct CachedElement {
  /// `Some` stores the reusable subtree hash; `None` marks an intentionally uncached subtree.
  pub(super) hash:  Option<u64>,
  /// Immutable green element.
  pub(super) green: GreenElement,
}

/// A cached green node and the hash used by `HashTable`.
#[derive(Debug)]
struct CachedNode {
  /// Precomputed explicit subtree hash.
  hash:  u64,
  /// Interned green node.
  green: GreenNode,
}

/// A cached green token and the hash used by `HashTable`.
#[derive(Debug)]
struct CachedToken {
  /// Precomputed token hash.
  hash:  u64,
  /// Interned green token.
  green: GreenToken,
}

/// An interner for green tokens and nodes with at most three cacheable children.
#[derive(Debug, Default)]
pub struct NodeCache {
  /// Interned small nodes.
  nodes:  HashTable<CachedNode>,
  /// Interned tokens.
  tokens: HashTable<CachedToken>,
}

/// Hash a token kind and exact UTF-8 text.
#[allow(
  clippy::single_call_fn,
  reason = "This function computes the cache hash of a token."
)]
fn token_hash(kind: SyntaxKind, text: &str) -> u64 {
  let mut hasher = FxHasher::default();
  kind.hash(&mut hasher);
  text.hash(&mut hasher);
  hasher.finish()
}

/// Fold a node kind and child cache states into one explicit hash.
///
/// `Some(0)` remains cacheable; only `None` propagates uncacheability.
#[allow(
  clippy::single_call_fn,
  reason = "This function computes the cache hash of a node. A test calls it with chosen child hashes."
)]
pub(super) fn fold_node_hash(kind: SyntaxKind, child_hashes: impl IntoIterator<Item = Option<u64>>) -> Option<u64> {
  let mut hasher = FxHasher::default();
  kind.hash(&mut hasher);
  for child_hash in child_hashes {
    child_hash?.hash(&mut hasher);
  }
  Some(hasher.finish())
}

/// Compare a cached node boundary using child allocation identities.
#[allow(
  clippy::single_call_fn,
  reason = "This function checks whether a cached node has the requested kind and children. A test calls it directly."
)]
fn node_matches(cached: &CachedNode, kind: SyntaxKind, children: &[CachedElement]) -> bool {
  cached.green.kind() == kind
    && cached.green.children().len() == children.len()
    && cached
      .green
      .children()
      .zip(children)
      .all(|(left, right)| left.to_owned().ptr_eq(&right.green))
}

/// Resolve an interner entry without duplicating occupied/vacant ownership mechanics.
fn resolve_entry<Cached, Green>(
  entry: Entry<'_, Cached>,
  create: impl FnOnce() -> Result<Cached, GreenError>,
  select: impl Fn(&Cached) -> &Green,
) -> Result<Green, GreenError>
where
  Green: Clone,
{
  match entry {
    Entry::Occupied(cached) => Ok(select(cached.get()).clone()),
    Entry::Vacant(vacant) => Ok(select(vacant.insert(create()?).get()).clone()),
  }
}

/// Pair one successfully built green handle with a reusable explicit hash.
fn cacheable_element(hash: u64, green: impl Into<GreenElement>) -> CachedElement {
  CachedElement {
    hash:  Some(hash),
    green: green.into(),
  }
}

/// Pair one deliberately uncached green handle with explicit uncacheability.
fn uncacheable_element(green: impl Into<GreenElement>) -> CachedElement {
  CachedElement {
    hash:  None,
    green: green.into(),
  }
}

impl NodeCache {
  /// Intern a token and return its explicit cache state.
  pub(super) fn token(&mut self, kind: SyntaxKind, text: &str) -> Result<CachedElement, GreenError> {
    let hash = token_hash(kind, text);
    self.tokens.try_reserve(1, |cached| cached.hash)?;
    let entry = self.tokens.entry(
      hash,
      |cached| cached.green.kind() == kind && cached.green.text() == text,
      |cached| cached.hash,
    );
    let green = resolve_entry(
      entry,
      || {
        GreenToken::new(kind, text).map(|green| CachedToken {
          hash,
          green,
        })
      },
      |cached| &cached.green,
    )?;
    Ok(cacheable_element(hash, green))
  }

  /// Intern a small cacheable node or build an uncached node when policy requires it.
  pub(super) fn node(&mut self, kind: SyntaxKind, children: &[CachedElement]) -> Result<CachedElement, GreenError> {
    let green_children = || children.iter().map(|child| child.green.clone());
    if children.len() > 3 {
      return GreenNode::new(kind, green_children()).map(uncacheable_element);
    }

    let Some(hash) = fold_node_hash(kind, children.iter().map(|child| child.hash)) else {
      return GreenNode::new(kind, green_children()).map(uncacheable_element);
    };

    self.nodes.try_reserve(1, |cached| cached.hash)?;
    let entry = self
      .nodes
      .entry(hash, |cached| node_matches(cached, kind, children), |cached| cached.hash);
    let green = resolve_entry(
      entry,
      || {
        GreenNode::new(kind, green_children()).map(|green| CachedNode {
          hash,
          green,
        })
      },
      |cached| &cached.green,
    )?;
    Ok(cacheable_element(hash, green))
  }
}

#[cfg(test)]
mod tests {
  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native condition assertion or fixture failure.
    #[error(transparent)]
    Condition(#[from] ConditionFailure),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<crate::GreenError>),
    /// Native fingerprint assertion or fixture failure.
    #[error(transparent)]
    Fingerprint(#[from] ComparisonFailure<Option<u64>, Option<u64>>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<GreenToken>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<GreenNode>),
    /// Native hash assertion or fixture failure.
    #[error(transparent)]
    Hash(#[from] OptionFailure<u64>),
    /// Native shared token assertion or fixture failure.
    #[error(transparent)]
    SharedToken(#[from] PredicateFailure<(GreenToken, GreenToken)>),
    /// Native shared node assertion or fixture failure.
    #[error(transparent)]
    SharedNode(#[from] PredicateFailure<(GreenNode, GreenNode)>),
  }

  use std::slice;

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

  use super::CachedElement;
  use super::CachedNode;
  use super::NodeCache;
  use super::fold_node_hash;
  use super::node_matches;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::SyntaxKind;

  /// Intern one token through the production cache path.
  fn cached_token(cache: &mut NodeCache, kind: u16, text: &str) -> Result<CachedElement, ResultFailure<crate::GreenError>> {
    ensure_ok(cache.token(SyntaxKind(kind), text), "the cached token must allocate")
  }

  /// Extract a cached element's node handle.
  fn cached_node(element: CachedElement) -> Result<GreenNode, OptionFailure<GreenNode>> {
    ensure_some(element.green.into_node(), "the cache result must be a node")
  }

  /// Extract a cached element's token handle.
  fn cached_token_handle(element: CachedElement) -> Result<GreenToken, OptionFailure<GreenToken>> {
    ensure_some(element.green.into_token(), "the cache result must be a token")
  }

  #[test]
  fn token_cache_reuses_only_exact_kind_and_text() -> Result<(), TestError> {
    let mut cache = NodeCache::default();
    let first = cached_token(&mut cache, 1, "same")?;
    let matching = cached_token(&mut cache, 1, "same")?;
    let different_kind = cached_token(&mut cache, 2, "same")?;
    let different_text = cached_token(&mut cache, 1, "different")?;

    ensure_eq(first.hash, matching.hash, "matching tokens must retain the same explicit hash").map(drop)?;
    let first_handle = cached_token_handle(first)?;
    ensure_that(
      (first_handle.clone(), cached_token_handle(matching)?),
      "matching tokens must reuse one allocation",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_that(
      (first_handle.clone(), cached_token_handle(different_kind)?),
      "a different token kind must not reuse the allocation",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_that(
      (first_handle, cached_token_handle(different_text)?),
      "different token text must not reuse the allocation",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Build and then repeat one node shape with a shared cache.
  fn repeated_node(
    cache: &mut NodeCache,
    kind: u16,
    children: &[CachedElement],
  ) -> Result<(CachedElement, CachedElement), ResultFailure<crate::GreenError>> {
    let first = ensure_ok(cache.node(SyntaxKind(kind), children), "the first cached node must build")?;
    let second = ensure_ok(cache.node(SyntaxKind(kind), children), "the repeated cached node must build")?;
    Ok((first, second))
  }

  #[test]
  fn cache_interns_zero_through_three_children_and_propagates_uncacheability() -> Result<(), TestError> {
    let mut cache = NodeCache::default();
    let mut four = Vec::with_capacity(4);
    for text in ["a", "b", "c", "d"] {
      four.push(cached_token(&mut cache, 1, text)?);
    }

    for child_count in 0..=3 {
      let children = four.iter().take(child_count).cloned().collect::<Vec<_>>();
      let (first, second) = repeated_node(&mut cache, 3, &children)?;
      ensure_some(first.hash, "a node at the cache threshold must be cacheable").map(drop)?;
      ensure_that(
        (cached_node(first)?, cached_node(second)?),
        "equal nodes with at most three cacheable children must intern",
        |pair| pair.0.ptr_eq(&pair.1),
      )
      .map(drop)?;
    }

    let (large_first, large_second) = repeated_node(&mut cache, 4, &four)?;
    ensure_eq(large_first.hash, None, "a four-child node must be deliberately uncacheable").map(drop)?;
    let large_first_node = cached_node(large_first)?;
    ensure_that(
      (large_first_node.clone(), cached_node(large_second)?),
      "matching four-child nodes must bypass interning",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;

    let uncacheable_child = CachedElement {
      hash:  None,
      green: large_first_node.into(),
    };
    let (parent_first, parent_second) = repeated_node(&mut cache, 5, &[uncacheable_child])?;
    ensure_eq(parent_first.hash, None, "an uncacheable child must make its parent uncacheable").map(drop)?;
    ensure_that(
      (cached_node(parent_first)?, cached_node(parent_second)?),
      "parents of uncacheable children must bypass interning",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn explicit_hash_state_distinguishes_zero_from_uncacheable() -> Result<(), TestError> {
    ensure_some(
      fold_node_hash(SyntaxKind(7), [Some(0)]),
      "a legitimate zero child hash must remain cacheable",
    )
    .map(drop)?;
    ensure_eq(
      fold_node_hash(SyntaxKind(7), [None]),
      None,
      "only the explicit None state may propagate uncacheability",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn node_boundary_matching_requires_kind_arity_and_child_identity() -> Result<(), TestError> {
    let mut cache = NodeCache::default();
    let child = cached_token(&mut cache, 1, "child")?;
    let cached_green = cached_node(ensure_ok(
      cache.node(SyntaxKind(2), slice::from_ref(&child)),
      "the boundary node must allocate",
    )?)?;
    let cached = CachedNode {
      hash:  0,
      green: cached_green,
    };
    ensure(
      node_matches(&cached, SyntaxKind(2), slice::from_ref(&child)),
      "matching kind, arity, and interned child identity must match the node boundary",
    )
    .map(drop)?;
    ensure(
      !node_matches(&cached, SyntaxKind(3), slice::from_ref(&child)),
      "a different node kind must reject the cache candidate",
    )
    .map(drop)?;
    ensure(
      !node_matches(&cached, SyntaxKind(2), &[]),
      "a different child count must reject the cache candidate",
    )
    .map(drop)?;

    let separate_token = ensure_ok(
      GreenToken::new(SyntaxKind(1), "child"),
      "the structurally equal separate token must allocate",
    )?;
    let separate_child = CachedElement {
      hash:  child.hash,
      green: separate_token.into(),
    };
    ensure(
      !node_matches(&cached, SyntaxKind(2), &[separate_child]),
      "structural token equality without interned child identity must not match a cached parent",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn table_growth_retains_cached_allocations() -> Result<(), TestError> {
    let mut cache = NodeCache::default();
    let original = cached_token_handle(cached_token(&mut cache, 1, "stable")?)?;
    for index in 0..2_048 {
      let text = format!("token-{index}");
      let _entry = cached_token(&mut cache, 1, &text)?;
    }
    let repeated = cached_token_handle(cached_token(&mut cache, 1, "stable")?)?;
    ensure_that(
      (original, repeated),
      "constant-time stored hashes must preserve entries across table growth",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
