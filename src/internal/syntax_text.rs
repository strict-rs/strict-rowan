//! Validated chunked text views over syntax subtrees.

use std::collections::TryReserveError;
use std::convert::Infallible;
use std::fmt;
use std::fmt::Write as _;
use std::ops;

use thiserror::Error;

use crate::GreenNode;
use crate::TextRange;
use crate::TextSize;
use crate::cursor::RangeError;
use crate::internal::green::TextTokens;

/// A range-error or caller callback failure while visiting text chunks.
#[derive(Debug, Error)]
pub enum ChunkError<CallbackError> {
  /// Rowan rejected an internal or caller-provided range.
  #[error(transparent)]
  Range(#[from] RangeError),
  /// The caller's callback returned an error.
  #[error("text chunk callback failed")]
  Callback(CallbackError),
}

/// Public range vocabulary accepted by [`SyntaxText::slice`].
pub trait SyntaxTextRange {
  /// Optional inclusive start offset relative to the text view.
  fn start(&self) -> Option<TextSize>;

  /// Optional exclusive end offset relative to the text view.
  fn end(&self) -> Option<TextSize>;
}

/// A validated, possibly cross-token text view.
#[derive(Clone)]
pub struct SyntaxText {
  /// Green subtree whose tokens hold the text of this view.
  green: GreenNode,
  /// Validated range of this view, relative to the start of `green`.
  range: TextRange,
}

/// The token chunks of one text view, in source order. No chunk is empty.
struct Chunks<'text> {
  /// Tokens from the start of the view onward.
  tokens: TextTokens<'text>,
  /// Range of the view, relative to the node that `tokens` reads.
  range:  TextRange,
}

impl<'text> Iterator for Chunks<'text> {
  type Item = Result<&'text str, RangeError>;

  fn next(&mut self) -> Option<Self::Item> {
    let (token_range, token) = self.tokens.next()?;
    intersecting_chunk(self.range, token_range, token.text()).transpose()
  }
}

/// The unread bytes of one text view.
struct UnreadBytes<'text> {
  /// Chunks that have not been started.
  chunks: Chunks<'text>,
  /// Unread rest of the chunk that has been started.
  rest:   &'text [u8],
}

impl UnreadBytes<'_> {
  /// Test whether the next unread bytes equal `expected`, and read past them.
  fn starts_with(&mut self, mut expected: &[u8]) -> bool {
    loop {
      if let Some(after) = self.rest.strip_prefix(expected) {
        self.rest = after;
        return true;
      }
      let Some(unmatched) = expected.strip_prefix(self.rest) else {
        return false;
      };
      expected = unmatched;
      match self.chunks.next() {
        Some(Ok(chunk)) => self.rest = chunk.as_bytes(),
        Some(Err(_)) | None => return false,
      }
    }
  }
}

/// Write one character the way the `Debug` output of `str` writes it.
#[allow(
  clippy::single_call_fn,
  reason = "The Debug implementation of SyntaxText calls this for each character of each chunk."
)]
fn write_escaped(formatter: &mut fmt::Formatter<'_>, character: char) -> fmt::Result {
  if character == '\'' {
    return formatter.write_char(character);
  }
  character.escape_debug().try_for_each(|escaped| formatter.write_char(escaped))
}

