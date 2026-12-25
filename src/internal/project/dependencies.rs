//! Reading the crate-under-test's manifest and its workspace-root settings,
//! including profiles and patches, and rewriting relative path
//! dependencies so the generated project resolves them from its own location.

use std::collections::BTreeMap as Map;
use std::fmt;
use std::fs;
use std::path::PathBuf;

use serde::de;
use serde::de::Deserialize;
use serde::de::Deserializer;
use serde::de::Visitor;
use serde::de::value::MapAccessDeserializer;
use serde::de::value::StrDeserializer;
use serde::ser::Serialize;
use serde::ser::SerializeMap as _;
use serde::ser::Serializer;
use serde_derive::Deserialize;
use serde_derive::Serialize;
use toml::Value;

use crate::internal::error;
use crate::internal::project::ProjectError;
use crate::internal::project::Result as ProjectResult;
use crate::internal::project::inherit::InheritEdition;
use crate::internal::project::manifest::Edition;
use crate::internal::sys::SysError;
use crate::internal::sys::directory::Directory;

/// Reads the crate-under-test's `Cargo.toml`, rewriting relative path
/// dependencies to absolute paths and dropping the `trybuild` self-dependency.
#[allow(
  clippy::single_call_fn,
  reason = "crate-manifest decoding is the project-synthesis boundary that removes self-edges and absolutizes every dependency path domain"
)]
pub(in crate::internal) fn get_manifest(manifest_dir: &Directory) -> ProjectResult<Manifest> {
  let cargo_toml_path = manifest_dir.join("Cargo.toml");
  let mut manifest = (|| -> error::Result<Manifest> {
    let manifest_str = fs::read_to_string(&cargo_toml_path).map_err(SysError::Io)?;
    let manifest: Manifest = toml::from_str(&manifest_str).map_err(ProjectError::TomlDe)?;
    Ok(manifest)
  })()
  .map_err(|err| ProjectError::GetManifest(cargo_toml_path, Box::new(err)))?;

  fix_dependencies(&mut manifest.dependencies, manifest_dir);
  fix_dependencies(&mut manifest.dev_dependencies, manifest_dir);
  for target in manifest.target.values_mut() {
    fix_dependencies(&mut target.dependencies, manifest_dir);
    fix_dependencies(&mut target.dev_dependencies, manifest_dir);
  }

  Ok(manifest)
}

/// Reads the workspace's inheritance, profiles, patches and replacements,
/// rewriting their relative paths to absolute and dropping any `trybuild` entry.
#[allow(
  clippy::single_call_fn,
  reason = "workspace-manifest decoding is the project-synthesis boundary that removes self-edges and absolutizes inherited dependencies, \
            patches, and replacements"
)]
pub(in crate::internal) fn try_get_workspace_manifest(manifest_dir: &Directory) -> error::Result<WorkspaceManifest> {
  let cargo_toml_path = manifest_dir.join("Cargo.toml");
  let manifest_str = fs::read_to_string(cargo_toml_path).map_err(SysError::Io)?;
  let mut manifest: WorkspaceManifest = toml::from_str(&manifest_str).map_err(ProjectError::TomlDe)?;

  fix_dependencies(&mut manifest.workspace.dependencies, manifest_dir);
  fix_patches(&mut manifest.patch, manifest_dir);
  fix_replacements(&mut manifest.replace, manifest_dir);

  Ok(manifest)
}

/// Drops the `trybuild` dependency and rewrites each remaining dependency's
/// relative `path` to be absolute against `dir`.
fn fix_dependencies(dependencies: &mut Map<String, Dependency>, dir: &Directory) {
  let _removed = dependencies.remove("trybuild");
  for dep in dependencies.values_mut() {
    dep.path = dep.path.as_ref().map(|path| Directory::new(dir.join(path)));
  }
}

