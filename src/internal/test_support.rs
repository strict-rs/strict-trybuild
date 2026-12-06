//! Native assertion failures composed with unit-test fixture failures.

use std::collections::BTreeMap as Map;
use std::io;

use strict_test_support::PredicateFailure;
use strict_test_support::TestFailure;

use crate::internal::project::manifest::Edition;
use crate::internal::project::manifest::Manifest;
use crate::internal::project::manifest::Package;

/// Provide the common manifest for tests that inspect a generated project.
pub(super) fn generated_manifest_fixture(name: &str) -> Manifest {
  Manifest {
    cargo_features: Vec::new(),
    package:        Package {
      name:     name.to_owned(),
      version:  "0.0.0".to_owned(),
      edition:  Edition::default(),
      resolver: None,
      publish:  false,
    },
    features:       Map::new(),
    dependencies:   Map::new(),
    target:         Map::new(),
    bins:           Vec::new(),
    workspace:      None,
    profile:        toml::Table::new(),
    patch:          Map::new(),
    replace:        Map::new(),
  }
}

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
