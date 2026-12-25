//! The synthesized `Cargo.toml` for the generated test project: the typed shape
//! that is serialized to disk, as opposed to the parsed manifest of the crate
//! under test in the sibling `dependencies` module.

use std::collections::BTreeMap as Map;
use std::path::Path;
use std::path::PathBuf;

use serde::ser::Error as _;
use serde::ser::SerializeMap as _;
use serde::ser::Serializer;
use serde_derive::Deserialize;
use serde_derive::Serialize;
use toml::ser::Error as TomlSerError;

use crate::internal::model::Name;
use crate::internal::project::dependencies::Dependency;
use crate::internal::project::dependencies::Patch;
use crate::internal::project::dependencies::RegistryPatch;
use crate::internal::project::dependencies::TargetDependencies;
use crate::internal::sys::directory::Directory;

/// The generated project's `Cargo.toml`, ready to serialize to disk.
#[derive(Serialize, Debug)]
pub(in crate::internal) struct Manifest {
  /// Unstable `cargo-features` from the crate under test and the workspace root.
  #[serde(rename = "cargo-features", skip_serializing_if = "Vec::is_empty")]
  pub cargo_features: Vec<String>,
  /// The `[package]` table.
  pub package:        Package,
  /// The `[features]` table.
  #[serde(skip_serializing_if = "Map::is_empty")]
  pub features:       Map<String, Vec<String>>,
  /// The merged `[dependencies]` (deps, dev-deps, and the crate-under-test path).
  pub dependencies:   Map<String, Dependency>,
  /// The `[target.*]` dependency tables.
  #[serde(skip_serializing_if = "Map::is_empty")]
  pub target:         Map<String, TargetDependencies>,
  /// One `[[bin]]` per test file, plus the placeholder `main.rs` bin.
  #[serde(rename = "bin")]
  pub bins:           Vec<Bin>,
  /// A nested `[workspace]` making the generated project self-contained and
  /// carrying inherited workspace dependencies.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub workspace:      Option<Workspace>,
  /// The `[profile]` table copied from the workspace root.
  #[serde(skip_serializing_if = "toml::Table::is_empty")]
  pub profile:        toml::Table,
  /// The `[patch]` tables copied from the workspace root.
  #[serde(serialize_with = "serialize_patch", skip_serializing_if = "empty_patch")]
  pub patch:          Map<String, RegistryPatch>,
  /// The `[replace]` table copied from the workspace root.
  #[serde(skip_serializing_if = "Map::is_empty")]
  pub replace:        Map<String, Patch>,
}

impl Manifest {
  /// Express the resolved inputs relative to the generated Cargo project. Diagnostic
  /// attribution uses the original source and dependency paths held by the runner.
  ///
  /// # Errors
  ///
  /// Returns a serialization error if an input and the project have no common filesystem root.
  pub(in crate::internal) fn render(&mut self, project: &Directory) -> Result<String, TomlSerError> {
    let inherited = self
      .workspace
      .iter_mut()
      .flat_map(|workspace| workspace.dependencies.values_mut());
    let targeted = self
      .target
      .values_mut()
      .flat_map(|target| target.dependencies.values_mut().chain(target.dev_dependencies.values_mut()));
    for dependency in self.dependencies.values_mut().chain(inherited).chain(targeted) {
      if let Some(path) = dependency.path.as_mut() {
        *path = Directory::new(project_path(project, path.as_ref())?);
      }
    }
    let patches = self.patch.values_mut().flat_map(|registry| registry.crates.values_mut());
    for entry in patches.chain(self.replace.values_mut()) {
      if let Some(path) = entry.path.as_mut() {
        *path = project_path(project, path)?;
      }
    }
    for bin in &mut self.bins {
      bin.path = project_path(project, &bin.path)?;
    }
    toml::to_string(self)
  }
}