/// Drops any `trybuild` patch and rewrites each remaining patch's relative path
/// to be absolute against `dir`.
#[allow(
  clippy::single_call_fn,
  reason = "registry-patch rewriting applies trybuild removal and absolute-path resolution across the nested registry table shape"
)]
fn fix_patches(patches: &mut Map<String, RegistryPatch>, dir: &Directory) {
  for registry in patches.values_mut() {
    let _removed = registry.crates.remove("trybuild");
    for patch in registry.crates.values_mut() {
      patch.path = patch.path.as_ref().map(|path| dir.join(path));
    }
  }
}

/// Drops any `trybuild` replacement and rewrites each remaining replacement's
/// relative path to be absolute against `dir`.
#[allow(
  clippy::single_call_fn,
  reason = "replacement rewriting applies trybuild removal and absolute-path resolution across Cargo's replacement table shape"
)]
fn fix_replacements(replacements: &mut Map<String, Patch>, dir: &Directory) {
  let _removed = replacements.remove("trybuild");
  for replacement in replacements.values_mut() {
    replacement.path = replacement.path.as_ref().map(|path| dir.join(path));
  }
}

/// The workspace-root sections trybuild copies into the generated project.
#[derive(Deserialize, Default, Debug)]
pub(in crate::internal) struct WorkspaceManifest {
  /// Unstable `cargo-features` enabled by the workspace root.
  #[serde(rename = "cargo-features", default)]
  pub cargo_features: Vec<String>,
  /// The `[workspace]` table.
  #[serde(default)]
  pub workspace:      WorkspaceWorkspace,
  /// The `[profile]` table, including arbitrary Cargo profile names and overrides.
  #[serde(default)]
  pub profile:        toml::Table,
  /// The `[patch]` tables, keyed by registry.
  #[serde(default)]
  pub patch:          Map<String, RegistryPatch>,
  /// The `[replace]` table.
  #[serde(default)]
  pub replace:        Map<String, Patch>,
}

/// The `[workspace]` table, reduced to the parts trybuild inherits.
#[derive(Deserialize, Default, Debug)]
pub(in crate::internal) struct WorkspaceWorkspace {
  /// The `[workspace.package]` defaults.
  #[serde(default)]
  pub package:      WorkspacePackage,
  /// The `[workspace.dependencies]` table.
  #[serde(default)]
  pub dependencies: Map<String, Dependency>,
}

/// The `[workspace.package]` defaults trybuild may inherit.
#[derive(Deserialize, Default, Debug)]
pub(in crate::internal) struct WorkspacePackage {
  /// The workspace's default edition, inherited via `edition.workspace = true`.
  pub edition: Option<Edition>,
}

/// The crate-under-test's `Cargo.toml`, parsed into the fields trybuild needs.
#[derive(Deserialize, Default, Debug)]
pub(in crate::internal) struct Manifest {
  /// Unstable `cargo-features` declared by the manifest.
  #[serde(rename = "cargo-features", default)]
  pub cargo_features:   Vec<String>,
  /// The `[package]` table.
  #[serde(default)]
  pub package:          Package,
  /// The `[features]` table.
  #[serde(default)]
  pub features:         Map<String, Vec<String>>,
  /// The `[dependencies]` table.
  #[serde(default)]
  pub dependencies:     Map<String, Dependency>,
  /// The `[dev-dependencies]` table.
  #[serde(default, alias = "dev-dependencies")]
  pub dev_dependencies: Map<String, Dependency>,
  /// The `[target.*]` dependency tables.
  #[serde(default)]
  pub target:           Map<String, TargetDependencies>,
}

/// The parsed `[package]` table of the crate under test.
#[derive(Deserialize, Default, Debug)]
pub(in crate::internal) struct Package {
  /// The package name.
  pub name:     String,
  /// The edition, possibly inherited from the workspace.
  #[serde(default)]
  pub edition:  EditionOrInherit,
  /// The dependency resolver version, if specified.
  pub resolver: Option<String>,
}

/// A package edition that is either given directly or inherited from the
/// workspace via `edition.workspace = true`.
#[derive(Debug)]
pub(in crate::internal) enum EditionOrInherit {
  /// An edition specified directly.
  Edition(Edition),
  /// `edition.workspace = true`; resolved from the workspace manifest.
  Inherit,
}

