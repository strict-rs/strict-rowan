//! Working lists that report a failed allocation as a typed error.

use crate::GreenError;

/// Append one entry after reserving room for it.
pub(in crate::internal) fn try_push<Entry>(list: &mut Vec<Entry>, entry: Entry) -> Result<(), GreenError> {
  list.try_reserve(1)?;
  list.push(entry);
  Ok(())
}

/// Append every entry. Entries appended before a failure stay in the list.
pub(in crate::internal) fn try_extend<Entry>(list: &mut Vec<Entry>, entries: impl IntoIterator<Item = Entry>) -> Result<(), GreenError> {
  let mut remaining = entries.into_iter();
  list.try_reserve(remaining.size_hint().0)?;
  remaining.try_for_each(|entry| try_push(list, entry))
}

/// Collect every entry into a new list.
pub(in crate::internal) fn try_collect<Entry>(entries: impl IntoIterator<Item = Entry>) -> Result<Vec<Entry>, GreenError> {
  let mut list = Vec::new();
  try_extend(&mut list, entries)?;
  Ok(list)
}

#[cfg(test)]
mod tests {
  /// Native collection result retained on both sides of a comparison.
  type Collected = Result<Vec<u8>, GreenError>;

  use std::iter;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::ensure_eq;

  use super::try_collect;
  use crate::GreenError;

  #[test]
  fn collection_preserves_order_when_the_size_hint_is_too_small() -> Result<(), ComparisonFailure<Collected, Collected>> {
    let mut remaining = [1_u8, 2, 3].into_iter();
    ensure_eq(
      try_collect(iter::from_fn(move || remaining.next())),
      Ok(vec![1, 2, 3]),
      "an iterator that reports no lower bound must still be collected in order",
    )
    .map(drop)
  }

  #[test]
  fn collection_reports_the_native_capacity_failure() -> Result<(), ComparisonFailure<Collected, Collected>> {
    ensure_eq(
      try_collect(iter::repeat(0_u8)),
      Vec::<u8>::new()
        .try_reserve(usize::MAX)
        .map(|()| Vec::new())
        .map_err(GreenError::StorageReservationFailed),
      "an endless iterator must return the standard library's reservation error",
    )
    .map(drop)
  }
}
