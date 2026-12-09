//! Compact immutable green tokens.

use std::fmt;
use std::hash::Hasher;
use std::ptr;

use countme::Count;
use ecow::EcoString;
use triomphe::AllocError;
use triomphe::Arc;
use triomphe::HeaderSlice;

use crate::TextSize;
use crate::internal::debug;
use crate::internal::debug::DebugTarget;
use crate::internal::green::GreenError;
use crate::internal::green::SyntaxKind;
use crate::internal::green::text_size_from_usize;

/// Exact token text. The byte length alone selects the variant, so equal texts use equal variants.
#[derive(PartialEq, Eq, Hash)]
enum TokenText {
  /// Short text stored inside the token's own allocation.
  Inline(EcoString),
  /// Longer text stored in a second allocation.
  Shared(Arc<HeaderSlice<(), str>>),
}

impl TokenText {
  /// Store `text` inline when it fits, or report a failed allocation.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor chooses between inline and separately allocated text."
  )]
  fn new(text: &str) -> Result<Self, AllocError> {
    EcoString::try_inline(text).map_or_else(
      || Arc::try_from_header_and_str((), text).map(Self::Shared),
      |inline| Ok(Self::Inline(inline)),
    )
  }

  /// Borrow the exact text.
  fn as_str(&self) -> &str {
    match *self {
      Self::Inline(ref text) => text.as_str(),
      Self::Shared(ref text) => &text.slice,
    }
  }
}

/// Shared token allocation contents.
#[derive(PartialEq, Eq, Hash)]
struct GreenTokenPayload {
  /// Raw token kind.
  kind:     SyntaxKind,
  /// Compact UTF-8 token text.
  text:     TokenText,
  /// UTF-8 byte length of `text`, checked when the token was created.
  text_len: TextSize,
  /// Allocation accounting marker.
  _count:   Count<GreenToken>,
}

/// A leaf in an immutable green syntax tree.
#[derive(Clone, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct GreenToken {
  /// Shared token payload.
  payload: Arc<GreenTokenPayload>,
}

impl GreenToken {
  /// Create a token after validating its UTF-8 byte length.
  ///
  /// # Errors
  ///
  /// Returns [`GreenError::TokenTextTooLong`] when `text` cannot be represented by `TextSize`, or
  /// [`GreenError::AllocationFailed`] when the text or the shared payload cannot be allocated.
  #[allow(
    clippy::single_call_fn,
    reason = "This public constructor checks the text length before it allocates the token."
  )]
  pub fn new(kind: SyntaxKind, text: &str) -> Result<Self, GreenError> {
    let text_len = text_size_from_usize(text.len())?;
    TokenText::new(text)
      .and_then(|stored_text| {
        Arc::try_new(GreenTokenPayload {
          kind,
          text: stored_text,
          text_len,
          _count: Count::new(),
        })
      })
      .map(|payload| Self {
        payload,
      })
      .map_err(|AllocError| GreenError::AllocationFailed)
  }

  /// Return this token's raw syntax kind.
  #[allow(clippy::single_call_fn, reason = "This public method returns the token's kind.")]
  #[must_use]
  pub fn kind(&self) -> SyntaxKind {
    self.payload.kind
  }

  /// Borrow this token's exact UTF-8 text.
  #[must_use]
  pub fn text(&self) -> &str {
    self.payload.text.as_str()
  }

  /// Return this token's UTF-8 byte length.
  #[allow(
    clippy::single_call_fn,
    reason = "This public method returns the length that was checked when the token was created."
  )]
  #[must_use]
  pub fn text_len(&self) -> TextSize {
    self.payload.text_len
  }

  /// Test whether two tokens share the same allocation.
  #[must_use]
  pub fn ptr_eq(&self, other: &Self) -> bool {
    Arc::ptr_eq(&self.payload, &other.payload)
  }

  /// Hash the token allocation identity rather than its contents.
  #[allow(
    clippy::single_call_fn,
    reason = "SyntaxToken uses this method to hash its green token by allocation."
  )]
  pub(in crate::internal) fn hash_identity<HasherType: Hasher>(&self, state: &mut HasherType) {
    ptr::hash(Arc::as_ptr(&self.payload), state);
  }
}

impl fmt::Debug for GreenToken {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    debug::write(DebugTarget::GreenToken(self), formatter)
  }
}

