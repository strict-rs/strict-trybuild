//! The public [`TestCases`] builder: the value users construct, register cases
//! on, and finally [`run`](TestCases::run).

use std::fmt;
use std::fmt::Debug;
use std::path::Path;
use std::path::PathBuf;

use crate::internal::model::Expected;
use crate::internal::model::Test;
use crate::internal::outcome::Report;
use crate::internal::runner;
use crate::internal::sys::env::Update;

/// A collection of ui test cases to compile and check.
///
/// Register files with [`pass`](Self::pass) and
/// [`compile_fail`](Self::compile_fail), then compile and check them all with
/// [`run`](Self::run).
#[must_use = "tests are not run until you call run()"]
pub struct TestCases {
  /// The registered test cases, in declaration order.
  tests: Vec<Test>,
}

impl TestCases {
  /// Creates an empty set of test cases.
  #[allow(
    clippy::single_call_fn,
    reason = "TestCases construction establishes the empty-registration state from which the compile-diagnostic builder contract begins"
  )]
  pub const fn new() -> Self {
    Self {
      tests: Vec::new()
    }
  }

  /// Registers a test file that is expected to compile successfully.
  ///
  /// The resulting binary is also run, and must exit without panicking.
  pub fn pass(&mut self, path: impl AsRef<Path>) {
    self.push(path.as_ref().to_owned(), Expected::Pass);
  }

  /// Registers a test file that is expected to fail compilation.
  ///
  /// Its diagnostics must match the adjacent `.stderr` snapshot.
  pub fn compile_fail(&mut self, path: impl AsRef<Path>) {
    self.push(path.as_ref().to_owned(), Expected::CompileFail);
  }

  /// Compiles and checks every registered case.
  ///
  /// Streams build diagnostics from dependencies and reports each resolved case on stderr.
  ///
  /// # Errors
  ///
  /// Returns [`TryBuildError`](crate::TryBuildError) if any registered case fails, or if the
  /// harness cannot set up the throwaway project used to build the cases.
  pub fn run(&self) -> Result<(), crate::TryBuildError> {
    runner::run(&self.tests)
  }

  /// Compiles and checks every registered case without writing to the
  /// terminal, returning a per-fixture [`Report`].
  ///
  /// Unlike [`run`](Self::run), the snapshot reconciliation mode is given
  /// explicitly via `update` instead of read from the `TRYBUILD` environment
  /// variable, and nothing is printed — every outcome is returned as data.
  ///
  /// # Errors
  ///
  /// Returns [`TryBuildError`](crate::TryBuildError) if the throwaway project
  /// used to build the cases cannot be set up. Per-case failures are reported
  /// through each [`CaseReport`](crate::CaseReport)'s outcome, not this `Err`.
  pub fn try_run(&self, update: Update) -> Result<Report, crate::TryBuildError> {
    runner::try_run(&self.tests, update)
  }

  /// Appends one registration to the set.
  fn push(&mut self, path: PathBuf, expected: Expected) {
    self.tests.push(Test {
      path,
      expected,
    });
  }
}

impl Default for TestCases {
  fn default() -> Self {
    Self::new()
  }
}

impl Debug for TestCases {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter.debug_struct("TestCases").finish_non_exhaustive()
  }
}

#[cfg(test)]
mod tests {
  use strict_test_support::ComparisonFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;

  use super::*;

  #[test]
  fn default_matches_new_and_registrations_preserve_order() -> Result<(), PredicateFailure<(TestCases, TestCases)>> {
    let empty = TestCases::default();
    let mut cases = TestCases::new();
    cases.pass("tests/ui/pass.rs");
    cases.compile_fail("tests/ui/fail.rs");
    ensure_that(
      (empty, cases),
      "registrations preserve order, paths, and expected outcomes",
      |observation| {
        let checked_empty = &observation.0;
        let checked_cases = &observation.1;

        checked_empty.tests.is_empty()
          && matches!(checked_cases.tests.as_slice(), [pass, compile_fail]
        if pass.path == Path::new("tests/ui/pass.rs") && matches!(pass.expected, Expected::Pass)
        && compile_fail.path == Path::new("tests/ui/fail.rs") && matches!(compile_fail.expected, Expected::CompileFail))
      },
    )
    .map(drop)
  }

  #[test]
  fn debug_output_stays_non_exhaustive() -> Result<(), ComparisonFailure<String, &'static str>> {
    ensure_eq(
      format!("{:?}", TestCases::new()),
      "TestCases { .. }",
      "TestCases debug output hides private registration details",
    )
    .map(drop)
  }
}
