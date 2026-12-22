use std::convert::Infallible;
use std::fmt;
use std::ops;

use crate::RangeError;
use crate::TextRange;
use crate::TextSize;
use crate::cursor::SyntaxNode;

/// A byte range of lossless source text backed by an immutable subtree.
#[derive(Clone)]
pub struct SyntaxText {
  /// Node that owns the source text.
  node:  SyntaxNode,
  /// Absolute byte range visible through this view.
  range: TextRange,
}

impl SyntaxText {
  /// Create a view at known node or token boundaries.
  pub(crate) const fn new(node: SyntaxNode, range: TextRange) -> Self {
    Self {
      node,
      range,
    }
  }

  /// Length in UTF-8 bytes.
  #[must_use]
  pub const fn len(&self) -> TextSize {
    self.range.len()
  }

  /// Whether this view covers zero bytes.
  #[must_use]
  pub const fn is_empty(&self) -> bool {
    self.range.is_empty()
  }

  /// Whether the character occurs in this view.
  #[must_use]
  pub fn contains_char(&self, character: char) -> bool {
    self.chunks().any(|chunk| chunk.contains(character))
  }

  /// First byte offset of a character relative to this view.
  #[must_use]
  pub fn find_char(&self, character: char) -> Option<TextSize> {
    let mut start = TextSize::default();
    for chunk in self.chunks() {
      if let Some((prefix, _)) = chunk.split_once(character) {
        return start.checked_add(TextSize::of(prefix));
      }
      start = start.checked_add(TextSize::of(chunk))?;
    }
    None
  }

  /// Character starting at a relative byte offset on a UTF-8 boundary.
  ///
  /// # Panics
  ///
  /// Panics when the offset or a visited chunk boundary splits a character.
  #[must_use]
  #[allow(
    clippy::panic,
    reason = "Upstream reserves None for a missing character and rejects offsets inside a UTF-8 code point."
  )]
  pub fn char_at(&self, offset: TextSize) -> Option<char> {
    self.try_char_at(offset).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Look up a character without conflating a split character with the end of the view.
  ///
  /// # Errors
  ///
  /// Reports the first non-character boundary encountered while reading this view.
  pub fn try_char_at(&self, offset: TextSize) -> Result<Option<char>, RangeError> {
    let mut remaining = usize::from(offset);
    for piece in self.checked_chunks(self.range.start()) {
      let chunk = piece?;
      if remaining < chunk.len() {
        let tail = chunk.get(remaining..).ok_or(RangeError::NotCharBoundary {
          offset,
        })?;
        return Ok(tail.chars().next());
      }
      remaining = remaining.saturating_sub(chunk.len());
    }
    Ok(None)
  }

  /// Select a subrange using offsets relative to this view.
  ///
  /// # Panics
  ///
  /// Panics for reversed or out-of-bounds ranges. As in upstream Rowan, a slice
  /// that splits a character fails only when the affected chunk is read.
  #[must_use]
  #[allow(
    clippy::needless_pass_by_value,
    reason = "Upstream accepts owned range expressions at the call site."
  )]
  #[allow(
    clippy::panic,
    reason = "Upstream rejects invalid byte bounds before returning a view."
  )]
  pub fn slice<R: SyntaxTextRange>(&self, range: R) -> Self {
    self.subrange(&range).unwrap_or_else(|error| panic!("{error}"))
  }

  /// Validate a subrange in the current view's byte coordinates.
  ///
  /// # Errors
  ///
  /// Reports reversed, out-of-bounds, and non-character boundaries in that order.
  pub fn try_slice<R: SyntaxTextRange + ?Sized>(&self, range: &R) -> Result<Self, RangeError> {
    let view = self.subrange(range)?;
    view.checked_chunks(self.range.start()).try_for_each(|piece| piece.map(drop))?;
    Ok(view)
  }

  /// Translate bounds without reading any token text.
  fn subrange<R: SyntaxTextRange + ?Sized>(&self, range: &R) -> Result<Self, RangeError> {
    let start = range.start().unwrap_or_default();
    let end = range.end().unwrap_or(self.len());
    if start > end {
      return Err(RangeError::ReversedRange {
        start,
        end,
      });
    }
    let requested = TextRange::new(start, end);
    if end > self.len() {
      return Err(RangeError::RangeOutOfBounds {
        requested,
        valid: TextRange::up_to(self.len()),
      });
    }
    let base = self.range.start();
    let absolute = requested.checked_add(base).ok_or(RangeError::OffsetArithmeticOverflow {
      base,
      delta: end,
    })?;
    Ok(Self::new(self.node.clone(), absolute))
  }

  /// Fold consecutive text chunks into an accumulator.
  ///
  /// # Errors
  ///
  /// Returns the first callback error and stops visiting chunks.
  pub fn try_fold_chunks<T, F, E>(&self, init: T, f: F) -> Result<T, E>
  where
    F: FnMut(T, &str) -> Result<T, E>,
  {
    self.chunks().try_fold(init, f)
  }

  /// Visit consecutive chunks until the callback fails.
  ///
  /// # Errors
  ///
  /// Returns the first error from the callback.
  pub fn try_for_each_chunk<F: FnMut(&str) -> Result<(), E>, E>(&self, mut f: F) -> Result<(), E> {
    self.try_fold_chunks((), move |(), chunk| f(chunk))
  }

  /// Visit every chunk in source order.
  pub fn for_each_chunk<F: FnMut(&str)>(&self, mut f: F) {
    match self.try_for_each_chunk(|chunk| {
      f(chunk);
      Ok::<(), Infallible>(())
    }) {
      Ok(()) => (),
      Err(void) => match void {},
    }
  }

  /// Upstream views allow arbitrary byte bounds until a consumer reads a split chunk.
  #[allow(
    clippy::panic,
    reason = "Upstream allows byte slices through UTF-8 and rejects them on first access to the split chunk."
  )]
  fn chunks(&self) -> impl Iterator<Item = &str> {
    self
      .checked_chunks(self.range.start())
      .map(|piece| piece.unwrap_or_else(|error| panic!("{error}")))
  }

  /// Read chunks with byte-boundary errors relative to the caller's view.
  fn checked_chunks(&self, base: TextSize) -> impl Iterator<Item = Result<&str, RangeError>> {
    let start = self.node.text_range().start();
    let visible = self.range;
    self
      .node
      .green()
      .chunks()
      .scan(start, move |position, text| {
        let span = TextRange::at(*position, TextSize::of(text));
        *position = span.end();
        (span.start() <= visible.end()).then_some((span, text))
      })
      .filter_map(move |(span, text)| {
        let clipped = visible.intersect(span)?;
        let selected = clipped.checked_sub(span.start())?;
        if let Some(piece) = text.get(ops::Range::<usize>::from(selected)) {
          return Some(Ok(piece));
        }
        let invalid = if text.is_char_boundary(usize::from(selected.start())) {
          clipped.end()
        } else {
          clipped.start()
        };
        Some(Err(RangeError::NotCharBoundary {
          offset: invalid.checked_sub(base)?,
        }))
      })
  }
}

