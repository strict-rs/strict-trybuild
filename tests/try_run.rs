//! Integration tests for the typed, terminal-free [`TestCases::try_run`] core.
//!
//! [`try_run`](trybuild::TestCases::try_run) returns every fixture's outcome as
//! data (never printing). The default test re-execs one ignored child through
//! `strict_test_support::capture_ignored_test`, so the same `try_run` execution
//! proves both typed outcomes and terminal silence.

#[cfg(test)]
mod tests {
  /// Native captured executable and process failure.
  type CaptureFailure = Box<PredicateFailure<Result<CapturedBinary, TestFailure>>>;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::TestFailure;
  use strict_test_support::capture_ignored_test;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_that;

  /// The standard output from the case that writes to both streams.
  const PASS_STDOUT: &str = "Chars(['S', 'T', 'D', 'O', 'U', 'T'])";
  /// The standard error from the same passing case.
  const PASS_STDERR: &str = "Chars(['S', 'T', 'D', 'E', 'R', 'R'])";

  /// Setup and report assertions retain the native compiler outcome.
  #[derive(Debug, thiserror::Error)]
  enum RunError {
    /// Project setup failed before a report was produced.
    #[error(transparent)]
    Setup(#[from] ResultFailure<trybuild::TryBuildError>),
    /// The complete report failed a behavioral check.
    #[error(transparent)]
    Report(#[from] Box<PredicateFailure<trybuild::Report>>),
  }

  /// Check that a passing program's streams are available as separate typed payloads.
  #[allow(
    clippy::single_call_fn,
    reason = "stream validation asserts a passing case's captured payload independently of the outer runner's terminal silence"
  )]
  fn verify_pass_streams(report: trybuild::Report) -> Result<trybuild::Report, Box<PredicateFailure<trybuild::Report>>> {
    ensure_that(
      report,
      "the passing program returns both streams in its typed case report",
      |checked| {
        matches!(outcome_of(checked, "print-both.rs"), Some(&Ok(trybuild::Outcome::Passed(ref detail)))
          if detail.stdout.trim_end() == PASS_STDOUT && detail.stderr.trim_end() == PASS_STDERR)
      },
    )
    .map_err(Box::new)
  }

  /// The recorded outcome of the case whose path ends with `file`, if present.
  fn outcome_of<'a>(report: &'a trybuild::Report, file: &str) -> Option<&'a Result<trybuild::Outcome, trybuild::TryBuildError>> {
    report
      .cases
      .iter()
      .find(|case| case.path.ends_with(file))
      .map(|case| &case.outcome)
  }

  /// Asserts each fixture in the mixed suite resolved to its expected typed
  /// outcome variant — the both-polarity coverage of every outcome.
  #[allow(
    clippy::single_call_fn,
    reason = "the typed-outcome taxonomy assertion keeps every success and failure polarity in one exhaustive behavioral contract"
  )]
  fn verify_outcome_polarities(report: trybuild::Report) -> Result<trybuild::Report, Box<PredicateFailure<trybuild::Report>>> {
    ensure_that(
      report,
      "every registered fixture retains its expected typed outcome",
      |checked_report| {
        (matches!(
          outcome_of(checked_report, "compile-fail-2.rs"),
          Some(&Ok(trybuild::Outcome::Passed(_)))
        )) && (matches!(
          outcome_of(checked_report, "try-run-mismatch.rs"),
          Some(&Err(trybuild::TryBuildError::Diagnostics(trybuild::DiagnosticsError::Mismatch(_)))),
        )) && (matches!(
          outcome_of(checked_report, "compile-fail-0.rs"),
          Some(&Err(trybuild::TryBuildError::Diagnostics(
            trybuild::DiagnosticsError::SnapshotMissing { .. }
          ))),
        )) && (matches!(
          outcome_of(checked_report, "run-pass-0.rs"),
          Some(&Err(trybuild::TryBuildError::Diagnostics(
            trybuild::DiagnosticsError::ShouldNotHaveCompiled(_)
          ))),
        )) && (matches!(outcome_of(checked_report, "run-pass-1.rs"), Some(&Ok(trybuild::Outcome::Passed(_)))))
          && (matches!(
            outcome_of(checked_report, "compile-fail-1.rs"),
            Some(&Err(trybuild::TryBuildError::Build(trybuild::BuildError::CompileFailed(_)))),
          ))
          && (matches!(
            outcome_of(checked_report, "run-fail.rs"),
            Some(&Err(trybuild::TryBuildError::Runner(trybuild::RunnerError::RunFailed(_)))),
          ))
      },
    )
    .map_err(Box::new)
  }

  /// Asserts the mismatch carries both sides of the diff as data, not printed.
  #[allow(
    clippy::single_call_fn,
    reason = "mismatch payload validation is the independent contract proving expected and actual diagnostics are returned as data"
  )]
  fn verify_mismatch_diff(report: trybuild::Report) -> Result<trybuild::Report, Box<PredicateFailure<trybuild::Report>>> {
    ensure_that(
      report,
      "mismatch reports retain expected and actual compiler output",
      |checked_report| {
        matches!(outcome_of(checked_report, "try-run-mismatch.rs"), Some(&Err(trybuild::TryBuildError::Diagnostics(
        trybuild::DiagnosticsError::Mismatch(ref detail)))) if !detail.expected.is_empty() && detail.actual.contains("the real message"))
      },
    )
    .map_err(Box::new)
  }

  /// Runs the full typed-outcome suite as a captured child.
  #[test]
  #[ignore = "driven by try_run_reports_typed_outcomes_without_terminal_output via capture_ignored_test"]
  fn try_run_reports_typed_outcomes_child() -> Result<(), RunError> {
    // A mixed pass + compile_fail suite, exercising the per-test path and
    // every outcome variant in one run.
    let mut cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/compile-fail-2.rs"); // matching snapshot -> Passed
    cases.compile_fail("tests/ui/try-run-mismatch.rs"); // stale snapshot -> Mismatch
    cases.compile_fail("tests/ui/compile-fail-0.rs"); // no snapshot, Verify -> SnapshotMissing
    cases.compile_fail("tests/ui/run-pass-0.rs"); // compiles -> ShouldNotHaveCompiled
    cases.pass("tests/ui/run-pass-1.rs"); // compiles and runs -> Passed
    cases.pass("tests/ui/print-both.rs");
    cases.pass("tests/ui/compile-fail-1.rs"); // fails to build -> CompileFailed
    cases.pass("tests/ui/run-fail.rs"); // runs but panics -> RunFailed

    let report = ensure_ok(cases.try_run(trybuild::Update::Verify), "try_run sets up the throwaway project")?;

    verify_outcome_polarities(report)
      .and_then(verify_mismatch_diff)
      .and_then(verify_pass_streams)
      .map(drop)
      .map_err(Into::into)
  }

  /// Re-execs the typed-outcome child and proves `try_run` stays terminal-free.
  #[test]
  fn try_run_reports_typed_outcomes_without_terminal_output() -> Result<(), CaptureFailure> {
    ensure_that(
      capture_ignored_test("tests::try_run_reports_typed_outcomes_child"),
      "typed-outcome execution succeeds without terminal output",
      |checked_outcome| {
        checked_outcome.as_ref().is_ok_and(|captured| {
          let stdout = String::from_utf8_lossy(&captured.output.stdout);
          captured.output.status.success()
            && captured.output.stderr.is_empty()
            && [PASS_STDOUT, PASS_STDERR].into_iter().all(|marker| !stdout.contains(marker))
        })
      },
    )
    .map(drop)
    .map_err(Box::new)
  }
}
