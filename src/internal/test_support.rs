//! Native assertion failures composed with unit-test fixture failures.

use std::io;

use strict_test_support::PredicateFailure;
use strict_test_support::TestFailure;

/// Complete rejected observations and the native causes of setup failures.
#[derive(Debug, thiserror::Error)]
pub(super) enum TestError<Subject> {
  /// A complete subject rejected by a behavioral check.
  #[error("{0}")]
  Observation(#[source] Box<PredicateFailure<Subject>>),
  /// A reusable fixture failed.
  #[error("{0}")]
  Fixture(#[from] TestFailure),
  /// Incidental fixture I/O failed.
  #[error("{0}")]
  Io(#[from] io::Error),
}

impl<Subject> From<PredicateFailure<Subject>> for TestError<Subject> {
  fn from(failure: PredicateFailure<Subject>) -> Self {
    Self::Observation(Box::new(failure))
  }
}

/// Terminal test result retaining the complete subject on assertion failure.
pub(super) type TestResult<Subject> = Result<(), TestError<Subject>>;
