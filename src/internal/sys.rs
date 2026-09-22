//! Host-system interactions: filesystem directories, the `TRYBUILD`
//! environment variable, and the cross-process build lock.

pub(in crate::internal) mod directory;
pub(in crate::internal) mod env;
pub(in crate::internal) mod flock;

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;
use std::result::Result as StdResult;

/// Errors arising from host-system interactions.
#[derive(thiserror::Error, Debug)]
pub enum SysError {
  /// A filesystem or other I/O operation failed.
  #[error(transparent)]
  Io(#[from] io::Error),
  /// Failed to open a path; carries the path that could not be opened.
  #[error("{}: {}", .0.display(), .1)]
  Open(PathBuf, #[source] io::Error),
  /// The `TRYBUILD` environment variable held an unrecognized value.
  #[error(
        r#"unrecognized value of TRYBUILD: {:?} is not one of "verify", "wip", "overwrite""#,
        .0.to_string_lossy()
    )]
  UpdateVar(OsString),
}

/// Result alias for [`sys`](self) operations.
pub(in crate::internal) type Result<T> = StdResult<T, SysError>;

#[cfg(test)]
mod tests {
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::*;

  #[test]
  fn update_var_message_lists_supported_modes() -> StdResult<(), PredicateFailure<SysError>> {
    ensure_that(
      SysError::UpdateVar(OsString::from("later")),
      "invalid TRYBUILD values report the supported modes",
      |checked_error| checked_error.to_string() == r#"unrecognized value of TRYBUILD: "later" is not one of "verify", "wip", "overwrite""#,
    )
    .map(drop)
  }
}
