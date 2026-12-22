//! Shared example-language conversion declarations and tests.

/// Define one example kind enum and language from a single ordered declaration.
///
/// A kind's raw value is its zero-based position in the declaration. The enum and the positions
/// come from the same repetition, so a missing kind is impossible. The sentinel keeps the
/// conversion total if a declaration ever exceeds the representable raw-kind space.
macro_rules! define_language {
  ($language:ident, $kind:ident, $fallback:ident, [$($variant:ident),+ $(,)?]) => {
    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    enum $kind {
      $($variant),+
    }

    impl std::fmt::Display for $kind {
      fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match *self {
          $(Self::$variant => stringify!($variant)),+
        })
      }
    }

    impl From<$kind> for rowan::SyntaxKind {
      fn from(kind: $kind) -> Self {
        [$($kind::$variant),+]
          .into_iter()
          .position(|candidate| candidate == kind)
          .and_then(|index| u16::try_from(index).ok())
          .map_or(Self(u16::MAX), Self)
      }
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
    struct $language;

    impl rowan::Language for $language {
      type Kind = $kind;

      fn kind_from_raw(raw: rowan::SyntaxKind) -> Self::Kind {
        [$($kind::$variant),+].get(usize::from(raw.0)).copied().unwrap_or($kind::$fallback)
      }

      fn kind_to_raw(kind: Self::Kind) -> rowan::SyntaxKind {
        kind.into()
      }
    }

    #[cfg(test)]
    impl $crate::language_support::DeclaredLanguage for $language {
      const DECLARED_KINDS: &'static [Self::Kind] = &[$($kind::$variant),+];
      const FALLBACK: Self::Kind = $kind::$fallback;
    }
  };
}

pub(crate) use define_language;

/// Share the typed syntax assertions and language checks across example parsers.
#[cfg(test)]
macro_rules! parser_tests {
  ($language:ty, $kind:ty, $($specific:tt)*) => {
    /// The complete assertion or fixture failure for this example.
    #[derive(Debug, thiserror::Error)]
    enum TestError {
      /// The parser omitted a node.
      #[error(transparent)]
      Node(#[from] strict_test_support::OptionFailure<rowan::SyntaxNode<$language>>),
      /// The parser omitted a token.
      #[error(transparent)]
      Token(#[from] strict_test_support::OptionFailure<rowan::SyntaxToken<$language>>),
      /// Source text changed.
      #[error(transparent)]
      Text(#[from] strict_test_support::ComparisonFailure<String, String>),
      /// Unexpected syntax kind.
      #[error(transparent)]
      Kind(#[from] strict_test_support::ComparisonFailure<$kind, $kind>),
      /// Unexpected number of children.
      #[error(transparent)]
      Count(#[from] strict_test_support::ComparisonFailure<usize, usize>),
      $($specific)*
    }

    #[test]
    fn language_maps_unknown_raw_kinds_to_error() -> Result<(), strict_test_support::PredicateFailure<Vec<($kind, $kind)>>> {
      $crate::language_support::verify_language::<$language>().map(drop)
    }
  };
}

#[cfg(test)]
pub(crate) use parser_tests;

/// Test metadata generated from the same declaration as an example language.
#[cfg(test)]
pub(crate) trait DeclaredLanguage: rowan::Language
where
  Self::Kind: 'static,
{
  /// Complete declared kind set.
  const DECLARED_KINDS: &'static [Self::Kind];
  /// Recovery kind for unknown raw values.
  const FALLBACK: Self::Kind;
}

/// Validate unknown-kind recovery and round trips for one example language.
#[cfg(test)]
pub(crate) fn verify_language<LanguageType>() -> Result<
  Vec<(LanguageType::Kind, LanguageType::Kind)>,
  strict_test_support::PredicateFailure<Vec<(LanguageType::Kind, LanguageType::Kind)>>,
>
where
  LanguageType: DeclaredLanguage,
  LanguageType::Kind: 'static,
{
  let mut outcomes = vec![(LanguageType::kind_from_raw(rowan::SyntaxKind(u16::MAX)), LanguageType::FALLBACK)];
  for kind in LanguageType::DECLARED_KINDS.iter().copied() {
    outcomes.push((LanguageType::kind_from_raw(LanguageType::kind_to_raw(kind)), kind));
  }
  strict_test_support::ensure_that(
    outcomes,
    "unknown kinds must use the fallback and every declared kind must round-trip",
    |observations| observations.iter().all(|(actual, expected)| actual == expected),
  )
}