/// A single dependency entry, accepting both the `"1.2.3"` shorthand and the
/// `{ version = "1.2.3", ... }` table form.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub(in crate::internal) struct GitSource {
  /// The git repository URL, kept under the manifest's `git` key.
  #[serde(rename = "git", skip_serializing_if = "Option::is_none")]
  pub repository: Option<String>,
  /// The git branch to use.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub branch:     Option<String>,
  /// The git tag to use.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub tag:        Option<String>,
  /// The git revision to use.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub rev:        Option<String>,
}

/// A single dependency entry, accepting both the `"1.2.3"` shorthand and the
/// `{ version = "1.2.3", ... }` table form.
#[derive(Clone, Debug)]
pub(in crate::internal) struct Dependency {
  /// The version requirement.
  pub version:          Option<String>,
  /// A path dependency's location.
  pub path:             Option<Directory>,
  /// Whether the dependency is optional.
  pub optional:         bool,
  /// Whether the dependency's default features are enabled.
  pub default_features: Option<bool>,
  /// The enabled features.
  pub features:         Vec<String>,
  /// A git dependency's source coordinates.
  pub git:              GitSource,
  /// Whether the dependency is inherited from the workspace.
  pub workspace:        bool,
  /// Any other keys, preserved verbatim for re-serialization.
  pub rest:             Map<String, Value>,
}

/// The table-form fields of a dependency entry, deserialized before conversion
/// into [`Dependency`].
#[derive(Deserialize, Default)]
struct DependencyFields {
  /// The version requirement.
  #[serde(default)]
  version:          Option<String>,
  /// A path dependency's location.
  #[serde(default)]
  path:             Option<Directory>,
  /// Whether the dependency is optional.
  #[serde(default)]
  optional:         bool,
  /// Whether the dependency's default features are enabled.
  #[serde(rename = "default-features", default)]
  default_features: Option<bool>,
  /// The enabled features.
  #[serde(default)]
  features:         Vec<String>,
  /// A git dependency's source coordinates.
  #[serde(flatten)]
  git:              GitSource,
  /// Whether the dependency is inherited from the workspace.
  #[serde(default)]
  workspace:        bool,
  /// Any other keys, preserved verbatim for re-serialization.
  #[serde(flatten)]
  rest:             Map<String, Value>,
}

/// The dependency tables under a `[target.'cfg(...)']` section.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub(in crate::internal) struct TargetDependencies {
  /// The target's `[dependencies]`.
  #[serde(default, skip_serializing_if = "Map::is_empty")]
  pub dependencies:     Map<String, Dependency>,
  /// The target's `[dev-dependencies]`.
  #[serde(default, alias = "dev-dependencies", skip_serializing_if = "Map::is_empty")]
  pub dev_dependencies: Map<String, Dependency>,
}

/// The crates patched for one registry in a `[patch.<registry>]` table.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(transparent)]
pub(in crate::internal) struct RegistryPatch {
  /// The per-crate patch entries.
  pub crates: Map<String, Patch>,
}

/// A single `[patch]` or `[replace]` entry.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub(in crate::internal) struct Patch {
  /// A path override's location.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub path: Option<PathBuf>,
  /// A git override's source coordinates.
  #[serde(flatten)]
  pub git:  GitSource,
  /// Any other keys, preserved verbatim for re-serialization.
  #[serde(flatten)]
  pub rest: Map<String, Value>,
}

impl Default for EditionOrInherit {
  fn default() -> Self {
    Self::Edition(Edition::default())
  }
}

impl<'de> Deserialize<'de> for EditionOrInherit {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: Deserializer<'de>,
  {
    struct EditionOrInheritVisitor;

    impl<'de> Visitor<'de> for EditionOrInheritVisitor {
      type Value = EditionOrInherit;

      fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("edition")
      }

