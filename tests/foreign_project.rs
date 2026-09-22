//! Integration coverage for crates outside trybuild's own workspace.
//!
//! The parent test writes tiny synthetic crates, then re-execs ignored children
//! with `CARGO_MANIFEST_DIR` and cwd pointed at those crates. This covers the
//! generated-project setup paths using real cargo metadata and dependency builds.

#[cfg(test)]
mod tests {
  use std::fs;
  use std::path::Path;
  use std::path::PathBuf;

  use strict_standard::EnvironmentChange;
  use strict_standard::ProcessRequest;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::capture_ignored_test_with;
  use strict_test_support::ensure_that;

  /// Temporary projects, child captures, and the generated lockfile location.
  type ForeignObservations = ([TempDir; 3], [Result<CapturedBinary, TestFailure>; 3], PathBuf);

  /// Fixture setup and native captured outcomes remain distinct failures.
  #[derive(Debug, thiserror::Error)]
  enum ForeignError {
    #[error(transparent)]
    Fixture(#[from] TestFailure),
    #[error(transparent)]
    Observation(#[from] Box<PredicateFailure<ForeignObservations>>),
  }

  /// Complete report or setup failure from an isolated foreign crate.
  type ChildResult = Result<(), Box<PredicateFailure<Result<trybuild::Report, trybuild::TryBuildError>>>>;

  fn write_foreign_crate(root: &Path, package: &str, lib_rs: &str) -> Result<(), TestFailure> {
    fs::create_dir_all(root.join("src")).map_err(|source| TestFailure::Io {
      context: "foreign crate src directory can be created",
      source,
    })?;
    fs::create_dir_all(root.join("tests").join("ui")).map_err(|source| TestFailure::Io {
      context: "foreign crate ui directory can be created",
      source,
    })?;
    fs::write(
      root.join("Cargo.toml"),
      format!("[package]\nname = \"{package}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n"),
    )
    .map_err(|source| TestFailure::Io {
      context: "foreign crate manifest can be written",
      source,
    })?;
    fs::write(root.join("src").join("lib.rs"), lib_rs).map_err(|source| TestFailure::Io {
      context: "foreign crate lib can be written",
      source,
    })?;
    fs::write(root.join("tests").join("ui").join("pass.rs"), "fn main() {}\n").map_err(|source| TestFailure::Io {
      context: "foreign crate pass fixture can be written",
      source,
    })
  }

  /// Writes a minimal library crate used as an external path dependency.
  fn write_path_dependency(root: &Path, package: &str, lib_rs: &str) -> Result<(), TestFailure> {
    fs::create_dir_all(root.join("src")).map_err(|source| TestFailure::Io {
      context: "path dependency src directory can be created",
      source,
    })?;
    fs::write(
      root.join("Cargo.toml"),
      format!("[package]\nname = \"{package}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n"),
    )
    .map_err(|source| TestFailure::Io {
      context: "path dependency manifest can be written",
      source,
    })?;
    fs::write(root.join("src").join("lib.rs"), lib_rs).map_err(|source| TestFailure::Io {
      context: "path dependency library can be written",
      source,
    })
  }

  /// Point one ignored child invocation at its synthetic foreign crate and
  /// isolated target directory.
  fn configure_foreign_child(request: &mut ProcessRequest, crate_root: &Path, target_dir: &Path) {
    request.current_dir = Some(crate_root.to_path_buf());
    request.environment.extend([
      EnvironmentChange::Set {
        name:  "CARGO_MANIFEST_DIR".into(),
        value: crate_root.as_os_str().to_os_string(),
      },
      EnvironmentChange::Set {
        name:  "CARGO_TARGET_DIR".into(),
        value: target_dir.as_os_str().to_os_string(),
      },
    ]);
  }

  #[test]
  fn try_run_sets_up_foreign_projects_and_normalizes_nested_path_dependencies() -> Result<(), ForeignError> {
    let lock_crate = TempDir::new("foreign-lock")?;
    write_foreign_crate(lock_crate.path(), "trybuild-foreign-lock", "pub fn value() -> u8 { 1 }\n")?;
    let lock_target = lock_crate.child("target-root");
    let generated_lockfile = lock_target.join("tests/trybuild/trybuild-foreign-lock/Cargo.lock");
    let lockfile_child = capture_ignored_test_with("tests::lockfile_generation_child", |request| {
      configure_foreign_child(request, lock_crate.path(), &lock_target);
    });

    let broken_crate = TempDir::new("foreign-broken")?;
    write_foreign_crate(
      broken_crate.path(),
      "trybuild-foreign-broken",
      "pub fn broken() { let _: u8 = \"no\"; }\n",
    )?;
    let broken_target = broken_crate.child("target-root");
    let dependency_child = capture_ignored_test_with("tests::dependency_build_failure_child", |request| {
      configure_foreign_child(request, broken_crate.path(), &broken_target);
    });

    let path_fixture = TempDir::new("foreign-nested-path-deps")?;
    let path_crate = path_fixture.child("project");
    write_foreign_crate(&path_crate, "trybuild-foreign-path-deps", "pub fn value() -> u8 { 1 }\n")?;
    let parent_dependency = path_fixture.child("deps").join("parent");
    let nested_dependency = parent_dependency.join("nested");
    write_path_dependency(&parent_dependency, "parent_dep", "pub fn parent() {}\n")?;
    write_path_dependency(&nested_dependency, "nested_dev", "pub fn need_u8(_: u8) {}\n")?;
    fs::write(
      path_crate.join("Cargo.toml"),
      concat!(
        "[package]\n",
        "name = \"trybuild-foreign-path-deps\"\n",
        "version = \"0.0.0\"\n",
        "edition = \"2024\"\n\n",
        "[workspace]\n\n",
        "[dev-dependencies]\n",
        "parent_dep = { path = \"../deps/parent\" }\n",
        "nested_dev = { path = \"../deps/parent/nested\" }\n",
      ),
    )
    .map_err(|source| TestFailure::Io {
      context: "foreign nested-dependency manifest can be written",
      source,
    })?;
    fs::write(
      path_crate.join("tests").join("ui").join("nested.rs"),
      "fn main() { nested_dev::need_u8(\"wrong\"); }\n",
    )
    .map_err(|source| TestFailure::Io {
      context: "nested dependency compile-fail fixture can be written",
      source,
    })?;
    fs::write(path_crate.join("tests").join("ui").join("nested.stderr"), "error: stale snapshot\n").map_err(|source| TestFailure::Io {
      context: "stale nested dependency snapshot can be written",
      source,
    })?;
    let path_target = path_fixture.child("target-root");
    let path_dependency_child = capture_ignored_test_with("tests::nested_dev_path_dependency_child", |request| {
      configure_foreign_child(request, &path_crate, &path_target);
    });

    ensure_that(
      (
        [lock_crate, broken_crate, path_fixture],
        [lockfile_child, dependency_child, path_dependency_child],
        generated_lockfile,
      ),
      "foreign project setup, dependency errors, and normalized diagnostics stay terminal-free",
      |observation| {
        let checked_captures = &observation.1;
        let checked_lockfile = &observation.2;

        checked_lockfile.exists()
          && checked_captures.iter().all(|result| {
            result
              .as_ref()
              .is_ok_and(|capture| capture.output.status.success() && capture.output.stderr.is_empty())
          })
      },
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }

  #[test]
  #[ignore = "driven by try_run_sets_up_foreign_projects_and_normalizes_nested_path_dependencies via capture_ignored_test_with"]
  fn lockfile_generation_child() -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");

    ensure_that(
      cases.try_run(trybuild::Update::Verify),
      "lockfile generation child",
      |checked_outcome| {
        checked_outcome.as_ref().is_ok_and(|report| {
          matches!(report.cases.as_slice(), [case]
        if matches!(case.outcome, Ok(trybuild::Outcome::Passed(_))))
        })
      },
    )
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  #[ignore = "driven by try_run_sets_up_foreign_projects_and_normalizes_nested_path_dependencies via capture_ignored_test_with"]
  fn dependency_build_failure_child() -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");

    ensure_that(
      cases.try_run(trybuild::Update::Verify),
      "dependency build failure child",
      |checked_outcome| {
        matches!(
          checked_outcome,
          &Err(trybuild::TryBuildError::Build(trybuild::BuildError::DependencyBuild(_)))
        ) && checked_outcome.as_ref().is_err_and(|error| {
          error
            .to_string()
            .contains("cargo failed to build the generated project's dependencies")
        })
      },
    )
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  #[ignore = "driven by try_run_sets_up_foreign_projects_and_normalizes_nested_path_dependencies via capture_ignored_test_with"]
  fn nested_dev_path_dependency_child() -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.compile_fail("tests/ui/nested.rs");

    ensure_that(
      cases.try_run(trybuild::Update::Verify),
      "nested dev path dependency child",
      |outcome| {
        let diagnostic = outcome
          .as_ref()
          .ok()
          .and_then(|report| report.cases.first())
          .map(|case| &case.outcome);
        matches!(diagnostic, Some(&Err(trybuild::TryBuildError::Diagnostics(trybuild::DiagnosticsError::Mismatch(ref detail))))
        if detail.actual.contains("$NESTED_DEV/src/lib.rs")
          && !detail.actual.contains("$PARENT_DEP/nested/src/lib.rs")
          && !detail.actual.contains("/deps/parent/nested"))
      },
    )
    .map(drop)
    .map_err(Box::new)
  }
}
