//! Frame-scoped checkpoints for parsers that propagate construction failures.

use super::Identity;
use crate::BuildError;
use crate::GreenNode;
use crate::NodeCache;
use crate::SyntaxKind;
use crate::green::checked_token_events;

/// A reusable position in one particular open branch of one builder.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Checkpoint {
  /// Identifies the originating parse even before a branch is opened.
  owner:    Identity,
  /// A fresh identity for each branch distinguishes reused numeric positions.
  frame:    Option<Identity>,
  /// Position in the shared completed-child stack.
  position: crate::Checkpoint,
}

/// Parser-facing builder that reports every rejected event before changing the branch stack.
#[derive(Debug)]
pub struct GreenNodeBuilder<'cache> {
  /// Identity of this parse, independent of cache reuse.
  owner: Identity,
  /// Single implementation of branch state, token interning, and node assembly.
  inner: crate::GreenNodeBuilder<'cache>,
}

impl GreenNodeBuilder<'_> {
  /// Start a parse with a private node cache.
  ///
  /// # Errors
  ///
  /// Reports allocation failure for the parse identity or cache.
  pub fn new() -> Result<GreenNodeBuilder<'static>, BuildError> {
    Ok(GreenNodeBuilder {
      owner: Identity::try_new()?,
      inner: crate::GreenNodeBuilder::try_new()?,
    })
  }

  /// Start a new parse that may reuse existing green allocations.
  ///
  /// # Errors
  ///
  /// Reports allocation failure for the new parse identity.
  pub fn with_cache(cache: &mut NodeCache) -> Result<GreenNodeBuilder<'_>, BuildError> {
    Ok(GreenNodeBuilder {
      owner: Identity::try_new()?,
      inner: crate::GreenNodeBuilder::with_cache(cache),
    })
  }

  /// Capture the current frame and insertion point.
  #[must_use]
  pub fn checkpoint(&self) -> Checkpoint {
    Checkpoint {
      owner:    self.owner.clone(),
      frame:    self.inner.frame_scope().cloned(),
      position: self.inner.checkpoint(),
    }
  }

  /// Open an empty branch.
  ///
  /// # Errors
  ///
  /// Reports allocation failure before adding a frame.
  pub fn start_node(&mut self, kind: SyntaxKind) -> Result<(), BuildError> {
    self.inner.open_at(self.inner.checkpoint(), kind, Some(Identity::try_new()?))
  }

  /// Wrap the elements since a checkpoint in the current branch.
  ///
  /// # Errors
  ///
  /// Rejects foreign and stale checkpoints, invalid positions, and allocation failures.
  pub fn start_node_at(&mut self, checkpoint: &Checkpoint, kind: SyntaxKind) -> Result<(), BuildError> {
    if self.owner != checkpoint.owner {
      return Err(BuildError::ForeignCheckpoint);
    }
    if self.inner.frame_scope() != checkpoint.frame.as_ref() {
      return Err(BuildError::StaleCheckpoint);
    }
    self.inner.open_at(checkpoint.position, kind, Some(Identity::try_new()?))
  }

  checked_token_events!(token, token_with_trivia, inner);

  /// Close the current branch and append the completed node to its parent.
  ///
  /// # Errors
  ///
  /// Reports a missing frame or failed construction. The branch remains unchanged on error.
  pub fn finish_node(&mut self) -> Result<(), BuildError> {
    self.inner.try_finish_node()
  }

  /// Require all branches to have closed and return the one completed root.
  ///
  /// # Errors
  ///
  /// Reports open frames before checking for a missing, multiple, or token root.
  pub fn finish(self) -> Result<GreenNode, BuildError> {
    self.inner.try_finish()
  }
}

#[cfg(test)]
mod tests {
  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;

  use super::GreenNodeBuilder;
  use crate::BuildError;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::NodeCache;
  use crate::SyntaxKind;

  /// Parser event, including its cause on rejection.
  type Event = Result<(), BuildError>;
  /// A completed parse or its exact protocol failure.
  type Completion = Result<GreenNode, BuildError>;