impl SyntaxText {
  /// Create a text view of everything below `green`.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor creates a text view of a whole node."
  )]
  pub(in crate::internal) fn new(green: GreenNode) -> Self {
    let range = TextRange::up_to(green.text_len());
    Self {
      green,
      range,
    }
  }

  /// Read the chunks of this view from its start.
  const fn chunks(&self) -> Chunks<'_> {
    Chunks {
      tokens: TextTokens::starting_at(&self.green, self.range.start()),
      range:  self.range,
    }
  }

  /// Return this view's UTF-8 byte length.
  #[must_use]
  pub const fn len(&self) -> TextSize {
    self.range.len()
  }

  /// Test whether this view is empty.
  #[allow(
    clippy::single_call_fn,
    reason = "This public method reports whether the view is empty."
  )]
  #[must_use]
  pub const fn is_empty(&self) -> bool {
    self.range.is_empty()
  }

  /// Test whether this view contains `character`.
  ///
  /// # Errors
  ///
  /// Returns a [`RangeError`] if an internal chunk boundary is not representable. Valid
  /// `SyntaxText` values do not produce that state.
  pub fn contains_char(&self, character: char) -> Result<bool, RangeError> {
    self.find_char(character).map(|offset| offset.is_some())
  }

  /// Find the first relative UTF-8 byte offset of `character`.
  ///
  /// # Errors
  ///
  /// Returns a [`RangeError`] if an internal chunk boundary or result offset is not representable.
  pub fn find_char(&self, character: char) -> Result<Option<TextSize>, RangeError> {
    self.fold_positioned_chunks(None, |found, chunk_start, chunk| match (found, chunk.find(character)) {
      (None, Some(byte_index)) => self.advance(chunk_start, byte_index).map(Some),
      (Some(_), Some(_) | None) | (None, None) => Ok(found),
    })
  }

  /// Return the character beginning at a relative UTF-8 byte offset.
  ///
  /// `offset == self.len()` returns `Ok(None)`.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::OffsetOutOfBounds`] beyond the end and
  /// [`RangeError::NotCharBoundary`] inside a code point.
  pub fn char_at(&self, offset: TextSize) -> Result<Option<char>, RangeError> {
    let valid = TextRange::up_to(self.len());
    if offset > self.len() {
      return Err(RangeError::OffsetOutOfBounds {
        offset,
        valid,
      });
    }
    if offset == self.len() {
      return Ok(None);
    }
    self.ensure_char_boundary(offset)?;
    self.fold_positioned_chunks(None, |found, chunk_start, chunk| {
      let suffix = offset
        .checked_sub(chunk_start)
        .and_then(|relative| chunk.get(usize::from(relative)..));
      Ok(found.or_else(|| suffix.and_then(|text| text.chars().next())))
    })
  }

  /// Create a validated subview using offsets relative to this view.
  ///
  /// # Errors
  ///
  /// Returns [`RangeError::ReversedRange`], [`RangeError::RangeOutOfBounds`],
  /// [`RangeError::NotCharBoundary`], or [`RangeError::OffsetArithmeticOverflow`] for invalid
  /// caller input.
  pub fn slice<RangeType: SyntaxTextRange>(&self, range: RangeType) -> Result<Self, RangeError> {
    let start = range.start().unwrap_or_default();
    let end = range.end().unwrap_or_else(|| self.len());
    if start > end {
      return Err(RangeError::ReversedRange {
        start,
        end,
      });
    }
    let valid = TextRange::up_to(self.len());
    if end > self.len() {
      return Err(RangeError::RangeOutOfBounds {
        requested: TextRange::new(start, end),
        valid,
      });
    }
    self.ensure_char_boundary(start)?;
    self.ensure_char_boundary(end)?;
    let absolute_start = self
      .range
      .start()
      .checked_add(start)
      .ok_or_else(|| RangeError::OffsetArithmeticOverflow {
        base:  self.range.start(),
        delta: start,
      })?;
    let absolute_end = self
      .range
      .start()
      .checked_add(end)
      .ok_or_else(|| RangeError::OffsetArithmeticOverflow {
        base:  self.range.start(),
        delta: end,
      })?;
    Ok(Self {
      green: self.green.clone(),
      range: TextRange::new(absolute_start, absolute_end),
    })
  }

  /// Fold every non-overlapping token chunk intersecting this view.
  ///
  /// # Errors
  ///
  /// Returns [`ChunkError::Range`] for an invalid internal UTF-8/range boundary and
  /// [`ChunkError::Callback`] when `callback` fails.
  pub fn try_fold_chunks<Accumulator, CallbackError>(
    &self,
    initial: Accumulator,
    mut callback: impl FnMut(Accumulator, &str) -> Result<Accumulator, CallbackError>,
  ) -> Result<Accumulator, ChunkError<CallbackError>> {
    self.chunks().try_fold(initial, |accumulator, step| {
      let chunk = step?;
      callback(accumulator, chunk).map_err(ChunkError::Callback)
    })
  }

  /// Visit every non-overlapping token chunk intersecting this view.
  ///
  /// # Errors
  ///
  /// Returns [`ChunkError::Range`] for an invalid internal UTF-8/range boundary and
  /// [`ChunkError::Callback`] when `callback` fails.
  pub fn try_for_each_chunk<CallbackError>(
    &self,
    mut callback: impl FnMut(&str) -> Result<(), CallbackError>,
  ) -> Result<(), ChunkError<CallbackError>> {
    self.try_fold_chunks((), |(), chunk| callback(chunk))
  }

  /// Visit every non-overlapping token chunk intersecting this view.
  ///
  /// # Errors
  ///
  /// Returns a [`RangeError`] for an invalid internal UTF-8/range boundary.
  pub fn for_each_chunk(&self, mut callback: impl FnMut(&str)) -> Result<(), RangeError> {
    match self.try_for_each_chunk(|chunk| {
      callback(chunk);
      Ok::<(), Infallible>(())
    }) {
      Ok(()) => Ok(()),
      Err(ChunkError::Range(error)) => Err(error),
      Err(ChunkError::Callback(impossible)) => match impossible {},
    }
  }

  /// Add a byte count inside this view to a relative offset.
  fn advance(&self, base: TextSize, byte_count: usize) -> Result<TextSize, RangeError> {
    TextSize::try_from(byte_count)
      .ok()
      .and_then(|delta| base.checked_add(delta))
      .ok_or_else(|| RangeError::OffsetArithmeticOverflow {
        base,
        delta: self.len(),
      })
  }

  /// Fold every chunk together with its start offset relative to this view.
  fn fold_positioned_chunks<Accumulator>(
    &self,
    initial: Accumulator,
    mut callback: impl FnMut(Accumulator, TextSize, &str) -> Result<Accumulator, RangeError>,
  ) -> Result<Accumulator, RangeError> {
    self
      .try_fold_chunks((initial, TextSize::default()), |(accumulator, chunk_start), chunk| {
        let chunk_end = self.advance(chunk_start, chunk.len())?;
        callback(accumulator, chunk_start, chunk).map(|next| (next, chunk_end))
      })
      .map(|(accumulator, _end)| accumulator)
      .map_err(|error| match error {
        ChunkError::Range(source) | ChunkError::Callback(source) => source,
      })
  }

  /// Reject a relative offset that falls inside a UTF-8 code point.
  fn ensure_char_boundary(&self, offset: TextSize) -> Result<(), RangeError> {
    self.fold_positioned_chunks((), |(), chunk_start, chunk| {
      let inside_chunk = offset
        .checked_sub(chunk_start)
        .map(usize::from)
        .filter(|&relative| relative < chunk.len());
      if inside_chunk.is_some_and(|relative| !chunk.is_char_boundary(relative)) {
        return Err(RangeError::NotCharBoundary {
          offset,
        });
      }
      Ok(())
    })
  }
}

