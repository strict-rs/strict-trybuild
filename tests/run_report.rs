//! Integration coverage for terminal-rendered setup and no-test reports.
//!
//! Each case re-execs an ignored child so [`TestCases::run`](trybuild::TestCases::run)
//! can render to stderr while the parent asserts the captured text.

#[cfg(test)]
mod tests {
  /// Complete terminal runner outcome on assertion failure.
  type RunFailure = Box<PredicateFailure<Result<(), trybuild::TryBuildError>>>;
  use strict_standard::EnvironmentChange;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::capture_ignored_test_with;
  use strict_test_support::ensure_that;

  /// Complete captures and the metadata-failure fixture that owns their paths.
  type ReportObservations = (TempDir, [Result<CapturedBinary, TestFailure>; 3]);

  /// Fixture and rendered-report failures remain distinct typed causes.
  #[derive(Debug, thiserror::Error)]
  enum ReportError {
    /// Temporary workspace preparation failed.
    #[error(transparent)]
    Fixture(#[from] TestFailure),
    /// Captured report behavior did not match the contract.
    #[error(transparent)]
    Reports(#[from] Box<PredicateFailure<ReportObservations>>),
  }

  #[test]
  fn run_reports_env_empty_and_metadata_setup_failures() -> Result<(), ReportError> {
    let invalid = capture_ignored_test_with("tests::invalid_trybuild_value_child", |request| {
      request.environment.push(EnvironmentChange::Set {
        name:  "TRYBUILD".into(),
        value: "later".into(),
      });
    });
    let no_cases = capture_ignored_test_with("tests::no_cases_child", |request| {
      request.environment.push(EnvironmentChange::Remove {
        name: "TRYBUILD".into()
      });
    });
    let fixture = TempDir::new("run-report-metadata")?;
    let metadata = capture_ignored_test_with("tests::metadata_failure_child", |request| {
      request.current_dir = Some(fixture.path().to_path_buf());
      request.environment.push(EnvironmentChange::Remove {
        name: "CARGO_MANIFEST_DIR".into(),
      });
    });

    ensure_that(
      (fixture, [invalid, no_cases, metadata]),
      "setup failures and empty runs retain their captured reports",
      |observation| {
        let checked_outcomes = &observation.1;

        matches!(checked_outcomes, [Ok(captured_invalid), Ok(captured_no_cases), Ok(captured_metadata)]
        if captured_invalid.output.status.success() && captured_no_cases.output.status.success() && captured_metadata.output.status.success()
        && String::from_utf8_lossy(&captured_invalid.output.stderr).contains("unrecognized value of TRYBUILD")
        && String::from_utf8_lossy(&captured_invalid.output.stderr).contains("\"verify\", \"wip\", \"overwrite\"")
        && String::from_utf8_lossy(&captured_no_cases.output.stderr).contains("There are no trybuild tests enabled yet.")
        && String::from_utf8_lossy(&captured_metadata.output.stderr).contains("ERROR")
        && String::from_utf8_lossy(&captured_metadata.output.stderr).contains("failed to read cargo metadata"))
      },
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }

  #[test]
  #[ignore = "driven by run_reports_env_empty_and_metadata_setup_failures via capture_ignored_test_with"]
  fn invalid_trybuild_value_child() -> Result<(), RunFailure> {
    let cases = trybuild::TestCases::new();
    ensure_that(cases.run(), "invalid trybuild value child", Result::is_err)
      .map(drop)
      .map_err(Box::new)
  }

  #[test]
  #[ignore = "driven by run_reports_env_empty_and_metadata_setup_failures via capture_ignored_test_with"]
  fn no_cases_child() -> Result<(), RunFailure> {
    let cases = trybuild::TestCases::new();
    ensure_that(cases.run(), "no cases child", Result::is_ok)
      .map(drop)
      .map_err(Box::new)
  }

  #[test]
  #[ignore = "driven by run_reports_env_empty_and_metadata_setup_failures via capture_ignored_test_with"]
  fn metadata_failure_child() -> Result<(), RunFailure> {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/metadata-placeholder.rs");
    ensure_that(cases.run(), "metadata failure child", Result::is_err)
      .map(drop)
      .map_err(Box::new)
  }
}
