//! Dev-target feature-graph contracts.

use std::io::Cursor;

use strict_test_support::PredicateFailure;
use strict_test_support::ensure_that;

/// Native parser results for the valid and malformed reader inputs.
type ReaderResults = [serde_json::Result<serde_json::Value>; 2];

/// Prove that dev targets activate `serde_json`'s reader-backed `std` surface.
#[test]
fn serde_json_std_supports_reader_backed_dev_tests() -> Result<(), PredicateFailure<ReaderResults>> {
  let input = Cursor::new(br#"{"rowan":"strict"}"#);
  let malformed = Cursor::new(br#"{"rowan":}"#);
  ensure_that(
    [
      serde_json::from_reader::<_, serde_json::Value>(input),
      serde_json::from_reader::<_, serde_json::Value>(malformed),
    ],
    "reader-backed JSON parsing must preserve valid payloads and reject malformed input",
    |[parsed, rejected]| {
      parsed
        .as_ref()
        .is_ok_and(|value| value.get("rowan").and_then(serde_json::Value::as_str) == Some("strict"))
        && rejected.is_err()
    },
  )
  .map(drop)
}