/// Borrow the validated token substring intersecting a syntax-text view.
///
/// Returns `Ok(None)` when the token and the view share no byte.
#[allow(
  clippy::single_call_fn,
  reason = "This function returns the part of a token's text that lies inside the view."
)]
fn intersecting_chunk(view_range: TextRange, token_range: TextRange, token_text: &str) -> Result<Option<&str>, RangeError> {
  let Some(intersection) = view_range.intersect(token_range).filter(|shared| !shared.is_empty()) else {
    return Ok(None);
  };
  let relative = intersection
    .checked_sub(token_range.start())
    .ok_or_else(|| RangeError::OffsetArithmeticOverflow {
      base:  token_range.start(),
      delta: intersection.start(),
    })?;
  let start = usize::from(relative.start());
  let end = usize::from(relative.end());
  token_text
    .get(start..end)
    .map(Some)
    .ok_or_else(|| invalid_chunk_boundary(view_range, token_range, token_text, relative))
}

/// Describe an invalid token substring boundary relative to its syntax-text view.
#[allow(
  clippy::single_call_fn,
  reason = "This function builds the error for an invalid text boundary. A test calls it directly."
)]
fn invalid_chunk_boundary(view_range: TextRange, token_range: TextRange, token_text: &str, relative: TextRange) -> RangeError {
  let start = usize::from(relative.start());
  let rejected = if token_text.is_char_boundary(start) {
    relative.end()
  } else {
    relative.start()
  };
  let Some(absolute) = token_range.start().checked_add(rejected) else {
    return RangeError::OffsetArithmeticOverflow {
      base:  token_range.start(),
      delta: rejected,
    };
  };
  let Some(offset) = absolute.checked_sub(view_range.start()) else {
    return RangeError::OffsetArithmeticOverflow {
      base:  view_range.start(),
      delta: absolute,
    };
  };
  RangeError::NotCharBoundary {
    offset,
  }
}

impl fmt::Debug for SyntaxText {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.write_char('"')?;
    match self.try_for_each_chunk(|chunk| chunk.chars().try_for_each(|character| write_escaped(formatter, character))) {
      Ok(()) => formatter.write_char('"'),
      Err(ChunkError::Range(_) | ChunkError::Callback(_)) => Err(fmt::Error),
    }
  }
}