impl fmt::Display for GreenToken {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    fmt::Display::fmt(self.text(), formatter)
  }
}

#[cfg(test)]
mod tests {
  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<crate::GreenError>),
    /// Native length conversion assertion or fixture failure.
    #[error(transparent)]
    LengthConversion(#[from] ResultFailure<TryFromIntError>),
    /// Native kind assertion or fixture failure.
    #[error(transparent)]
    Kind(#[from] ComparisonFailure<SyntaxKind, SyntaxKind>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] ComparisonFailure<GreenToken, GreenToken>),
    /// Native hash assertion or fixture failure.
    #[error(transparent)]
    Hash(#[from] ComparisonFailure<u64, u64>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native shared assertion or fixture failure.
    #[error(transparent)]
    Shared(#[from] PredicateFailure<(GreenToken, GreenToken)>),
  }

  use std::hash::Hash;
  use std::num::TryFromIntError;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ne;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_that;

  use super::GreenToken;
  use crate::SyntaxKind;
  use crate::TextSize;
  use crate::internal::test_support::ensure_one_word;
  use crate::internal::test_support::ensure_same_hash;

  /// Construct a green token through its real fallible API.
  fn token(kind: u16, text: &str) -> Result<GreenToken, ResultFailure<crate::GreenError>> {
    ensure_ok(GreenToken::new(SyntaxKind(kind), text), "the green token must allocate")
  }

  #[test]
  fn token_handles_preserve_compact_and_shared_text_contracts() -> Result<(), TestError> {
    for text in ["", "short", "a token text long enough to spill", "a\u{3b2}\u{1f642}"] {
      let green = token(7, text)?;
      ensure_eq(green.kind(), SyntaxKind(7), "the token kind must remain exact").map(drop)?;
      ensure_eq(green.text().to_owned(), text.to_owned(), "the token text must remain exact").map(drop)?;
      let expected_len = ensure_ok(TextSize::try_from(text.len()), "the fixture length must fit")?;
      ensure_eq(green.text_len(), expected_len, "the token length must count UTF-8 bytes").map(drop)?;
      ensure_eq(green.to_string(), text.to_owned(), "token display must preserve text").map(drop)?;
    }
    Ok(())
  }

  #[test]
  fn token_identity_is_distinct_from_structural_equality() -> Result<(), TestError> {
    let first = token(1, "same")?;
    let shared = first.clone();
    let separate = token(1, "same")?;
    let different_kind = token(2, "same")?;
    let different_text = token(1, "different")?;

    ensure_that(
      (first.clone(), shared.clone()),
      "cloning a token handle must retain allocation identity",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_that(
      (first.clone(), separate.clone()),
      "separate equal tokens must retain distinct allocations",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_eq(first.clone(), separate.clone(), "separate equal tokens must compare structurally").map(drop)?;
    ensure_ne(first.clone(), different_kind, "different kinds must compare unequal").map(drop)?;
    ensure_ne(first.clone(), different_text, "different text must compare unequal").map(drop)?;
    ensure_eq(
      format!("{first:?}"),
      "GreenToken { kind: SyntaxKind(1), text: \"same\" }".to_owned(),
      "token debug output must expose stable semantic metadata",
    )
    .map(drop)?;

    ensure_same_hash(
      &first,
      &separate,
      Hash::hash,
      "structurally equal tokens must produce equal structural hashes",
    )
    .map(drop)?;
    ensure_same_hash(
      &first,
      &shared,
      GreenToken::hash_identity,
      "cloned token handles must produce equal allocation-identity hashes",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn long_tokens_compare_and_hash_by_text() -> Result<(), TestError> {
    let first = token(1, "a token text long enough to spill")?;
    let separate = token(1, "a token text long enough to spill")?;
    let different = token(1, "a token text long enough to differ")?;
    ensure_eq(first.clone(), separate.clone(), "separate long tokens must compare by text").map(drop)?;
    ensure_ne(first.clone(), different, "different long texts must compare unequal").map(drop)?;
    ensure_same_hash(
      &first,
      &separate,
      Hash::hash,
      "equal long tokens must produce equal structural hashes",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn token_handle_remains_one_machine_word() -> Result<(), TestError> {
    ensure_one_word::<GreenToken>("a green token handle must remain one machine word")
      .map(drop)
      .map_err(TestError::from)
  }
}
