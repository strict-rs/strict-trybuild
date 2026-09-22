//! Self-hosted integration test.
//!
//! Runs trybuild against its own `tests/ui/*.rs` fixtures. The fixtures
//! deliberately pair files with mismatched expectations (for example a passing
//! file registered as `compile_fail`), so a successful run of this harness is
//! one where [`TestCases::run`](trybuild::TestCases::run) reports an error. The
//! default test re-execs one ignored child through
//! `strict_test_support::capture_ignored_test`, keeping `run`'s terminal report
//! captured instead of leaking into the parent `cargo test` output.

#[cfg(test)]
mod tests {
  /// Complete terminal runner outcome on assertion failure.
  type RunFailure = Box<PredicateFailure<Result<(), trybuild::TryBuildError>>>;
  /// Native captured executable and process failure.
  type CaptureFailure = Box<PredicateFailure<Result<CapturedBinary, TestFailure>>>;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::TestFailure;
  use strict_test_support::capture_ignored_test;
  use strict_test_support::ensure_that;

  /// Re-execs the terminal-rendering self-test and asserts its report is captured.
  #[test]
  fn test() -> Result<(), CaptureFailure> {
    let capture_result = capture_ignored_test("tests::self_hosted_run_reports_expected_failures_child");
    ensure_that(
      capture_result,
      "self-hosted failures render every expected fixture, explanation, and captured stream",
      |checked_outcome| {
        checked_outcome.as_ref().is_ok_and(|captured| {
          captured.output.status.success()
            && [
              "tests/ui/print-stdout.rs",
              "STDOUT:",
              "Chars(['S', 'T', 'D', 'O', 'U', 'T'])",
              "tests/ui/print-stderr.rs",
              "STDERR:",
              "Chars(['S', 'T', 'D', 'E', 'R', 'R'])",
              "tests/ui/run-pass-3.rs",
              "Expected test case to fail to compile, but it succeeded.",
              "tests/ui/run-fail.rs",
              "Test case failed at runtime.",
            ]
            .into_iter()
            .all(|needle| String::from_utf8_lossy(&captured.output.stderr).contains(needle))
        })
      },
    )
    .map(drop)
    .map_err(Box::new)
  }

  /// Runs the full self-hosted suite through `TestCases::run`.
  #[test]
  #[ignore = "driven by tests::test via capture_ignored_test; a direct run intentionally exercises trybuild's terminal renderer in-process"]
  fn self_hosted_run_reports_expected_failures_child() -> Result<(), RunFailure> {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/run-pass-0.rs");
    cases.pass("tests/ui/print-stdout.rs");
    cases.pass("tests/ui/run-pass-1.rs");
    cases.pass("tests/ui/print-stderr.rs");
    cases.pass("tests/ui/run-pass-2.rs");
    cases.pass("tests/ui/print-both.rs");
    cases.pass("tests/ui/run-pass-4.rs");
    cases.compile_fail("tests/ui/run-pass-3.rs");
    cases.pass("tests/ui/run-pass-5.rs");
    cases.pass("tests/ui/compile-fail-0.rs");
    cases.pass("tests/ui/run-pass-6.rs");
    cases.pass("tests/ui/run-pass-7.rs");
    cases.pass("tests/ui/run-pass-8.rs");
    cases.compile_fail("tests/ui/compile-fail-1.rs");
    cases.pass("tests/ui/run-fail.rs");
    cases.pass("tests/ui/run-pass-9.rs");
    cases.compile_fail("tests/ui/compile-fail-2.rs");
    cases.compile_fail("tests/ui/compile-fail-3.rs");

    // This self-test deliberately registers files with mismatched expectations
    // (e.g. a passing file as `compile_fail`), so the run is expected to fail.
    ensure_that(cases.run(), "self-hosted fixtures intentionally include failures", Result::is_err)
      .map(drop)
      .map_err(Box::new)
  }
}
