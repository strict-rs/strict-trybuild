//! A thin wrapper around [`PathBuf`] for directory paths.
//!
//! [`Directory::new`] appends a trailing separator so the value reads
//! unambiguously as a directory, and the type carries serde impls so it can sit
//! directly inside the manifest structs.

use std::borrow::Cow;
use std::env;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::path::PathBuf;

use serde::de::Deserialize;
use serde::de::Deserializer;
use serde_derive::Serialize;

/// A filesystem directory path.
#[derive(Clone, Debug, Serialize)]
#[serde(transparent)]
pub(in crate::internal) struct Directory {
  /// The path, always carrying a trailing separator (see [`Directory::new`]).
  path: PathBuf,
}

impl Directory {
  /// Wraps `path`, appending a trailing separator so it reads as a directory.
  pub(in crate::internal) fn new<P: Into<PathBuf>>(input: P) -> Self {
    let mut path = input.into();
    path.push("");
    Self {
      path,
    }
  }

  /// The current working directory.
  #[allow(
    clippy::single_call_fn,
    reason = "current-directory observation converts the operating-system path directly into the directory wrapper's trailing-separator \
              invariant"
  )]
  pub(in crate::internal) fn current() -> io::Result<Self> {
    env::current_dir().map(Self::new)
  }

  /// The path as a possibly-lossy UTF-8 string.
  pub(in crate::internal) fn to_string_lossy(&self) -> Cow<'_, str> {
    self.path.to_string_lossy()
  }

  /// Joins `tail` onto this directory, yielding a [`PathBuf`].
  pub(in crate::internal) fn join<P: AsRef<Path>>(&self, tail: P) -> PathBuf {
    self.path.join(tail)
  }

  /// This directory's parent, if any.
  pub(in crate::internal) fn parent(&self) -> Option<Self> {
    self.path.parent().map(Self::new)
  }

  /// The canonicalized form of this directory.
  pub(in crate::internal) fn canonicalize(&self) -> io::Result<Self> {
    self.path.canonicalize().map(Self::new)
  }
}

impl From<OsString> for Directory {
  fn from(os_string: OsString) -> Self {
    Self::new(PathBuf::from(os_string))
  }
}

impl AsRef<Path> for Directory {
  fn as_ref(&self) -> &Path {
    &self.path
  }
}

impl<'de> Deserialize<'de> for Directory {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: Deserializer<'de>,
  {
    PathBuf::deserialize(deserializer).map(Self::new)
  }
}

#[cfg(test)]
mod tests {
  use std::fs;

  use strict_test_support::TempDir;
  use strict_test_support::ensure_that;
  use toml::de::Error as TomlDeError;

  use super::*;
  use crate::internal::test_support::TestResult;

  #[test]
  fn directory_wraps_paths_with_join_parent_and_lossy_views() -> TestResult<(Directory, Option<Directory>, PathBuf)> {
    let dir = Directory::new(PathBuf::from("target/tests"));
    let parent = dir.parent();
    let joined = dir.join("case.rs");
    ensure_that(
      (dir, parent, joined),
      "directory views preserve the path and its parent and child relationships",
      |observation| {
        let checked_dir = &observation.0;
        let checked_parent = &observation.1;
        let checked_joined = &observation.2;

        checked_dir.as_ref().ends_with(Path::new("target/tests"))
          && checked_joined.ends_with(Path::new("target/tests/case.rs"))
          && checked_parent
            .as_ref()
            .is_some_and(|resolved_parent| resolved_parent.as_ref().ends_with(Path::new("target")))
          && checked_dir.to_string_lossy().contains("target")
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  /// All native directory observations, including the missing-path error.
  type DirectoryObservations = (TempDir, io::Result<Directory>, io::Result<Directory>, io::Result<Directory>);

  #[test]
  fn current_and_canonicalize_report_filesystem_directories() -> TestResult<DirectoryObservations> {
    let fixture = TempDir::new("directory-canonical")?;
    let child = fixture.child("child");
    fs::create_dir_all(&child)?;
    let current = Directory::current();
    let canonical = Directory::new(child).canonicalize();
    let missing = Directory::new(fixture.child("missing")).canonicalize();
    ensure_that(
      (fixture, current, canonical, missing),
      "existing directories resolve absolutely and missing directories fail",
      |observation| {
        let checked_current = &observation.1;
        let checked_canonical = &observation.2;
        let checked_missing = &observation.3;

        checked_current.as_ref().is_ok_and(|dir| dir.as_ref().is_absolute())
          && checked_canonical.as_ref().is_ok_and(|dir| dir.as_ref().is_absolute())
          && checked_missing.is_err()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  /// Deserialized directory fixture.
  #[derive(Debug, serde_derive::Deserialize)]
  struct Fixture {
    /// Complete deserialized directory.
    dir: Directory,
  }

  #[test]
  fn deserialize_wraps_path_values() -> TestResult<Result<Fixture, TomlDeError>> {
    ensure_that(
      toml::from_str::<Fixture>(r#"dir = "target/tests""#),
      "deserialization preserves the directory path",
      |checked_outcome| {
        checked_outcome
          .as_ref()
          .is_ok_and(|fixture| fixture.dir.as_ref().ends_with(Path::new("target/tests")))
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
