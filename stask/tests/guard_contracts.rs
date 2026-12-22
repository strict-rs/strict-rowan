//! Guard contracts of the built `stask` extension runner.

#[cfg(test)]
/// Exit-code and stream contracts of `stask x` as a direct caller and as `just x` runs it.
mod tests {
  use std::convert::Infallible;
  use std::path::Path;

  use strict_standard::EnvironmentChange;
  use strict_test_support::BinaryCaptureError;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::capture_binary_with;
  use strict_test_support::ensure_that;

  /// One captured `stask x` run, or the failure to prepare or run it.
  type Run = Result<CapturedBinary, BinaryCaptureError<Infallible>>;

  /// Run `stask x` outside CI, with the `just` guard variable set or removed.
  fn extension_run(guard: Option<&str>) -> Run {
    capture_binary_with(Path::new(env!("CARGO_BIN_EXE_stask")), &["x"], |request| {
      request.environment.extend([
        EnvironmentChange::Remove {
          name: "CI".into()
        },
        guard.map_or_else(
          || EnvironmentChange::Remove {
            name: "STASK_VIA_JUST".into(),
          },
          |signal| EnvironmentChange::Set {
            name:  "STASK_VIA_JUST".into(),
            value: signal.into(),
          },
        ),
      ]);
      Ok(())
    })
  }

  /// Whether a run printed nothing, exited one, and ended its diagnostics with `ending`.
  fn refused_with(run: &Run, ending: &str) -> bool {
    run.as_ref().is_ok_and(|captured| {
      captured.output.status.code() == Some(1)
        && captured.output.stdout.is_empty()
        && String::from_utf8_lossy(&captured.output.stderr).ends_with(ending)
    })
  }

  #[test]
  fn direct_invocation_is_refused_and_the_guarded_runner_reports_the_empty_registry() -> Result<(), Box<PredicateFailure<Run>>> {
    ensure_that(
      extension_run(None),
      "outside CI and without the `just` guard, the runner refuses direct invocation on standard error and exits one",
      |run| {
        refused_with(
          run,
          "direct `stask x` invocation is disabled; run `just x` instead (CI bypass: set CI=1)\n",
        )
      },
    )
    .map(drop)
    .map_err(Box::new)?;
    ensure_that(
      extension_run(Some("1")),
      "run the way `just x` runs it, the runner reaches this repository's intentionally empty registry and exits one",
      |run| refused_with(run, "no repository-specific extension commands are registered\n"),
    )
    .map(drop)
    .map_err(Box::new)
  }
}
