//! Checked cursor and source-range operations.

use thiserror::Error;

use crate::TextRange;
use crate::TextSize;

/// A failed step to another position in a syntax tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum CursorError {
  /// Inter-token trivia queries need an ordinary token as their starting point.
  #[error("the starting token is itself attached trivia")]
  AttachedTrivia,
  /// The cursor for the new position could not be allocated.
  #[error("syntax cursor allocation failed")]
  AllocationFailed,
  /// The absolute range of the new position is not representable.
  ///
  /// A tree built through this crate's constructors never has such a position.
  #[error("child offset overflow while adding {relative:?} to {parent:?}")]
  OffsetOverflow {
    /// Absolute offset of the parent node.
    parent:   TextSize,
    /// Offset of the child relative to its parent.
    relative: TextSize,
  },
}

/// A rejected source offset or text range, or a failed step while answering the query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RangeError {
  /// The query could not move to another position in the tree.
  #[error(transparent)]
  Cursor(#[from] CursorError),
  /// An offset lies outside the valid closed query interval.
  #[error("offset {offset:?} is outside {valid:?}")]
  OffsetOutOfBounds {
    /// Rejected offset.
    offset: TextSize,
    /// Valid containing range.
    valid:  TextRange,
  },
  /// A range lies outside the valid containing range.
  #[error("range {requested:?} is outside {valid:?}")]
  RangeOutOfBounds {
    /// Rejected range.
    requested: TextRange,
    /// Valid containing range.
    valid:     TextRange,
  },
  /// Caller-provided range endpoints are reversed.
  #[error("range start {start:?} is after end {end:?}")]
  ReversedRange {
    /// Rejected start offset.
    start: TextSize,
    /// Rejected end offset.
    end:   TextSize,
  },
  /// A byte offset falls inside a UTF-8 code point.
  #[error("offset {offset:?} is not a UTF-8 character boundary")]
  NotCharBoundary {
    /// Rejected relative offset.
    offset: TextSize,
  },
  /// Translating a relative offset into an absolute offset overflowed.
  #[error("offset arithmetic overflow while adding {delta:?} to {base:?}")]
  OffsetArithmeticOverflow {
    /// Base offset.
    base:  TextSize,
    /// Relative delta.
    delta: TextSize,
  },
}