impl fmt::Debug for SyntaxText {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Debug::fmt(&self.to_string(), f)
  }
}

impl fmt::Display for SyntaxText {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    self.try_for_each_chunk(|chunk| fmt::Display::fmt(chunk, f))
  }
}

impl From<SyntaxText> for String {
  fn from(text: SyntaxText) -> Self {
    text.to_string()
  }
}

impl PartialEq<str> for SyntaxText {
  fn eq(&self, rhs: &str) -> bool {
    self.chunks().try_fold(rhs, str::strip_prefix).is_some_and(str::is_empty)
  }
}

impl PartialEq<SyntaxText> for str {
  fn eq(&self, rhs: &SyntaxText) -> bool {
    rhs == self
  }
}

impl PartialEq<&'_ str> for SyntaxText {
  fn eq(&self, rhs: &&str) -> bool {
    self == *rhs
  }
}

impl PartialEq<SyntaxText> for &'_ str {
  fn eq(&self, rhs: &SyntaxText) -> bool {
    rhs == self
  }
}

impl PartialEq for SyntaxText {
  fn eq(&self, other: &Self) -> bool {
    if self.range.len() != other.range.len() {
      return false;
    }
    self.chunks().flat_map(str::bytes).eq(other.chunks().flat_map(str::bytes))
  }
}

impl Eq for SyntaxText {}

/// Relative bounds for a syntax text slice.
pub trait SyntaxTextRange {
  /// Inclusive start, or the beginning of the view.
  fn start(&self) -> Option<TextSize>;
  /// Exclusive end, or the end of the view.
  fn end(&self) -> Option<TextSize>;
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
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::SyntaxText;
  use crate::GreenNodeBuilder;
  use crate::RangeError;
  use crate::TextRange;
  use crate::TextSize;
  use crate::cursor::SyntaxNode;
  use crate::green::SyntaxKind;