  /// Retain the parser failure and either side of an unexpected outcome.
  #[derive(Debug, thiserror::Error)]
  enum Failure {
    /// A valid parser event failed.
    #[error(transparent)]
    Build(#[from] BuildError),
    /// A rejected event lost its cause.
    #[error(transparent)]
    Rejection(#[from] ComparisonFailure<Event, Event>),
    /// A completed tree lost its structure or cache identity.
    #[error(transparent)]
    Tree(#[from] PredicateFailure<GreenNode>),
    /// Completion accepted an invalid parse.
    #[error(transparent)]
    Root(#[from] ComparisonFailure<Completion, Completion>),
    /// A reservation failure did not reach the caller.
    #[error(transparent)]
    Capacity(#[from] PredicateFailure<Event>),
  }

  #[test]
  fn frame_and_parse_identity_survive_reused_positions_and_shared_caches() -> Result<(), Failure> {
    let mut cache = NodeCache::default();
    let root = SyntaxKind(0);
    let branch = SyntaxKind(1);
    let name = SyntaxKind(2);
    let space = SyntaxKind(3);
    let mut first = GreenNodeBuilder::with_cache(&mut cache)?;
    first.start_node(root)?;
    let checkpoint = first.checkpoint();
    first.token_with_trivia(name, "value", [(space, " ")], [(space, "\n")])?;
    first.start_node_at(&checkpoint, branch)?;
    let inner = first.checkpoint();
    first.finish_node()?;
    ensure_eq(
      first.start_node_at(&inner, branch),
      Err(BuildError::StaleCheckpoint),
      "reject a closed frame at the same slot",
    )
    .map(drop)?;
    first.finish_node()?;
    let original = first.finish()?;
    let mut second = GreenNodeBuilder::with_cache(&mut cache)?;
    second.start_node(root)?;
    ensure_eq(
      second.start_node_at(&checkpoint, branch),
      Err(BuildError::ForeignCheckpoint),
      "cache reuse does not transfer parser authority",
    )
    .map(drop)?;
    second.start_node(branch)?;
    second.token_with_trivia(name, "value", [(space, " ")], [(space, "\n")])?;
    second.finish_node()?;
    second.finish_node()?;
    let repeated = second.finish()?;
    let mut upstream = crate::GreenNodeBuilder::with_cache(&mut cache);
    upstream.start_node(root);
    upstream.start_node(branch);
    upstream.token_with_trivia(name, "value", [(space, " ")], [(space, "\n")]);
    upstream.finish_node();
    upstream.finish_node();
    let expected = upstream.finish();
    ensure_that(
      original,
      "both parser contracts reuse the same interned root after invalid events",
      |tree| tree.ptr_eq(&expected) && tree.ptr_eq(&repeated) && tree.to_string() == " value\n",
    )
    .map(drop)
    .map_err(Failure::from)
  }

  #[test]
  fn rejected_token_and_consumed_checkpoint_leave_the_open_tree_usable() -> Result<(), Failure> {
    let kind = SyntaxKind(1);
    let mut builder = GreenNodeBuilder::new()?;
    ensure_eq(builder.finish_node(), Err(BuildError::NoOpenNode), "reject an unmatched close").map(drop)?;
    builder.start_node(kind)?;
    let start = builder.checkpoint();
    let excess = iter::repeat_n((kind, ""), usize::MAX);
    let rejected = builder.token_with_trivia(kind, "lost", excess, []);
    ensure_that(rejected, "preserve the reservation error before appending the leaf", |result| {
      matches!(result, Err(BuildError::Green(GreenError::StorageReservationFailed(_))))
    })
    .map(drop)?;
    builder.token(kind, "a")?;
    builder.token(kind, "b")?;
    let past = builder.checkpoint();
    builder.start_node_at(&start, kind)?;
    builder.finish_node()?;
    ensure_eq(
      builder.start_node_at(&past, kind),
      Err(BuildError::CheckpointOutOfBounds {
        index:       2,
        child_count: 1,
      }),
      "a wrap consumed the second slot",
    )
    .map(drop)?;
    builder.token(kind, "c")?;
    builder.finish_node()?;
    ensure_that(builder.finish()?, "keep all accepted tokens in order", |tree| {
      tree.children().len() == 2 && tree.to_string() == "abc"
    })
    .map(drop)
    .map_err(Failure::from)
  }

  #[test]
  fn strict_completion_requires_closed_frames_even_with_one_finished_child() -> Result<(), Failure> {
    let kind = SyntaxKind(1);
    let mut upstream = crate::GreenNodeBuilder::new();
    upstream.start_node(SyntaxKind(0));
    upstream.start_node(kind);
    upstream.finish_node();
    ensure_that(upstream.finish(), "upstream selects the sole completed child", |child| {
      child.kind() == kind
    })
    .map(drop)?;
    let mut checked = GreenNodeBuilder::new()?;
    checked.start_node(SyntaxKind(0))?;
    checked.start_node(kind)?;
    checked.finish_node()?;
    ensure_eq(
      checked.finish(),
      Err(BuildError::UnclosedNodes {
        count: 1
      }),
      "the outer frame remains open",
    )
    .map(drop)
    .map_err(Failure::from)
  }
}
