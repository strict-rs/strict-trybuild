//! The `TRYBUILD` environment variable controlling how missing or mismatched
//! snapshots are reconciled.

use std::env;
use std::ffi::OsStr;

use crate::internal::sys::Result;
use crate::internal::sys::SysError;

/// How the runner reconciles a `compile_fail` test with its `.stderr` snapshot.
///
/// [`run`](crate::TestCases::run) reads this from the `TRYBUILD` environment
/// variable; [`try_run`](crate::TestCases::try_run) takes it as an explicit
/// argument so a programmatic caller controls it without touching the
/// environment.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub enum Update {
  /// Fail when a snapshot is missing or mismatched, writing nothing.
  Verify,
  /// Default: write a new snapshot under `wip` (or report a mismatch) without
  /// touching the saved file.
  #[default]
  Wip,
  /// Write the snapshot in place (`TRYBUILD=overwrite`).
  Overwrite,
}

impl Update {
  /// Reads the update mode from the `TRYBUILD` environment variable,
  /// defaulting to [`Wip`](Self::Wip) when the variable is unset.
  ///
  /// # Errors
  ///
  /// Returns [`SysError::UpdateVar`] if the variable holds an unrecognized value.
  #[allow(
    clippy::single_call_fn,
    reason = "update-mode observation is the host environment boundary for the human runner"
  )]
  pub(in crate::internal) fn env() -> Result<Self> {
    let var = env::var_os("TRYBUILD");
    Self::parse(var.as_deref())
  }

  /// Parses an optional raw `TRYBUILD` value.
  #[allow(
    clippy::single_call_fn,
    reason = "update-mode parsing defines the complete `TRYBUILD` vocabulary independently of host environment observation"
  )]
  pub(in crate::internal) fn parse(raw: Option<&OsStr>) -> Result<Self> {
    let Some(var) = raw else {
      return Ok(Self::default());
    };

    match var.to_str() {
      Some("verify") => Ok(Self::Verify),
      Some("wip") => Ok(Self::Wip),
      Some("overwrite") => Ok(Self::Overwrite),
      _ => Err(SysError::UpdateVar(var.to_owned())),
    }
  }
}

#[cfg(test)]
mod tests {
  use std::ffi::OsString;
  use std::result::Result as StdResult;

  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::*;

  /// Complete parse outcomes for the supported environment modes.
  type ModeOutcomes<const N: usize> = [Result<Update>; N];

  #[test]
  fn parse_accepts_default_and_known_modes() -> StdResult<(), Box<PredicateFailure<ModeOutcomes<4>>>> {
    ensure_that(
      [
        Update::parse(Some(OsStr::new("verify"))),
        Update::parse(Some(OsStr::new("wip"))),
        Update::parse(Some(OsStr::new("overwrite"))),
        Update::parse(None),
      ],
      "supported modes parse and an unset mode defaults to wip",
      |checked_outcomes| {
        matches!(checked_outcomes, &[
          Ok(Update::Verify),
          Ok(Update::Wip),
          Ok(Update::Overwrite),
          Ok(Update::Wip)
        ])
      },
    )
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  fn parse_rejects_unknown_modes() -> StdResult<(), Box<PredicateFailure<ModeOutcomes<2>>>> {
    ensure_that(
      [
        Update::parse(Some(OsStr::new("later"))),
        Update::parse(Some(OsString::from("later").as_os_str())),
      ],
      "unknown modes retain the invalid value and report supported modes",
      |checked_outcomes| {
        checked_outcomes.iter().all(|outcome| {
          matches!(outcome, &Err(SysError::UpdateVar(ref mode)) if mode == "later")
            && outcome.as_ref().is_err_and(|error| error.to_string().contains("verify"))
        })
      },
    )
    .map(drop)
    .map_err(Box::new)
  }
}
