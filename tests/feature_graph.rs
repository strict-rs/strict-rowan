//! Dev-target feature-graph contracts.

#[cfg(test)]
mod tests {
  use std::io::Cursor;

  use serde_json::Value;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  /// Native parser results for the valid and malformed reader inputs.
  type ReaderResults = [serde_json::Result<Value>; 2];

  /// Prove that dev targets activate `serde_json`'s reader-backed `std` surface.
  #[test]
  fn serde_json_std_supports_reader_backed_dev_tests() -> Result<(), PredicateFailure<ReaderResults>> {
    let input = Cursor::new(br#"{"rowan":"strict"}"#);
    let malformed = Cursor::new(br#"{"rowan":}"#);
    ensure_that(
      [
        serde_json::from_reader::<_, Value>(input),
        serde_json::from_reader::<_, Value>(malformed),
      ],
      "reader-backed JSON parsing must preserve valid payloads and reject malformed input",
      |results| {
        let [ref parsed, ref rejected] = *results;
        parsed
          .as_ref()
          .is_ok_and(|document| document.get("rowan").and_then(Value::as_str) == Some("strict"))
          && rejected.is_err()
      },
    )
    .map(drop)
  }
}
