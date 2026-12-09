//! Immutable red-cursor payloads and iterative parent-chain destruction.

use std::mem;

use triomphe::Arc;

use crate::GreenNode;
use crate::GreenToken;
use crate::TextRange;

/// Immutable payload for a red syntax node.
pub(in crate::internal) struct SyntaxNodeData {
  /// Strong parent-node link; roots have no parent.
  pub(in crate::internal) parent: Option<Arc<Self>>,
  /// Immutable green node represented by this cursor.
  pub(in crate::internal) green:  GreenNode,
  /// Element index in the parent, or zero for a root.
  pub(in crate::internal) index:  usize,
  /// Absolute source range, checked when the cursor was created.
  pub(in crate::internal) range:  TextRange,
}

/// Immutable payload for a red syntax token.
pub(in crate::internal) struct SyntaxTokenData {
  /// Strong parent-node link.
  pub(in crate::internal) parent: Option<Arc<SyntaxNodeData>>,
  /// Immutable green token represented by this cursor.
  pub(in crate::internal) green:  GreenToken,
  /// Token index in its parent.
  pub(in crate::internal) index:  usize,
  /// Absolute source range, checked when the cursor was created.
  pub(in crate::internal) range:  TextRange,
}

/// Iteratively release a uniquely owned parent chain without allocating.
///
/// The first loop reverses the parent links of the uniquely owned ancestors. The second loop then
/// releases them from the top down, so each green node outlives its green parent.
fn release_parent_chain(mut parent: Option<Arc<SyntaxNodeData>>) {
  let mut topmost: Option<Arc<SyntaxNodeData>> = None;
  while let Some(mut ancestor) = parent.take() {
    if let Some(payload) = Arc::get_mut(&mut ancestor) {
      parent = mem::replace(&mut payload.parent, topmost.take());
      topmost = Some(ancestor);
    }
  }

  while let Some(mut ancestor) = topmost.take() {
    topmost = Arc::get_mut(&mut ancestor).and_then(|payload| payload.parent.take());
    drop(ancestor);
  }
}

impl Drop for SyntaxNodeData {
  fn drop(&mut self) {
    release_parent_chain(self.parent.take());
  }
}

impl Drop for SyntaxTokenData {
  fn drop(&mut self) {
    release_parent_chain(self.parent.take());
  }
}