      fn visit_str<E>(self, string: &str) -> Result<Self::Value, E>
      where
        E: de::Error,
      {
        Edition::deserialize(StrDeserializer::new(string)).map(EditionOrInherit::Edition)
      }

      fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
      where
        M: de::MapAccess<'de>,
      {
        // Deserialize only to validate the `workspace = true` shape; the
        // value itself carries no data we need to keep.
        let InheritEdition {
          workspace: _workspace,
        } = InheritEdition::deserialize(MapAccessDeserializer::new(map))?;
        Ok(EditionOrInherit::Inherit)
      }
    }

    deserializer.deserialize_any(EditionOrInheritVisitor)
  }
}

impl Serialize for Dependency {
  fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
  where
    S: Serializer,
  {
    let mut map = serializer.serialize_map(None)?;
    if let Some(version) = self.version.as_ref() {
      map.serialize_entry("version", version)?;
    }
    if let Some(path) = self.path.as_ref() {
      map.serialize_entry("path", path)?;
    }
    if self.optional {
      map.serialize_entry("optional", &self.optional)?;
    }
    if let Some(default_features) = self.default_features {
      map.serialize_entry("default-features", &default_features)?;
    }
    if !self.features.is_empty() {
      map.serialize_entry("features", &self.features)?;
    }
    if let Some(repository) = self.git.repository.as_ref() {
      map.serialize_entry("git", repository)?;
    }
    if let Some(branch) = self.git.branch.as_ref() {
      map.serialize_entry("branch", branch)?;
    }
    if let Some(tag) = self.git.tag.as_ref() {
      map.serialize_entry("tag", tag)?;
    }
    if let Some(rev) = self.git.rev.as_ref() {
      map.serialize_entry("rev", rev)?;
    }
    if self.workspace {
      map.serialize_entry("workspace", &self.workspace)?;
    }
    for (key, extra_value) in &self.rest {
      map.serialize_entry(key, extra_value)?;
    }
    map.end()
  }
}

impl<'de> Deserialize<'de> for Dependency {
  fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
  where
    D: Deserializer<'de>,
  {
    struct DependencyVisitor;

    impl<'de> Visitor<'de> for DependencyVisitor {
      type Value = Dependency;

      fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a version string like \"0.9.8\" or a dependency like { version = \"0.9.8\" }")
      }

      fn visit_str<E>(self, string: &str) -> Result<Self::Value, E>
      where
        E: de::Error,
      {
        Ok(Dependency {
          version:          Some(string.to_owned()),
          path:             None,
          optional:         false,
          default_features: Some(true),
          features:         Vec::new(),
          git:              GitSource::default(),
          workspace:        false,
          rest:             Map::new(),
        })
      }

      fn visit_map<M>(self, map: M) -> Result<Self::Value, M::Error>
      where
        M: de::MapAccess<'de>,
      {
        let fields = DependencyFields::deserialize(MapAccessDeserializer::new(map))?;
        Ok(fields.into_dependency())
      }
    }

    deserializer.deserialize_any(DependencyVisitor)
  }
}

impl DependencyFields {
  /// Converts deserialized table fields into the dependency representation used
  /// by the generated-project builder.
  #[allow(
    clippy::single_call_fn,
    reason = "the conversion names the boundary between serde's table helper and the dependency model used by project synthesis"
  )]
  fn into_dependency(self) -> Dependency {
    Dependency {
      version:          self.version,
      path:             self.path,
      optional:         self.optional,
      default_features: self.default_features,
      features:         self.features,
      git:              self.git,
      workspace:        self.workspace,
      rest:             self.rest,
    }
  }
}

#[cfg(test)]
mod tests {
  /// Dependency tables and serialized boolean fields.
  type BooleanObservations = (Map<String, Dependency>, Map<String, Dependency>, [Result<String, TomlSerError>; 2]);
  /// Native dependency parsing result.
  type DependencyParse = Result<Map<String, Dependency>, TomlDeError>;
  /// Manifest decoding observations for the missing and malformed inputs.
  type RejectedManifests = ([TempDir; 2], [PathBuf; 2], [ProjectResult<Manifest>; 2]);
  use std::fs;
  use std::io::ErrorKind;