impl fmt::Display for SyntaxText {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self.try_for_each_chunk(|chunk| fmt::Display::fmt(chunk, formatter)) {
      Ok(()) => Ok(()),
      Err(ChunkError::Range(_) | ChunkError::Callback(_)) => Err(fmt::Error),
    }
  }
}

impl TryFrom<SyntaxText> for String {
  type Error = ChunkError<TryReserveError>;

  /// Copy the text of the view. [`ChunkError::Callback`] holds the reservation that failed when the
  /// string could not grow.
  fn try_from(text: SyntaxText) -> Result<Self, Self::Error> {
    text.try_fold_chunks(Self::new(), |mut copied, chunk| {
      copied.try_reserve(chunk.len())?;
      copied.push_str(chunk);
      Ok(copied)
    })
  }
}

impl PartialEq<str> for SyntaxText {
  fn eq(&self, other: &str) -> bool {
    self
      .try_fold_chunks(other, |remaining, chunk| remaining.strip_prefix(chunk).ok_or(()))
      .is_ok_and(str::is_empty)
  }
}

impl PartialEq<SyntaxText> for str {
  fn eq(&self, other: &SyntaxText) -> bool {
    other == self
  }
}

impl PartialEq<&'_ str> for SyntaxText {
  fn eq(&self, other: &&str) -> bool {
    self == *other
  }
}

impl PartialEq<SyntaxText> for &'_ str {
  fn eq(&self, other: &SyntaxText) -> bool {
    other == self
  }
}

impl PartialEq for SyntaxText {
  fn eq(&self, other: &Self) -> bool {
    let mut unread = UnreadBytes {
      chunks: self.chunks(),
      rest:   &[],
    };
    self.len() == other.len()
      && other
        .chunks()
        .all(|step| step.is_ok_and(|chunk| unread.starts_with(chunk.as_bytes())))
  }
}

impl Eq for SyntaxText {}

impl<RangeType: SyntaxTextRange + ?Sized> SyntaxTextRange for &RangeType {
  fn start(&self) -> Option<TextSize> {
    (**self).start()
  }

  fn end(&self) -> Option<TextSize> {
    (**self).end()
  }
}

impl SyntaxTextRange for TextRange {
  fn start(&self) -> Option<TextSize> {
    Some(Self::start(*self))
  }

  fn end(&self) -> Option<TextSize> {
    Some(Self::end(*self))
  }
}

impl SyntaxTextRange for ops::Range<TextSize> {
  fn start(&self) -> Option<TextSize> {
    Some(self.start)
  }

  fn end(&self) -> Option<TextSize> {
    Some(self.end)
  }
}

impl SyntaxTextRange for ops::RangeFrom<TextSize> {
  fn start(&self) -> Option<TextSize> {
    Some(self.start)
  }

  fn end(&self) -> Option<TextSize> {
    None
  }
}

impl SyntaxTextRange for ops::RangeTo<TextSize> {
  fn start(&self) -> Option<TextSize> {
    None
  }

  fn end(&self) -> Option<TextSize> {
    Some(self.end)
  }
}

impl SyntaxTextRange for ops::RangeFull {
  fn start(&self) -> Option<TextSize> {
    None
  }

  fn end(&self) -> Option<TextSize> {
    None
  }
}