/// Keep already-local targets such as `main.rs` and preserve the spelling of source
/// components below the common ancestor, including symlinks and parent traversals.
///
/// # Errors
///
/// Returns a serialization error when the two paths have no common filesystem root.
pub(in crate::internal) fn project_path(project: &Directory, path: &Path) -> Result<PathBuf, TomlSerError> {
  if path.is_relative() {
    return Ok(path.to_owned());
  }
  let mut relative = PathBuf::new();
  for ancestor in project.as_ref().ancestors() {
    if let Ok(suffix) = path.strip_prefix(ancestor) {
      relative.push(suffix);
      if relative.as_os_str().is_empty() {
        relative.push(".");
      }
      return Ok(relative);
    }
    relative.push("..");
  }
  Err(TomlSerError::custom(
    "a Cargo input cannot be expressed relative to the generated project on a different filesystem root",
  ))
}

/// The generated project's `[package]` table.
#[derive(Serialize, Debug)]
pub(in crate::internal) struct Package {
  /// The package name, `<crate>-tests`.
  pub name:     String,
  /// A fixed placeholder version.
  pub version:  String,
  /// The edition, resolved from the crate under test (and its workspace).
  pub edition:  Edition,
  /// The dependency resolver version, forwarded from the crate under test.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub resolver: Option<String>,
  /// Always `false`; the generated project is never published.
  pub publish:  bool,
}

/// A Rust edition, serialized as its year string.
#[derive(Serialize, Deserialize, Default, Debug)]
pub(in crate::internal) enum Edition {
  /// Edition 2015 (the default).
  #[default]
  #[serde(rename = "2015")]
  E2015,
  /// Edition 2018.
  #[serde(rename = "2018")]
  E2018,
  /// Edition 2021.
  #[serde(rename = "2021")]
  E2021,
  /// Edition 2024.
  #[serde(rename = "2024")]
  E2024,
}

/// One `[[bin]]` target: a generated name pointing at a test source file.
#[derive(Serialize, Debug)]
pub(in crate::internal) struct Bin {
  /// The generated bin name, e.g. `trybuild007`.
  pub name: Name,
  /// The source file the bin compiles.
  pub path: PathBuf,
}

/// The nested `[workspace]` table embedded in the generated manifest.
#[derive(Serialize, Debug)]
pub(in crate::internal) struct Workspace {
  /// `[workspace.dependencies]` inherited from the real workspace.
  #[serde(skip_serializing_if = "Map::is_empty")]
  pub dependencies: Map<String, Dependency>,
}

/// Serializes the `[patch]` map, skipping registries whose crate set is empty.
#[allow(
  clippy::single_call_fn,
  reason = "a serde `serialize_with` target referenced by name from the #[serde] attribute on `Manifest::patch`, not a hand-called helper"
)]
fn serialize_patch<S>(patches: &Map<String, RegistryPatch>, serializer: S) -> Result<S::Ok, S::Error>
where
  S: Serializer,
{
  let mut map = serializer.serialize_map(None)?;
  for (registry, patch) in patches {
    if !patch.crates.is_empty() {
      map.serialize_entry(registry, patch)?;
    }
  }
  map.end()
}

/// serde `skip_serializing_if` predicate: whether every registry's patch set is
/// empty.
fn empty_patch(patch: &Map<String, RegistryPatch>) -> bool {
  patch.values().all(|registry_patch| registry_patch.crates.is_empty())
}

#[cfg(test)]
mod tests {
  use strict_test_support::TempDir;
  use strict_test_support::ensure_that;
  use toml::de::Error as TomlDeError;

  use super::*;
  use crate::internal::project::dependencies::GitSource;
  use crate::internal::test_support::TestResult;
  use crate::internal::test_support::generated_manifest_fixture;

  /// Native inputs, synthesis result, and decoded Cargo tables.
  type CargoPaths = (
    TempDir,
    Manifest,
    Result<String, TomlSerError>,
    Option<Result<toml::Table, TomlDeError>>,
  );

