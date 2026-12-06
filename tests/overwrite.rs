//! Integration coverage for overwrite-mode and the all-`compile_fail` batched
//! runner path.

#[cfg(test)]
mod tests {
  use std::fs;
  use std::io;
  use std::path::Path;
  use std::path::PathBuf;

  use strict_test_support::PredicateFailure;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_that;

  /// Reports, snapshot reads, and the workspace that owns the generated files.
  type OverwriteObservation = (
    TempDir,
    Result<trybuild::Report, trybuild::TryBuildError>,
    Result<trybuild::Report, trybuild::TryBuildError>,
    [PathBuf; 4],
    [io::Result<String>; 3],
  );

  /// Fixture failures and complete overwrite observations remain typed.
  #[derive(Debug, thiserror::Error)]
  enum OverwriteError {
    #[error(transparent)]
    Fixture(#[from] TestFailure),
    #[error(transparent)]
    Observation(#[from] Box<PredicateFailure<OverwriteObservation>>),
  }

  fn write_compile_fail(path: &Path, body: &str) -> Result<(), TestFailure> {
    fs::write(path, body).map_err(|source| TestFailure::Io {
      context: "compile-fail fixture can be written",
      source,
    })
  }

  fn outcome_of<'a>(report: &'a trybuild::Report, path: &Path) -> Option<&'a Result<trybuild::Outcome, trybuild::TryBuildError>> {
    report.cases.iter().find(|case| case.path == path).map(|case| &case.outcome)
  }

  #[test]
  fn typed_runs_cover_empty_and_batched_overwrite_paths() -> Result<(), OverwriteError> {
    let empty_cases = trybuild::TestCases::new();
    let empty = empty_cases.try_run(trybuild::Update::Verify);

    let fixture = TempDir::new("overwrite-batched")?;
    let stale = fixture.child("stale.rs");
    let missing = fixture.child("missing.rs");
    let absent_source = fixture.child("absent.rs");
    let bad_glob = fixture.child("[*.rs");
    write_compile_fail(&stale, "fn main() { let _: u32 = \"text\"; }\n")?;
    write_compile_fail(&missing, "fn main() { let _: bool = 0u8; }\n")?;
    fs::write(stale.with_extension("stderr"), "stale snapshot\n").map_err(|source| TestFailure::Io {
      context: "stale snapshot can be written",
      source,
    })?;

    let mut cases = trybuild::TestCases::new();
    cases.compile_fail(&stale);
    cases.compile_fail(&absent_source);
    cases.compile_fail(&missing);
    cases.compile_fail(&bad_glob);

    let report = cases.try_run(trybuild::Update::Overwrite);
    let snapshots = [
      fs::read_to_string(stale.with_extension("stderr")),
      fs::read_to_string(missing.with_extension("stderr")),
      fs::read_to_string(absent_source.with_extension("stderr")),
    ];
    ensure_that(
      (fixture, empty, report, [stale, missing, bad_glob, absent_source], snapshots),
      "batched overwrite reports a missing source and still updates both valid cases",
      |observation| {
        let checked_empty = &observation.1;
        let checked_report = &observation.2;
        let checked_paths = &observation.3;
        let checked_snapshots = &observation.4;

        let [ref stale_path, ref missing_path, ref invalid_glob, ref missing_source] = *checked_paths;
        checked_empty
          .as_ref()
          .is_ok_and(|resolved_report| resolved_report.cases.is_empty())
          && checked_report.as_ref().is_ok_and(|completed_report| {
            completed_report.cases.len() == 4
              && matches!(outcome_of(completed_report, stale_path), Some(&Ok(trybuild::Outcome::Overwrote(_))))
              && matches!(
                outcome_of(completed_report, missing_path),
                Some(&Ok(trybuild::Outcome::Overwrote(_)))
              )
              && outcome_of(completed_report, invalid_glob).is_some_and(Result::is_err)
              && matches!(outcome_of(completed_report, missing_source),
                Some(&Err(trybuild::TryBuildError::Sys(trybuild::SysError::Open(ref path, ref source))))
                if path == missing_source && source.kind() == io::ErrorKind::NotFound)
          })
          && matches!(checked_snapshots, &[Ok(ref stale_text), Ok(ref missing_text), Err(ref missing_snapshot)]
            if stale_text.contains("expected `u32`, found `&str`") && missing_text.contains("expected `bool`, found `u8`")
            && missing_snapshot.kind() == io::ErrorKind::NotFound)
      },
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }
}
