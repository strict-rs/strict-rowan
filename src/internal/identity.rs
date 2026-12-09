//! Pointer-identity tokens that scope opaque handles to their creator.

use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::ptr;

use triomphe::AllocError;
use triomphe::Arc;

use crate::GreenError;

/// Unique token compared by allocation, used to reject handles from another editor, builder, or
/// frame.
#[derive(Clone)]
pub(in crate::internal) struct Identity(Arc<()>);

impl Identity {
  /// Allocate a token distinct from every other live token, or report the failed allocation.
  pub(in crate::internal) fn try_new() -> Result<Self, GreenError> {
    Arc::try_new(()).map(Self).map_err(|AllocError| GreenError::AllocationFailed)
  }
}

impl PartialEq for Identity {
  fn eq(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.0, &other.0)
  }
}

impl Eq for Identity {}

impl Hash for Identity {
  fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
    ptr::hash(Arc::as_ptr(&self.0), state);
  }
}

impl fmt::Debug for Identity {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_tuple("Identity").finish()
  }
}