  use serde::de::DeserializeOwned;
  use strict_test_support::PredicateFailure;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_that;
  use toml::de::Error as TomlDeError;
  use toml::ser::Error as TomlSerError;

  use super::*;
  use crate::internal::test_support::TestResult;

  const GIT_BRANCH_DEP: &str = r#"[dep]
git = "https://example.com/repo.git"
branch = "main"
"#;
  const UNKNOWN_KEY_DEP: &str = r#"[dep]
git = "https://example.com/repo.git"
package = "actual"
"#;
  const NATIVE_FIELDS: &str = r#"[dep]
count = 7
enabled = false
observed = 1979-05-27T07:32:00-07:00
text = "1979-05-27T07:32:00-07:00"
"#;
  const VERSION_DEP: &str = r#"[dep]
version = "1.0.0"
"#;
  const GIT_REV_PATCH: &str = r#"[dep]
git = "https://example.com/repo.git"
rev = "abc123"
"#;

  fn manifest_fixture(name: &'static str, manifest: &str) -> Result<(TempDir, Directory), TestFailure> {
    let fixture = TempDir::new(name)?;
    let manifest_dir = Directory::new(fixture.path().to_owned());
    fs::write(manifest_dir.join("Cargo.toml"), manifest).map_err(|source| TestFailure::Io {
      context: "manifest fixture can be written",
      source,
    })?;
    Ok((fixture, manifest_dir))
  }

  /// Parse and serialization observations with the complete expected output.
  #[derive(Debug)]
  struct RoundTrip<T> {
    /// Original parsed dependency table or native decoding error.
    parsed:   Result<Map<String, T>, TomlDeError>,
    /// Serialization is reached only after a successful parse.
    rendered: Option<Result<String, TomlSerError>>,
    /// Complete serialization contract.
    expected: String,
  }

  /// A rejected round trip retains both operation outcomes.
  type RoundTripFailure<T> = Box<PredicateFailure<RoundTrip<T>>>;

  fn ensure_round_trip<T>(input: &str, expected: &str) -> Result<RoundTrip<T>, RoundTripFailure<T>>
  where
    T: Serialize + DeserializeOwned,
  {
    let parsed = toml::from_str::<Map<String, T>>(input);
    let rendered = parsed.as_ref().ok().map(toml::to_string);
    ensure_that(
      RoundTrip {
        parsed,
        rendered,
        expected: expected.to_owned(),
      },
      "manifest entries round-trip through TOML unchanged",
      |checked_observed| {
        checked_observed.parsed.is_ok()
          && checked_observed
            .rendered
            .as_ref()
            .is_some_and(|serialization| serialization.as_ref().is_ok_and(|text| text == &checked_observed.expected))
      },
    )
    .map_err(Box::new)
  }

  fn ensure_unchanged<T>(input: &str) -> Result<RoundTrip<T>, RoundTripFailure<T>>
  where
    T: Serialize + DeserializeOwned,
  {
    ensure_round_trip(input, input)
  }

  fn git_source_matches(git: &GitSource, selectors: &[Option<&str>; 3]) -> bool {
    git.repository.as_deref() == Some("https://example.com/repo.git")
      && &[git.branch.as_deref(), git.tag.as_deref(), git.rev.as_deref()] == selectors
  }

  /// Preserve the selected repository and ref when a manifest entry is parsed and serialized.
  fn ensure_git_round_trip<T>(
    input: &str,
    git: impl Fn(&T) -> &GitSource,
    selectors: &[Option<&str>; 3],
  ) -> Result<RoundTrip<T>, RoundTripFailure<T>>
  where
    T: Serialize + DeserializeOwned,
  {
    let observed = ensure_unchanged::<T>(input)?;
    ensure_that(observed, "git entries retain their source through a round trip", |checked| {
      checked
        .parsed
        .as_ref()
        .is_ok_and(|parsed| parsed.get("dep").is_some_and(|entry| git_source_matches(git(entry), selectors)))
    })
    .map_err(Box::new)
  }