  #[test]
  fn local_overrides_retain_their_incoming_sources_and_project_relative_paths() -> TestResult<CargoPaths> {
    let fixture = TempDir::new("manifest-paths")?;
    let project = Directory::new(fixture.child("target/tests"));
    let local_patch = |path: &str| Patch {
      path: Some(fixture.child(path)),
      git:  GitSource::default(),
      rest: Map::new(),
    };
    let mut manifest = generated_manifest_fixture("paths");
    manifest.patch = [("crates-io", "native"), ("alternate", "checked")]
      .map(|(registry, dir)| {
        (registry.to_owned(), RegistryPatch {
          crates: Map::from([("library".to_owned(), local_patch(dir))]),
        })
      })
      .into();
    manifest.replace = Map::from([("other:1.0.0".to_owned(), local_patch("replacement"))]);
    let rendered = manifest.render(&project);
    let parsed = rendered.as_deref().ok().map(toml::from_str::<toml::Table>);
    ensure_that(
      (fixture, manifest, rendered, parsed),
      "each override keeps its source and selects its own directory",
      |observed| {
        let Some(tables) = observed.3.as_ref().and_then(|parsed_table| parsed_table.as_ref().ok()) else {
          return false;
        };
        let local = |entry: Option<&toml::Value>, name: &str| {
          entry
            .and_then(|value| value.get("path"))
            .and_then(toml::Value::as_str)
            .is_some_and(|value| Path::new(value) == Path::new("../..").join(name))
        };
        let patched = |name| {
          tables
            .get("patch")
            .and_then(|patch| patch.get(name))
            .and_then(|registry| registry.get("library"))
        };
        local(patched("crates-io"), "native")
          && local(patched("alternate"), "checked")
          && local(tables.get("replace").and_then(|replace| replace.get("other:1.0.0")), "replacement")
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  /// Manifest, insertion outcomes, and both serialized forms.
  type PatchObservation = (
    Manifest,
    Option<Patch>,
    Option<RegistryPatch>,
    Option<RegistryPatch>,
    Result<String, TomlSerError>,
    Result<String, TomlSerError>,
    bool,
  );

  #[test]
  fn patch_serialization_skips_only_empty_registries() -> TestResult<PatchObservation> {
    let mut manifest = Manifest {
      cargo_features: Vec::new(),
      package:        Package {
        name:     "demo-tests".to_owned(),
        version:  "0.0.0".to_owned(),
        edition:  Edition::E2024,
        resolver: None,
        publish:  false,
      },
      features:       Map::new(),
      dependencies:   Map::new(),
      target:         Map::new(),
      bins:           vec![Bin {
        name: Name("trybuild000".to_owned()),
        path: PathBuf::from("tests/ui/case.rs"),
      }],
      workspace:      None,
      profile:        toml::Table::new(),
      patch:          Map::new(),
      replace:        Map::new(),
    };

    let empty_rendered = toml::to_string(&manifest);
    let mut crates = Map::new();
    let replaced_crate = crates.insert("patched".to_owned(), Patch {
      path: Some(PathBuf::from("../patched")),
      git:  GitSource::default(),
      rest: Map::new(),
    });
    let mut patch = Map::new();
    let replaced_empty_registry = patch.insert("empty".to_owned(), RegistryPatch {
      crates: Map::new()
    });
    let replaced_crates_io_registry = patch.insert("crates-io".to_owned(), RegistryPatch {
      crates,
    });
    manifest.patch = patch;

    let non_empty_patch = empty_patch(&manifest.patch);
    let patched_rendered = toml::to_string(&manifest);

    ensure_that(
      (
        manifest, replaced_crate, replaced_empty_registry, replaced_crates_io_registry, empty_rendered, patched_rendered, non_empty_patch,
      ),
      "patch serialization preserves populated registries and omits empty registries",
      |observation| {
        let checked_replaced_crate = &observation.1;
        let checked_replaced_empty_registry = &observation.2;
        let checked_replaced_crates_io_registry = &observation.3;
        let checked_empty_rendered = &observation.4;
        let checked_patched_rendered = &observation.5;
        let checked_non_empty_patch = observation.6;

        (checked_replaced_crate.is_none())
          && (checked_replaced_empty_registry.is_none())
          && (checked_replaced_crates_io_registry.is_none())
          && (empty_patch(&Map::new()))
          && (!checked_non_empty_patch)
          && checked_empty_rendered.as_ref().is_ok_and(|text| !text.contains("[patch]"))
          && checked_patched_rendered.as_ref().is_ok_and(|text| {
            text.contains("[patch.crates-io.patched]") && text.contains("path = \"../patched\"") && !text.contains("[patch.empty]")
          })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