#[cfg(test)]
mod tests {
  /// Native failures for the start, end, addition, and rebasing boundary cases.
  type InvalidBoundaries = [RangeError; 4];
  /// Native character query retained on both sides of a comparison.
  type CharacterQuery = Result<Option<char>, RangeError>;
  /// Native slice result retained on both sides of a comparison.
  type SliceResult = Result<SyntaxText, RangeError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native condition assertion or fixture failure.
    #[error(transparent)]
    Condition(#[from] ConditionFailure),
    /// The syntax-tree fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// Native range assertion or fixture failure.
    #[error(transparent)]
    Range(#[from] ResultFailure<RangeError>),
    /// Native fold assertion or fixture failure.
    #[error(transparent)]
    Fold(#[from] ResultFailure<ChunkError<Infallible>>),
    /// Native string conversion assertion or fixture failure.
    #[error(transparent)]
    Conversion(#[from] ResultFailure<ChunkError<TryReserveError>>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native offset assertion or fixture failure.
    #[error(transparent)]
    Offset(#[from] ComparisonFailure<Option<TextSize>, Option<TextSize>>),
    /// Native character assertion or fixture failure.
    #[error(transparent)]
    Character(#[from] ComparisonFailure<char, char>),
    /// Native character lookup assertion or fixture failure.
    #[error(transparent)]
    CharacterLookup(#[from] ComparisonFailure<CharacterQuery, CharacterQuery>),
    /// Native optional character assertion or fixture failure.
    #[error(transparent)]
    OptionalCharacter(#[from] ComparisonFailure<Option<char>, Option<char>>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native slice assertion or fixture failure.
    #[error(transparent)]
    Slice(#[from] ComparisonFailure<SliceResult, SliceResult>),
    /// Native chunks assertion or fixture failure.
    #[error(transparent)]
    Chunks(#[from] ComparisonFailure<Vec<String>, Vec<String>>),
    /// Native view assertion or fixture failure.
    #[error(transparent)]
    View(#[from] ComparisonFailure<SyntaxText, SyntaxText>),
    /// Native boundaries assertion or fixture failure.
    #[error(transparent)]
    Boundaries(#[from] Box<ComparisonFailure<InvalidBoundaries, InvalidBoundaries>>),
    /// Native view literal assertion or fixture failure.
    #[error(transparent)]
    ViewLiteral(#[from] ComparisonFailure<SyntaxText, &'static str>),
    /// Native literal view assertion or fixture failure.
    #[error(transparent)]
    LiteralView(#[from] ComparisonFailure<&'static str, SyntaxText>),
    /// Native view predicate assertion or fixture failure.
    #[error(transparent)]
    ViewPredicate(#[from] PredicateFailure<SyntaxText>),
    /// Native callback assertion or fixture failure.
    #[error(transparent)]
    Callback(#[from] PredicateFailure<Result<(), ChunkError<CallbackFailure>>>),
    /// Native character offset assertion or fixture failure.
    #[error(transparent)]
    CharacterOffset(#[from] OptionFailure<TextSize>),
    /// Native found character assertion or fixture failure.
    #[error(transparent)]
    FoundCharacter(#[from] OptionFailure<char>),
  }

  use std::collections::TryReserveError;
  use std::convert::Infallible;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ConditionFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ne;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::ChunkError;
  use super::SyntaxText;
  use super::SyntaxTextRange;
  use super::invalid_chunk_boundary;
  use crate::GreenElement;
  use crate::GreenNode;
  use crate::GreenToken;
  use crate::RangeError;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::TextSize;
  use crate::internal::test_support::FixtureError;
  use crate::internal::test_support::raw_root;

  /// Build a chunked text fixture with one token per supplied string.
  fn chunked(chunks: &[&str]) -> Result<SyntaxText, FixtureError> {
    let mut children = Vec::with_capacity(chunks.len());
    for chunk in chunks {
      let token = ensure_ok(GreenToken::new(SyntaxKind(1), chunk), "the syntax-text token fixture must allocate")?;
      children.push(GreenElement::from(token));
    }
    let green = ensure_ok(
      GreenNode::new(SyntaxKind(0), children),
      "the syntax-text root fixture must allocate",
    )?;
    raw_root(green).map(|root| root.text())
  }

  #[test]
  fn character_queries_use_relative_unicode_byte_offsets() -> Result<(), TestError> {
    let text = chunked(&["a", "\u{3b2}", "cd"])?;
    ensure_eq(text.len(), TextSize::from(5), "text length must count UTF-8 bytes").map(drop)?;
    ensure_that(text.clone(), "the fixture text must be non-empty", |subject| !subject.is_empty()).map(drop)?;
    ensure(
      ensure_ok(text.contains_char('\u{3b2}'), "contains_char must validate the view")?,
      "beta must be present",
    )
    .map(drop)?;
    ensure(
      !ensure_ok(text.contains_char('z'), "contains_char must validate an absent query")?,
      "an absent character must remain absent",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        ensure_ok(text.find_char('\u{3b2}'), "find_char must validate the view")?,
        "beta must have an offset",
      )?,
      TextSize::from(1),
      "find_char must report a relative UTF-8 byte offset",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(text.find_char('z'), "an absent find query must still validate")?,
      None,
      "an absent character must return None",
    )
    .map(drop)?;
    ensure_eq(
      ensure_some(
        ensure_ok(text.char_at(TextSize::from(1)), "a character boundary must validate")?,
        "beta must exist",
      )?,
      '\u{3b2}',
      "char_at must decode a complete multibyte character",
    )
    .map(drop)?;
    let unaligned_character = ensure_eq(
      text.char_at(TextSize::from(2)),
      Err(RangeError::NotCharBoundary {
        offset: TextSize::from(2)
      }),
      "an in-range byte inside beta must be rejected",
    )?;
    ensure_eq(
      ensure_ok(text.char_at(TextSize::from(5)), "the end offset must validate")?,
      None,
      "char_at(len) must return None",
    )
    .map(drop)?;
    ensure_eq(
      text.char_at(TextSize::from(6)),
      Err(RangeError::OffsetOutOfBounds {
        offset: TextSize::from(6),
        valid:  TextRange::up_to(TextSize::from(5)),
      }),
      "an offset beyond the text must be rejected",
    )
    .map(|final_check| (unaligned_character, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  /// Caller-defined range used to exercise reversed relative endpoints safely.
  struct RelativeRange {
    /// Inclusive start.
    start: TextSize,
    /// Exclusive end.
    end:   TextSize,
  }

  impl SyntaxTextRange for RelativeRange {
    fn start(&self) -> Option<TextSize> {
      Some(self.start)
    }

    fn end(&self) -> Option<TextSize> {
      Some(self.end)
    }
  }

  #[test]
  fn slices_validate_bounds_and_cross_token_boundaries() -> Result<(), TestError> {
    let text = chunked(&["a", "\u{3b2}", "cd"])?;
    let cross_token = ensure_ok(
      text.slice(TextSize::from(1)..TextSize::from(4)),
      "a Unicode-aligned cross-token slice must succeed",
    )?;
    ensure_eq(
      cross_token.to_string(),
      "\u{3b2}c".to_owned(),
      "cross-token slices must preserve exact text",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(cross_token.slice(..), "a full subview slice must succeed")?.to_string(),
      "\u{3b2}c".to_owned(),
      "slice offsets must be relative to the current text view",
    )
    .map(drop)?;
    let reversed_bounds = ensure_eq(
      text.slice(RelativeRange {
        start: TextSize::from(4),
        end:   TextSize::from(3),
      }),
      Err(RangeError::ReversedRange {
        start: TextSize::from(4),
        end:   TextSize::from(3),
      }),
      "reversed bounds must be rejected before containment",
    )?;
    let outside_view = ensure_eq(
      text.slice(TextSize::from(0)..TextSize::from(6)),
      Err(RangeError::RangeOutOfBounds {
        requested: TextRange::new(TextSize::from(0), TextSize::from(6)),
        valid:     TextRange::up_to(TextSize::from(5)),
      }),
      "an end beyond the view must be rejected",
    )?;
    ensure_eq(
      text.slice(TextSize::from(2)..TextSize::from(3)),
      Err(RangeError::NotCharBoundary {
        offset: TextSize::from(2)
      }),
      "a slice endpoint inside beta must be rejected",
    )
    .map(|final_check| (reversed_bounds, outside_view, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[derive(Debug, Clone, Copy, PartialEq, Eq)]
  enum CallbackFailure {
    /// Deliberate caller failure.
    Stop,
  }

  #[test]
  fn chunk_visitors_preserve_segmentation_and_callback_errors() -> Result<(), TestError> {
    let text = chunked(&["a", "\u{3b2}", "cd"])?;
    let mut chunks = Vec::new();
    ensure_ok(
      text.for_each_chunk(|chunk| chunks.push(chunk.to_owned())),
      "infallible chunk visitation must succeed",
    )?;
    ensure_eq(
      chunks,
      vec!["a".to_owned(), "\u{3b2}".to_owned(), "cd".to_owned()],
      "whole-view visitation must retain token segmentation",
    )
    .map(drop)?;

    let folded = ensure_ok(
      text.try_fold_chunks(String::new(), |mut accumulated, chunk| {
        accumulated.push_str(chunk);
        Ok::<String, Infallible>(accumulated)
      }),
      "a successful callback fold must preserve text",
    )?;
    ensure_eq(folded, "a\u{3b2}cd".to_owned(), "folded chunks must reproduce display text").map(drop)?;

    let callback_error = text.try_for_each_chunk(|chunk| {
      if chunk == "\u{3b2}" {
        Err(CallbackFailure::Stop)
      } else {
        Ok(())
      }
    });
    ensure_that(
      callback_error,
      "caller failure must remain distinguishable from a Rowan range error",
      |subject| matches!(subject, Err(ChunkError::Callback(CallbackFailure::Stop))),
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn text_equality_depends_on_content_not_token_segmentation() -> Result<(), TestError> {
    let segmented = chunked(&["a", "\u{3b2}", "cd"])?;
    let combined = chunked(&["a\u{3b2}cd"])?;
    let different = chunked(&["a\u{3b2}ce"])?;
    ensure_eq(
      segmented.clone(),
      combined,
      "equal text with different token segmentation must compare equal",
    )
    .map(drop)?;
    ensure_eq(segmented.clone(), "a\u{3b2}cd", "SyntaxText must compare with a matching str").map(drop)?;
    ensure_eq("a\u{3b2}cd", segmented.clone(), "str must compare symmetrically with SyntaxText").map(drop)?;
    ensure_ne(segmented, different, "different text must compare unequal").map(drop)?;

    let empty = chunked(&[])?;
    ensure_that(empty.clone(), "an empty root must produce an empty text view", |subject| {
      subject.is_empty()
    })
    .map(drop)?;
    ensure_eq(empty.to_string(), String::new(), "empty text display must be empty")
      .map(drop)
      .map_err(TestError::from)
  }

  /// Collect the chunks of one view.
  fn chunks_of(text: &SyntaxText) -> Result<Vec<String>, ResultFailure<RangeError>> {
    let mut chunks = Vec::new();
    ensure_ok(
      text.for_each_chunk(|chunk| chunks.push(chunk.to_owned())),
      "chunk visitation must succeed",
    )
    .map(|()| chunks)
  }

  #[test]
  fn sliced_views_yield_only_the_chunks_that_hold_their_bytes() -> Result<(), TestError> {
    let text = chunked(&["ab", "", "cd", "ef"])?;
    let inside = ensure_ok(text.slice(TextSize::from(1)..TextSize::from(5)), "an aligned slice must succeed")?;
    ensure_eq(
      chunks_of(&inside)?,
      vec!["b".to_owned(), "cd".to_owned(), "e".to_owned()],
      "a slice must cut its first and last chunk and skip tokens without text",
    )
    .map(drop)?;
    let aligned = ensure_ok(
      text.slice(TextSize::from(2)..TextSize::from(4)),
      "a slice on token boundaries must succeed",
    )?;
    ensure_eq(
      chunks_of(&aligned)?,
      vec!["cd".to_owned()],
      "a slice on token boundaries must not yield the tokens that only touch it",
    )
    .map(drop)?;
    let empty = ensure_ok(text.slice(TextSize::from(3)..TextSize::from(3)), "an empty slice must succeed")?;
    ensure_eq(chunks_of(&empty)?, Vec::new(), "an empty view must yield no chunk").map(drop)?;
    ensure_eq(
      inside.clone(),
      ensure_ok(
        chunked(&["x", "bcde", "y"])?.slice(TextSize::from(1)..TextSize::from(5)),
        "the comparison slice must succeed",
      )?,
      "equal slices of different trees must compare equal",
    )
    .map(drop)?;
    ensure_ne(
      inside,
      ensure_ok(text.slice(TextSize::from(1)..TextSize::from(4)), "the shorter slice must succeed")?,
      "a view must differ from a shorter prefix of itself",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn debug_output_matches_the_debug_output_of_the_same_string() -> Result<(), TestError> {
    let source = "it's \"quoted\"\n\ttab\\ e\u{301} \u{3b2}";
    let text = chunked(&["it's \"quo", "ted\"\n\tt", "ab\\ e", "\u{301} \u{3b2}"])?;
    ensure_eq(
      format!("{text:?}"),
      format!("{source:?}"),
      "syntax-text debug output must escape every character as str does",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn borrowed_ranges_slice_like_owned_ranges() -> Result<(), TestError> {
    let text = chunked(&["a", "\u{3b2}", "cd"])?;
    let range = TextSize::from(1)..TextSize::from(4);
    let borrowed = ensure_ok(text.slice(&range), "a borrowed range must be accepted")?;
    ensure_eq(
      borrowed.to_string(),
      "\u{3b2}c".to_owned(),
      "a borrowed range must use both of its endpoints",
    )
    .map(drop)?;
    ensure_eq(
      borrowed,
      ensure_ok(text.slice(range), "the same owned range must be accepted")?,
      "borrowed and owned ranges must select the same text",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn text_conversions_and_range_vocabularies_preserve_relative_views() -> Result<(), TestError> {
    let text = chunked(&["a", "\u{3b2}", "cd"])?;
    ensure_eq(
      format!("{text:?}"),
      "\"a\u{3b2}cd\"".to_owned(),
      "syntax-text debug output must render the validated complete string",
    )
    .map(drop)?;
    let owned = ensure_ok(String::try_from(text.clone()), "String conversion must reserve its storage")?;
    ensure_eq(owned, "a\u{3b2}cd".to_owned(), "String conversion must preserve validated text").map(drop)?;
    ensure_eq(text.clone(), "a\u{3b2}cd", "SyntaxText must compare with a borrowed matching str").map(drop)?;
    ensure_eq(
      "a\u{3b2}cd",
      text.clone(),
      "a borrowed str must compare symmetrically with SyntaxText",
    )
    .map(drop)?;
    ensure_ne(text.clone(), "a\u{3b2}ce", "borrowed unequal text must remain unequal").map(drop)?;

    let by_text_range = ensure_ok(
      text.slice(TextRange::new(TextSize::from(1), TextSize::from(3))),
      "TextRange bounds must be accepted as relative syntax-text offsets",
    )?;
    ensure_eq(
      by_text_range.to_string(),
      "\u{3b2}".to_owned(),
      "TextRange slicing must preserve a complete multibyte character",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(text.slice(TextSize::from(3)..), "RangeFrom bounds must extend through the view end")?.to_string(),
      "cd".to_owned(),
      "RangeFrom slicing must remain relative to the complete view",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(text.slice(..TextSize::from(3)), "RangeTo bounds must begin at the view start")?.to_string(),
      "a\u{3b2}".to_owned(),
      "RangeTo slicing must retain the aligned prefix",
    )
    .map(drop)?;
    let empty = ensure_ok(
      text.slice(TextSize::from(3)..TextSize::from(3)),
      "an aligned empty range must be valid",
    )?;
    ensure_that(
      empty,
      "an empty relative range must produce an empty text view",
      SyntaxText::is_empty,
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(text.char_at(TextSize::default()), "the start character must validate")?,
      Some('a'),
      "char_at at zero must return the first character",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(text.char_at(TextSize::from(3)), "the post-beta boundary must validate")?,
      Some('c'),
      "char_at must continue correctly after a multibyte character",
    )
    .map(drop)?;
    ensure_eq(
      text.slice(TextSize::default()..TextSize::from(2)),
      Err(RangeError::NotCharBoundary {
        offset: TextSize::from(2)
      }),
      "a slice end inside a code point must be rejected independently of its start",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn invalid_chunk_boundaries_preserve_endpoint_and_arithmetic_polarity() -> Result<(), TestError> {
    let maximum = TextSize::from(u32::MAX);
    let observations = [
      invalid_chunk_boundary(
        TextRange::new(TextSize::from(5), TextSize::from(7)),
        TextRange::new(TextSize::from(5), TextSize::from(7)),
        "\u{3b2}",
        TextRange::new(TextSize::from(1), TextSize::from(2)),
      ),
      invalid_chunk_boundary(
        TextRange::new(TextSize::from(5), TextSize::from(7)),
        TextRange::new(TextSize::from(5), TextSize::from(7)),
        "\u{3b2}",
        TextRange::new(TextSize::default(), TextSize::from(1)),
      ),
      invalid_chunk_boundary(
        TextRange::empty(maximum),
        TextRange::empty(maximum),
        "",
        TextRange::new(TextSize::default(), TextSize::from(1)),
      ),
      invalid_chunk_boundary(
        TextRange::empty(TextSize::from(3)),
        TextRange::new(TextSize::from(1), TextSize::from(3)),
        "ab",
        TextRange::new(TextSize::default(), TextSize::from(1)),
      ),
    ];
    ensure_eq(
      observations,
      [
        RangeError::NotCharBoundary {
          offset: TextSize::from(1)
        },
        RangeError::NotCharBoundary {
          offset: TextSize::from(1)
        },
        RangeError::OffsetArithmeticOverflow {
          base:  maximum,
          delta: TextSize::from(1),
        },
        RangeError::OffsetArithmeticOverflow {
          base:  TextSize::from(3),
          delta: TextSize::from(2),
        },
      ],
      "the production boundary classifier must distinguish start, end, addition, and rebasing failures",
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(TestError::from)
  }
}
