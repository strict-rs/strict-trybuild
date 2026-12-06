//! The crate's public [`TryBuildError`], composed transparently from the
//! per-domain error enums.

use std::path::PathBuf;
use std::result::Result as StdResult;

use crate::internal::build::BuildError;
use crate::internal::diagnostics::DiagnosticsError;
use crate::internal::project::ProjectError;
use crate::internal::runner::RunnerError;
use crate::internal::sys::SysError;
use crate::internal::sys::flock::LockClockError;

/// An error running UI tests or setting up their generated project.
#[non_exhaustive]
#[derive(thiserror::Error, Debug)]
pub enum TryBuildError {
  /// A host-system error (filesystem, environment, locking).
  #[error(transparent)]
  Sys(#[from] SysError),
  /// A competing build lock could not be evaluated because wall time was unavailable.
  #[error("failed to read wall time for build lock {}: {source}", path.display())]
  LockClock {
    /// The existing lockfile that was left in place.
    path:   PathBuf,
    /// The failed clock reading or timestamp conversion.
    #[source]
    source: LockClockError,
  },
  /// An error reading or synthesizing the generated project manifest.
  #[error(transparent)]
  Project(#[from] ProjectError),
  /// An error invoking cargo or parsing its output.
  #[error(transparent)]
  Build(#[from] BuildError),
  /// An error comparing compiler output against a saved snapshot.
  #[error(transparent)]
  Diagnostics(#[from] DiagnosticsError),
  /// An error orchestrating or executing the test cases.
  #[error(transparent)]
  Runner(#[from] RunnerError),
}

/// Result alias for the crate's composed [`TryBuildError`].
pub(in crate::internal) type Result<T> = StdResult<T, TryBuildError>;