  /// Two sequences of source chunks to compare.
  type Pair<'a> = (&'a [&'a str], &'a [&'a str]);

  /// Build one source token per requested chunk.
  fn build_tree(chunks: &[&str]) -> SyntaxNode {
    let mut builder = GreenNodeBuilder::new();
    builder.start_node(SyntaxKind(62));
    for &chunk in chunks {
      builder.token(SyntaxKind(92), chunk);
    }
    builder.finish_node();
    SyntaxNode::new_root(builder.finish())
  }

  #[test]
  fn test_text_equality() -> Result<(), PredicateFailure<(SyntaxText, SyntaxText)>> {
    let inputs: &[Pair<'_>] = &[
      (&[""], &[""]),
      (&["a"], &[""]),
      (&["a"], &["a"]),
      (&["abc"], &["def"]),
      (&["hello", "world"], &["hello", "world"]),
      (&["hellowo", "rld"], &["hell", "oworld"]),
      (&["hel", "lowo", "rld"], &["helloworld"]),
      (&["{", "abc", "}"], &["{", "123", "}"]),
      (&["{", "abc", "}", "{"], &["{", "123", "}"]),
      (&["{", "abc", "}"], &["{", "123", "}", "{"]),
      (&["{", "abc", "}ab"], &["{", "abc", "}", "ab"]),
      (&["\u{3bb}", "", "\u{754c}"], &["\u{3bb}\u{754c}"]),
    ];
    for &(left, right) in inputs {
      let first = left.concat();
      let second = right.concat();
      let equal = first == second;
      let views = (build_tree(left).text(), build_tree(right).text());
      ensure_that(
        views,
        "compare views and strings in either order regardless of chunk boundaries",
        |pair| {
          [
            pair.0 == pair.1,
            pair.1 == pair.0,
            pair.0 == second.as_str(),
            pair.1 == first.as_str(),
            first.as_str() == pair.1,
            second.as_str() == pair.0,
          ] == [equal; 6]
        },
      )
      .map(drop)?;
    }
    Ok(())
  }

  #[test]
  fn partial_views_clip_both_ends_and_rebase_following_slices() -> Result<(), PredicateFailure<(SyntaxText, String)>> {
    let view = build_tree(&["ab", "cd", "ef"]).text().slice(TextRange::new(1.into(), 5.into()));
    let mut pieces = Vec::new();
    view.for_each_chunk(|chunk| pieces.push(chunk.to_owned()));
    let owned = String::from(view.slice(..));
    ensure_that(
      (view, owned),
      "use relative bounds for nested views and preserve callback order",
      |pair| {
        let text = &pair.0;
        let full = text.slice(..);
        !full.is_empty()
          && full.contains_char('c')
          && !full.contains_char('a')
          && pieces == ["b", "cd", "e"]
          && pair.1 == "bcde"
          && full == pair.1.as_str()
          && text.slice(..TextSize::from(2)) == "bc"
          && text.slice(TextSize::from(2)..) == "de"
          && text.slice(2.into()..TextSize::from(2)).is_empty()
          && text.try_slice(&(..TextSize::from(5)))
            == Err(RangeError::RangeOutOfBounds {
              requested: TextRange::up_to(5.into()),
              valid:     TextRange::up_to(4.into()),
            })
          && text.char_at(4.into()).is_none()
          && text.find_char('d') == Some(2.into())
      },
    )
    .map(drop)
  }

  #[test]
  fn upstream_slice_defers_a_split_code_point_and_checked_access_reports_it() -> Result<(), PredicateFailure<SyntaxText>> {
    let source = build_tree(&["a", "\u{3bb}", "x"]).text();
    let split = source.slice(..TextSize::from(2));
    ensure_that(
      split,
      "byte views are lazy and checked slices validate even empty endpoints",
      |view| {
        view.len() == TextSize::from(2)
          && view.try_char_at(0.into()) == Ok(Some('a'))
          && view.try_char_at(1.into())
            == Err(RangeError::NotCharBoundary {
              offset: 2.into()
            })
          && source.try_slice(&(TextSize::from(2)..TextSize::from(2)))
            == Err(RangeError::NotCharBoundary {
              offset: 2.into()
            })
          && source.try_char_at(4.into()) == Ok(None)
          && source.try_char_at(5.into()) == Ok(None)
          && source.try_slice(&(..TextSize::from(5))).is_err()
      },
    )
    .map(drop)
  }

  #[test]
  fn slices_validate_utf8_offsets_and_stop_on_callback_error() -> Result<(), PredicateFailure<SyntaxText>> {
    let text = build_tree(&["a", "\u{3bb}", "\u{754c}", "z"]).text();
    let mut visited = Vec::new();
    let failure = text.try_for_each_chunk(|piece| {
      visited.push(piece.to_owned());
      if piece == "\u{3bb}" { Err(7) } else { Ok(()) }
    });
    ensure_that(text, "use byte offsets across tokens without splitting a character", |source| {
      source.find_char('\u{754c}') == Some(3.into())
        && source.find_char('q').is_none()
        && source.char_at(1.into()) == Some('\u{3bb}')
        && source.try_char_at(2.into())
          == Err(RangeError::NotCharBoundary {
            offset: 2.into()
          })
        && source
          .try_slice(&(1.into()..TextSize::from(6)))
          .is_ok_and(|slice| slice == "\u{3bb}\u{754c}" && slice.slice(2.into()..) == "\u{754c}")
        && source.try_slice(&(..TextSize::from(2)))
          == Err(RangeError::NotCharBoundary {
            offset: 2.into()
          })
        && source.try_slice(&(3.into()..TextSize::from(1)))
          == Err(RangeError::ReversedRange {
            start: 3.into(),
            end:   1.into(),
          })
        && failure == Err(7)
        && visited == ["a", "\u{3bb}"]
    })
    .map(drop)
  }
}