  fn has_no_git_source(git: &GitSource) -> bool {
    git.repository.is_none() && git.branch.is_none() && git.tag.is_none() && git.rev.is_none()
  }

  #[test]
  fn get_manifest_rewrites_dependency_paths_and_drops_self_dependency() -> TestResult<(TempDir, ProjectResult<Manifest>)> {
    let (fixture, manifest_dir) = manifest_fixture(
      "manifest-deps",
      r#"[dependencies]
local = { path = "local-crate" }
registry = "1.0.0"
trybuild = { path = "self" }

[dev-dependencies]
dev_local = { path = "dev-crate" }

[target.'cfg(unix)'.dev-dependencies]
target_dev = { path = "target-crate" }
"#,
    )?;

    let outcome = get_manifest(&manifest_dir);
    ensure_that(
      (fixture, outcome),
      "get manifest rewrites dependency paths and drops self dependency",
      |observation| {
        let checked_outcome = &observation.1;

        checked_outcome.as_ref().is_ok_and(|manifest| {
          !manifest.dependencies.contains_key("trybuild")
            && manifest
              .dependencies
              .get("local")
              .is_some_and(|dep| dep.path.as_ref().is_some_and(|path| path.as_ref().is_absolute()))
            && manifest
              .dev_dependencies
              .get("dev_local")
              .is_some_and(|dep| dep.path.as_ref().is_some_and(|path| path.as_ref().is_absolute()))
            && manifest
              .target
              .get("cfg(unix)")
              .and_then(|target| target.dev_dependencies.get("target_dev"))
              .is_some_and(|dep| dep.path.as_ref().is_some_and(|path| path.as_ref().is_absolute()))
            && manifest.dependencies.get("registry").is_some_and(|dep| dep.path.is_none())
        })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn workspace_manifest_rewrites_patch_replace_and_dependency_paths() -> TestResult<(TempDir, error::Result<WorkspaceManifest>)> {
    let (fixture, manifest_dir) = manifest_fixture(
      "workspace-manifest",
      r#"[workspace.package]
edition = "2024"

[workspace.dependencies]
shared = { path = "shared-crate" }
trybuild = { path = "self" }

[patch.crates-io]
patched = { path = "patched-crate" }
trybuild = { path = "patched-self" }

[replace]
"old:1.0.0" = { path = "replacement-crate" }
trybuild = { path = "replacement-self" }
"#,
    )?;

    let outcome = try_get_workspace_manifest(&manifest_dir);
    ensure_that(
      (fixture, outcome),
      "workspace manifest rewrites patch replace and dependency paths",
      |observation| {
        let checked_outcome = &observation.1;

        checked_outcome.as_ref().is_ok_and(|manifest| {
          manifest
            .workspace
            .dependencies
            .get("shared")
            .is_some_and(|dep| dep.path.as_ref().is_some_and(|path| path.as_ref().is_absolute()))
            && !manifest.workspace.dependencies.contains_key("trybuild")
            && manifest
              .patch
              .get("crates-io")
              .is_some_and(|registry| !registry.crates.contains_key("trybuild"))
            && manifest
              .patch
              .get("crates-io")
              .and_then(|registry| registry.crates.get("patched"))
              .and_then(|patch| patch.path.as_ref())
              .is_some_and(|path| path.is_absolute())
            && manifest
              .replace
              .get("old:1.0.0")
              .is_some_and(|patch| patch.path.as_ref().is_some_and(|path| path.is_absolute()))
            && !manifest.replace.contains_key("trybuild")
        })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn rejected_manifest_preserves_its_path_and_native_failure() -> TestResult<RejectedManifests> {
    let missing = TempDir::new("manifest-missing-file")?;
    let missing_dir = Directory::new(missing.path());
    let (malformed, malformed_dir) = manifest_fixture("manifest-malformed", "[package\nname = 'broken'")?;
    let paths = [missing_dir.join("Cargo.toml"), malformed_dir.join("Cargo.toml")];
    let results = [get_manifest(&missing_dir), get_manifest(&malformed_dir)];

    ensure_that(
      ([missing, malformed], paths, results),
      "manifest reads retain the requested paths and distinguish missing files from invalid TOML",
      |observation| match observation.2 {
        [
          Err(ProjectError::GetManifest(ref missing_path, ref missing_error)),
          Err(ProjectError::GetManifest(ref malformed_path, ref malformed_error)),
        ] => {
          [missing_path, malformed_path].into_iter().eq(&observation.1)
            && matches!(**missing_error, error::TryBuildError::Sys(SysError::Io(ref source)) if source.kind() == ErrorKind::NotFound)
            && matches!(**malformed_error, error::TryBuildError::Project(ProjectError::TomlDe(_)))
        }
        _ => false,
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn package_edition_accepts_strings_and_rejects_invalid_inheritance() -> TestResult<[Result<Package, TomlDeError>; 5]> {
    let outcomes = [
      toml::from_str::<Package>("name = 'demo'\nedition = '2024'"),
      toml::from_str::<Package>("name = 'demo'\nedition = { workspace = true }"),
      toml::from_str::<Package>("name = 'demo'\nedition = { workspace = false }"),
      toml::from_str::<Package>("name = 'demo'\nedition = { workspace = 'yes' }"),
      toml::from_str::<Package>("name = 'demo'\nedition = 2024"),
    ];
    ensure_that(
      outcomes,
      "explicit and inherited editions parse while invalid inheritance is rejected",
      |checked_outcomes| {
        matches!(checked_outcomes, &[
          Ok(Package {
            edition: EditionOrInherit::Edition(Edition::E2024),
            ..
          }),
          Ok(Package {
            edition: EditionOrInherit::Inherit,
            ..
          }),
          Err(_),
          Err(_),
          Err(_),
        ])
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn non_string_non_table_dependencies_are_rejected() -> TestResult<DependencyParse> {
    ensure_that(
      toml::from_str::<Map<String, Dependency>>("dep = 1"),
      "dependency entries reject non-string, non-table values",
      Result::is_err,
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn git_table_dependency_round_trips() -> Result<(), RoundTripFailure<Dependency>> {
    ensure_git_round_trip(GIT_BRANCH_DEP, |dependency: &Dependency| &dependency.git, &[
      Some("main"),
      None,
      None,
    ])
    .map(drop)
  }

  #[test]
  fn dependency_tables_round_trip_git_tags_and_revisions() -> Result<(), RoundTripFailure<Dependency>> {
    let observed = ensure_unchanged::<Dependency>(
      "[revision]\ngit = \"https://example.com/repo.git\"\nrev = \"abc123\"\n\n[tagged]\ngit = \"https://example.com/repo.git\"\ntag = \
       \"v1\"\n",
    )?;
    ensure_that(observed, "dependency tables preserve both git ref forms", |checked| {
      checked.parsed.as_ref().is_ok_and(|entries| {
        entries
          .get("revision")
          .is_some_and(|entry| git_source_matches(&entry.git, &[None, None, Some("abc123")]))
          && entries
            .get("tagged")
            .is_some_and(|entry| git_source_matches(&entry.git, &[None, Some("v1"), None]))
      })
    })
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  fn string_shorthand_still_parses() -> Result<(), RoundTripFailure<Dependency>> {
    let observed = ensure_round_trip::<Dependency>(
      r#"dep = "1.0.0"
"#,
      r#"[dep]
version = "1.0.0"
default-features = true
"#,
    )?;

    ensure_that(observed, "string shorthand still parses", |checked_observed| {
      checked_observed.parsed.as_ref().is_ok_and(|parsed| {
        parsed
          .get("dep")
          .is_some_and(|dep| dep.version.as_deref() == Some("1.0.0") && dep.default_features == Some(true) && has_no_git_source(&dep.git))
      })
    })
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  fn unknown_keys_flow_to_rest() -> Result<(), RoundTripFailure<Dependency>> {
    let observed = ensure_unchanged::<Dependency>(UNKNOWN_KEY_DEP)?;

    ensure_that(observed, "unknown keys flow to rest", |checked_observed| {
      checked_observed.parsed.as_ref().is_ok_and(|parsed| {
        parsed
          .get("dep")
          .is_some_and(|dep| git_source_matches(&dep.git, &[None; 3]) && dep.rest.contains_key("package"))
      })
    })
    .map(drop)
    .map_err(Box::new)
  }

  /// A date and a quoted date must stay distinct when Cargo fields pass through the model.
  fn ensure_native_fields<T>(rest: impl Fn(&T) -> &Map<String, Value>) -> Result<RoundTrip<T>, RoundTripFailure<T>>
  where
    T: Serialize + DeserializeOwned,
  {
    let observed = ensure_unchanged::<T>(NATIVE_FIELDS)?;
    ensure_that(observed, "unrecognized fields keep their native TOML types", |checked| {
      let Some(fields) = checked.parsed.as_ref().ok().and_then(|entries| entries.get("dep")).map(&rest) else {
        return false;
      };
      fields.get("count").and_then(Value::as_integer) == Some(7)
        && fields.get("enabled").and_then(Value::as_bool) == Some(false)
        && fields.get("observed").is_some_and(Value::is_datetime)
        && fields.get("text").and_then(Value::as_str) == Some("1979-05-27T07:32:00-07:00")
    })
    .map_err(Box::new)
  }

  #[test]
  fn dependency_fields_retain_toml_types() -> Result<(), RoundTripFailure<Dependency>> {
    ensure_native_fields(|dependency: &Dependency| &dependency.rest).map(drop)
  }

  #[test]
  fn patch_fields_retain_toml_types() -> Result<(), RoundTripFailure<Patch>> {
    ensure_native_fields(|patch: &Patch| &patch.rest).map(drop)
  }

  #[test]
  fn dependency_boolean_flags_serialize_only_when_enabled() -> TestResult<BooleanObservations> {
    let mut enabled = Map::new();
    let _inserted_enabled = enabled.insert("dep".to_owned(), Dependency {
      version:          Some("1.0.0".to_owned()),
      path:             None,
      optional:         true,
      default_features: None,
      features:         Vec::new(),
      git:              GitSource::default(),
      workspace:        true,
      rest:             Map::new(),
    });
    let mut disabled = Map::new();
    let _inserted_disabled = disabled.insert("dep".to_owned(), Dependency {
      version:          Some("1.0.0".to_owned()),
      path:             None,
      optional:         false,
      default_features: None,
      features:         Vec::new(),
      git:              GitSource::default(),
      workspace:        false,
      rest:             Map::new(),
    });

    let rendered = [toml::to_string(&enabled), toml::to_string(&disabled)];
    ensure_that((enabled, disabled, rendered),
"dependency flags serialize only when enabled",
|observation| {
let checked_rendered = &observation.2;

        matches!(checked_rendered, [Ok(enabled_text), Ok(disabled_text)] if enabled_text.contains("optional = true") && enabled_text.contains("workspace = true")
        && !disabled_text.contains("optional") && !disabled_text.contains("workspace"))

})
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn absent_git_fields_stay_omitted() -> Result<(), RoundTripFailure<Dependency>> {
    let observed = ensure_unchanged::<Dependency>(VERSION_DEP)?;

    ensure_that(observed, "absent git fields stay omitted", |checked_observed| {
      checked_observed
        .parsed
        .as_ref()
        .is_ok_and(|parsed| parsed.get("dep").is_some_and(|dep| has_no_git_source(&dep.git)))
    })
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  fn patch_entry_round_trips() -> Result<(), RoundTripFailure<Patch>> {
    ensure_git_round_trip(GIT_REV_PATCH, |patch: &Patch| &patch.git, &[None, None, Some("abc123")]).map(drop)
  }
}
