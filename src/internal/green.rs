//! Immutable green-tree storage, construction, and interning.

mod builder;
mod element;
mod node;
mod node_cache;
mod release;
mod text;
mod token;
mod walk;

use std::collections::TryReserveError as StorageReserveError;

use hashbrown::TryReserveError as CacheReserveError;
use thiserror::Error;

pub use self::builder::BuildError;
pub use self::builder::Checkpoint;
pub use self::builder::GreenNodeBuilder;
pub use self::element::GreenElement;
pub use self::element::GreenElementRef;
pub use self::node::Children;
pub(in crate::internal) use self::node::GreenChild;
pub use self::node::GreenNode;
pub use self::node_cache::NodeCache;
pub(in crate::internal) use self::text::TextTokens;
pub use self::token::GreenToken;
pub(in crate::internal) use self::walk::Walk;
use crate::TextSize;

/// A raw kind tag shared by green and red syntax elements.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SyntaxKind(pub u16);

/// A validated green-tree construction or transformation failure.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum GreenError {
  /// Token text does not fit Rowan's `TextSize` coordinate space.
  #[error("token text length {byte_len} does not fit in TextSize")]
  TokenTextTooLong {
    /// UTF-8 byte length supplied by the caller.
    byte_len: usize,
  },
  /// Adding a child would overflow Rowan's text coordinate space.
  #[error("text length overflow while adding {next:?} to {accumulated:?}")]
  TextLengthOverflow {
    /// Length accumulated before the failing child.
    accumulated: TextSize,
    /// Length of the child that could not be added.
    next:        TextSize,
  },
  /// Adding a child would overflow the count of elements below a node.
  #[error("element count overflow while adding a child with {below_child} elements below it to {accumulated}")]
  ElementCountOverflow {
    /// Elements counted before the failing child.
    accumulated: usize,
    /// Elements below the child that could not be added.
    below_child: usize,
  },
  /// A child index does not name an existing child.
  #[error("child index {index} is out of bounds for {child_count} children")]
  ChildIndexOutOfBounds {
    /// Rejected child index.
    index:       usize,
    /// Number of children in the node.
    child_count: usize,
  },
  /// A child splice range is reversed or extends beyond the node.
  #[error("child range {start}..{end} is invalid for {child_count} children")]
  InvalidChildRange {
    /// Inclusive range start.
    start:       usize,
    /// Exclusive range end.
    end:         usize,
    /// Number of children in the node.
    child_count: usize,
  },
  /// A replacement changes the kind of the element it replaces.
  #[error("replacement kind {actual:?} does not match expected kind {expected:?}")]
  KindMismatch {
    /// Kind of the existing element.
    expected: SyntaxKind,
    /// Kind of the replacement element.
    actual:   SyntaxKind,
  },
  /// The backing shared allocation could not be created.
  #[error("green-tree allocation failed")]
  AllocationFailed,
  /// A working list could not grow.
  #[error("working storage could not be reserved")]
  StorageReservationFailed(#[from] StorageReserveError),
  /// The node cache could not grow.
  #[error("node-cache storage could not be reserved")]
  CacheReservationFailed(#[from] CacheReserveError),
}

/// Convert a UTF-8 byte length into Rowan's coordinate type.
#[allow(
  clippy::single_call_fn,
  reason = "GreenToken::new calls this to check and store the text length. Two tests call it directly."
)]
pub(in crate::internal) fn text_size_from_usize(byte_len: usize) -> Result<TextSize, GreenError> {
  let Ok(text_len) = TextSize::try_from(byte_len) else {
    return Err(GreenError::TokenTextTooLong {
      byte_len,
    });
  };
  Ok(text_len)
}

/// Add two validated text lengths without overflow.
pub(in crate::internal) fn checked_text_add(accumulated: TextSize, next: TextSize) -> Result<TextSize, GreenError> {
  accumulated.checked_add(next).ok_or(GreenError::TextLengthOverflow {
    accumulated,
    next,
  })
}

#[cfg(test)]
mod tests {
  /// Native checked length retained on both sides of a comparison.
  type CheckedLength = Result<TextSize, GreenError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native checked length assertion or fixture failure.
    #[error(transparent)]
    CheckedLength(#[from] ComparisonFailure<CheckedLength, CheckedLength>),
  }

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ok;

  use super::GreenError;
  use super::checked_text_add;
  use super::text_size_from_usize;
  use crate::TextSize;

  #[test]
  fn checked_text_helpers_accept_bounds_and_report_overflow() -> Result<(), TestError> {
    let converted = ensure_ok(text_size_from_usize(3), "a small byte length must fit")?;
    ensure_eq(converted, TextSize::from(3), "the conversion must preserve the byte length").map(drop)?;
    let sum = ensure_ok(
      checked_text_add(TextSize::from(2), TextSize::from(3)),
      "representable text lengths must add",
    )?;
    ensure_eq(sum, TextSize::from(5), "checked addition must preserve the exact sum").map(drop)?;

    ensure_eq(
      checked_text_add(TextSize::from(u32::MAX), TextSize::from(1)),
      Err(GreenError::TextLengthOverflow {
        accumulated: TextSize::from(u32::MAX),
        next:        TextSize::from(1),
      }),
      "overflow must retain both operands in the typed error",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[cfg(target_pointer_width = "64")]
  #[test]
  fn checked_text_conversion_rejects_lengths_above_text_size() -> Result<(), TestError> {
    ensure_eq(
      text_size_from_usize(usize::MAX),
      Err(GreenError::TokenTextTooLong {
        byte_len: usize::MAX
      }),
      "the production conversion helper must reject an unrepresentable byte length",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
