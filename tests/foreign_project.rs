//! Integration coverage for crates outside trybuild's own workspace.
//!
//! The parent test writes tiny synthetic crates, then re-execs ignored children
//! with `CARGO_MANIFEST_DIR` and cwd pointed at those crates. This covers the
//! generated-project setup paths using real cargo metadata and dependency builds.

#[cfg(test)]
mod tests {
  use std::fs;
  use std::io;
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
  use toml::de::Error as TomlDeError;

  /// A distinctive compiler diagnostic from the broken dependency fixture.
  const DEPENDENCY_DIAGNOSTIC: &str = "foreign dependency build failed";

  /// The dependency aliases deliberately inherited by the profile fixture.
  const INHERITED_ALIASES: [&str; 4] = ["normal_dep", "dev_dep", "target_dep", "target_dev_dep"];

  /// The complete generated feature table for the feature fixture's source features.
  const TRANSLATED_FEATURES: [(&str, &[&str]); 6] = [
    ("build", &["feature-member/build"]),
    ("chain", &["feature-member/chain", "dev"]),
    ("dev", &["feature-member/dev", "helper/extra"]),
    ("implicit", &["feature-member/implicit", "gated"]),
    ("replaced", &["feature-member/replaced"]),
    ("weak", &["feature-member/weak", "opt/extra"]),
  ];

  /// Temporary projects, silent child captures, the human run, and the generated lockfile.
  type ForeignObservations = (
    [TempDir; 3],
    [Result<CapturedBinary, TestFailure>; 3],
    Result<CapturedBinary, TestFailure>,
    PathBuf,
  );

  /// The isolated crate and the full child result from compiling its pass case.
  type ForeignCapture = (TempDir, Result<CapturedBinary, TestFailure>);

  /// The real workspace, child capture, and complete generated manifest parse.
  type WorkspaceObservation = (TempDir, Result<CapturedBinary, TestFailure>, GeneratedManifest);

  /// Reading and decoding the output can fail independently of the runner.
  type GeneratedManifest = io::Result<Result<toml::Table, TomlDeError>>;

  /// Fixture setup and native captured outcomes remain distinct failures.
  #[derive(Debug, thiserror::Error)]
  enum ForeignError {
    #[error(transparent)]
    Fixture(#[from] TestFailure),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Observation(#[from] Box<PredicateFailure<ForeignObservations>>),
    #[error(transparent)]
    Capture(#[from] Box<PredicateFailure<ForeignCapture>>),
  }

  /// Workspace setup and the resulting evidence carry their own failures.
  #[derive(Debug, thiserror::Error)]
  enum WorkspaceError {
    #[error(transparent)]
    Fixture(#[from] TestFailure),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error(transparent)]
    Observation(#[from] Box<PredicateFailure<WorkspaceObservation>>),
  }

  /// Complete report or setup failure from an isolated foreign crate.
  type ChildResult = Result<(), Box<PredicateFailure<Result<trybuild::Report, trybuild::TryBuildError>>>>;

  /// The human runner's typed result, independent of whatever it printed.
  type HumanChildResult = Result<(), Box<PredicateFailure<Result<(), trybuild::TryBuildError>>>>;

  fn write_foreign_crate(root: &Path, package: &str, lib_rs: &str) -> Result<(), TestFailure> {
    write_library(
      root,
      &format!("[package]\nname = \"{package}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n"),
      lib_rs,
    )
    .map_err(|source| TestFailure::Io {
      context: "foreign library fixture can be written",
      source,
    })?;
    write_pass_fixture(root, "fn main() {}\n").map_err(|source| TestFailure::Io {
      context: "foreign crate pass fixture can be written",
      source,
    })
  }

  /// Write a library and its manifest at the crate's actual location.
  fn write_library(root: &Path, manifest: &str, lib_rs: &str) -> io::Result<()> {
    let source_dir = root.join("src");
    fs::create_dir_all(&source_dir)?;
    fs::write(root.join("Cargo.toml"), manifest)?;
    fs::write(source_dir.join("lib.rs"), lib_rs)
  }

  /// Place the pass case where the child runner registers it.
  fn write_pass_fixture(root: &Path, input: &str) -> io::Result<()> {
    let ui = root.join("tests").join("ui");
    fs::create_dir_all(&ui)?;
    fs::write(ui.join("pass.rs"), input)
  }

  /// Write a compile-fail case and a snapshot that its diagnostic cannot match.
  fn write_stale_case(root: &Path, name: &str, input: &str) -> Result<(), TestFailure> {
    let case = root.join("tests").join("ui").join(name);
    fs::write(case.with_extension("rs"), input)
      .and_then(|()| fs::write(case.with_extension("stderr"), "error: stale snapshot\n"))
      .map_err(|source| TestFailure::Io {
        context: "compile-fail case and its stale snapshot can be written",
        source,
      })
  }

  /// Writes a minimal library crate used as an external path dependency.
  fn write_path_dependency(root: &Path, package: &str, lib_rs: &str) -> Result<(), TestFailure> {
    write_library(
      root,
      &format!("[package]\nname = \"{package}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n"),
      lib_rs,
    )
    .map_err(|source| TestFailure::Io {
      context: "path dependency fixture can be written",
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
    let lockfile_child = capture_ignored_test_with("tests::pass_foreign_case_child", |request| {
      configure_foreign_child(request, lock_crate.path(), &lock_target);
    });

    let broken_crate = TempDir::new("foreign-broken")?;
    write_foreign_crate(
      broken_crate.path(),
      "trybuild-foreign-broken",
      &format!("compile_error!({DEPENDENCY_DIAGNOSTIC:?});\n"),
    )?;
    let broken_target = broken_crate.child("target-root");
    let dependency_child = capture_ignored_test_with("tests::dependency_build_failure_child", |request| {
      configure_foreign_child(request, broken_crate.path(), &broken_target);
    });
    let human_dependency_child = capture_ignored_test_with("tests::dependency_build_failure_human_child", |request| {
      configure_foreign_child(request, broken_crate.path(), &broken_target);
      request.environment.push(EnvironmentChange::Set {
        name:  "CARGO_TERM_COLOR".into(),
        value: "never".into(),
      });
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
    write_stale_case(&path_crate, "nested", "fn main() { nested_dev::need_u8(\"wrong\"); }\n")?;
    let path_target = path_fixture.child("target-root");
    let path_dependency_child = capture_ignored_test_with("tests::nested_dev_path_dependency_child", |request| {
      configure_foreign_child(request, &path_crate, &path_target);
    });

    ensure_that(
      (
        [lock_crate, broken_crate, path_fixture],
        [lockfile_child, dependency_child, path_dependency_child],
        human_dependency_child,
        generated_lockfile,
      ),
      "foreign setup and normalization stay silent in try_run, while run replays the dependency diagnostic once",
      |checked| {
        checked.3.exists()
          && checked.1.iter().all(|result| {
            result
              .as_ref()
              .is_ok_and(|capture| capture.output.status.success() && capture.output.stderr.is_empty())
          })
          && checked.2.as_ref().is_ok_and(dependency_diagnostic_was_replayed)
      },
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }

  /// Require the dependency diagnostic to be replayed once before the human setup error.
  #[allow(
    clippy::single_call_fn,
    reason = "the replay oracle checks the human child's captured stderr independently of the typed setup outcome it validates"
  )]
  fn dependency_diagnostic_was_replayed(capture: &CapturedBinary) -> bool {
    let stderr = String::from_utf8_lossy(&capture.output.stderr);
    let diagnostic = format!("error: {DEPENDENCY_DIAGNOSTIC}");
    let mut diagnostics = stderr.lines().filter(|line| *line == diagnostic);
    capture.output.status.success()
      && diagnostics.next().is_some()
      && diagnostics.next().is_none()
      && stderr
        .split_once(&diagnostic)
        .is_some_and(|(_, remaining)| remaining.contains("cargo failed to build the generated project's dependencies"))
  }

  /// Materialize a member whose generated UI crate needs the workspace's profile and inherited
  /// dependencies.
  #[allow(
    clippy::single_call_fn,
    reason = "the workspace fixture independently defines path resolution, inheritance, and compilation inputs for the real child"
  )]
  fn write_profile_workspace(workspace: &TempDir, member: &Path) -> Result<(), WorkspaceError> {
    fs::create_dir_all(workspace.child(".cargo"))?;
    fs::write(
      workspace.child(".cargo/config.toml"),
      "[registries.fixture]\nindex = 'sparse+https://example.invalid/'\n",
    )?;
    fs::write(
      workspace.child("Cargo.toml"),
      r#"
[workspace]
members = ["member"]
resolver = "3"

[workspace.dependencies]
normal_dep = { package = "profile-library", path = "deps/normal_dep", version = "=0.0.0", registry = "fixture" }
dev_dep = { path = "deps/dev_dep" }
target_dep = { path = "deps/target_dep" }
target_dev_dep = { path = "deps/target_dev_dep" }
build_dep = { path = "deps/build_dep" }
local_dep = { path = "deps/local_dep" }
unused_dep = { path = "deps/unused_dep" }

[profile.dev]
debug-assertions = false

[profile.dev.build-override]
debug-assertions = true
"#,
    )?;
    for name in INHERITED_ALIASES.into_iter().chain(["build_dep", "unused_dep", "local_dep"]) {
      let package = if name == "normal_dep" { "profile-library" } else { name };
      write_path_dependency(&workspace.child("deps").join(name), package, "pub fn witness() {}\n")?;
    }
    write_library(
      member,
      r#"
[package]
name = "profile-member"
version = "0.0.0"
edition = "2024"

[dependencies]
normal_dep.workspace = true
local_dep = { path = "../deps/local_dep" }

[dev-dependencies]
dev_dep.workspace = true

[build-dependencies]
build_dep.workspace = true

[target.'cfg(all())'.dependencies]
target_dep.workspace = true

[target.'cfg(all())'.dev-dependencies]
target_dev_dep.workspace = true
"#,
      "pub fn witness() {}\n",
    )?;
    fs::write(
      member.join("build.rs"),
      r#"
#[cfg(not(debug_assertions))]
compile_error!("the member build script must use the workspace build override");

fn main() {
    build_dep::witness();
}
"#,
    )?;
    write_pass_fixture(
      member,
      r#"
#[cfg(debug_assertions)]
compile_error!("the generated crate must use the workspace profile");

fn main() {
    normal_dep::witness();
    local_dep::witness();
    dev_dep::witness();
    target_dep::witness();
    target_dev_dep::witness();
}
"#,
    )?;
    Ok(())
  }

  /// Check the child's expected Cargo outcome and the corresponding generated manifest together.
  fn ensure_generated_case(
    fixture: TempDir,
    member: &Path,
    package: &str,
    child_name: &'static str,
    context: &'static str,
    accepts: fn(&GeneratedManifest) -> bool,
  ) -> Result<(), WorkspaceError> {
    let target = fixture.child("target-root");
    let child = capture_ignored_test_with(child_name, |request| {
      configure_foreign_child(request, member, &target);
    });
    let generated_path = target.join("tests/trybuild").join(package).join("Cargo.toml");
    let generated = fs::read_to_string(generated_path).map(|source| toml::from_str::<toml::Table>(&source));
    ensure_that((fixture, child, generated), context, |checked| {
      checked
        .1
        .as_ref()
        .is_ok_and(|capture| capture.output.status.success() && capture.output.stderr.is_empty())
        && accepts(&checked.2)
    })
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }

  #[test]
  fn generated_project_inherits_the_workspace_profile_and_only_used_dependencies() -> Result<(), WorkspaceError> {
    let workspace = TempDir::new("foreign-profile")?;
    let member = workspace.child("member");
    write_profile_workspace(&workspace, &member)?;
    ensure_generated_case(
      workspace,
      &member,
      "profile-member",
      "tests::pass_foreign_case_child",
      "the case and member build script use their respective profiles, and the generated manifest inherits only UI dependencies",
      retains_used_inheritance,
    )
  }

  #[test]
  fn inherited_path_must_satisfy_the_registry_version() -> Result<(), WorkspaceError> {
    let workspace = TempDir::new("foreign-version")?;
    let member = workspace.child("member");
    write_profile_workspace(&workspace, &member)?;
    fs::write(
      workspace.child("deps/normal_dep/Cargo.toml"),
      "[package]\nname = 'profile-library'\nversion = '0.0.1'\nedition = '2024'\n",
    )?;
    ensure_generated_case(
      workspace,
      &member,
      "profile-member",
      "tests::incompatible_version_child",
      "the generated project retains the rejected version requirement",
      retains_used_inheritance,
    )
  }

  /// Materialize a crate whose features name a dev-dependency, a build-dependency, an optional
  /// dependency, and an optional dependency that a same-named dev-dependency replaces in the
  /// generated project. Each dependency is a library with an `extra` feature.
  #[allow(
    clippy::single_call_fn,
    reason = "the feature fixture defines every dependency kind a feature entry can name for the real generated-manifest check"
  )]
  fn write_feature_crate(fixture: &TempDir, member: &Path) -> Result<(), WorkspaceError> {
    for name in ["helper", "opt", "builder", "gated"] {
      write_library(
        &fixture.child("deps").join(name),
        &format!("[package]\nname = \"{name}\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[features]\nextra = []\n"),
        "pub fn witness() {}\n",
      )?;
    }
    write_library(
      member,
      r#"
[package]
name = "feature-member"
version = "0.0.0"
edition = "2024"

[workspace]

[dependencies]
opt = { path = "../deps/opt", optional = true }
gated = { path = "../deps/gated", optional = true }

[dev-dependencies]
helper = { path = "../deps/helper" }
opt = { path = "../deps/opt" }

[build-dependencies]
builder = { path = "../deps/builder" }

[features]
build = ["builder/extra"]
chain = ["dev"]
dev = ["helper/extra"]
implicit = ["gated"]
replaced = ["opt"]
weak = ["opt?/extra"]
"#,
      "pub fn witness() {}\n",
    )?;
    fs::write(member.join("build.rs"), "fn main() {}\n")?;
    write_pass_fixture(member, "fn main() {\n    helper::witness();\n    opt::witness();\n}\n")?;
    Ok(())
  }

  #[test]
  fn generated_project_keeps_feature_entries_naming_its_declared_dependencies() -> Result<(), WorkspaceError> {
    let fixture = TempDir::new("foreign-features")?;
    let member = fixture.child("project");
    write_feature_crate(&fixture, &member)?;
    ensure_generated_case(
      fixture,
      &member,
      "feature-member",
      "tests::pass_foreign_case_child",
      "Cargo accepts the generated manifest, whose features keep entries naming declared dependencies or features and drop the rest",
      translates_features,
    )
  }

  /// Require the child to succeed without writing to stderr.
  fn ensure_silent_success(
    fixture: TempDir,
    child: Result<CapturedBinary, TestFailure>,
    context: &'static str,
  ) -> Result<(), ForeignError> {
    ensure_that((fixture, child), context, |checked| {
      checked
        .1
        .as_ref()
        .is_ok_and(|capture| capture.output.status.success() && capture.output.stderr.is_empty())
    })
    .map(drop)
    .map_err(Box::new)
    .map_err(Into::into)
  }

  #[test]
  fn try_run_applies_its_compiler_configuration_with_encoded_host_flags() -> Result<(), ForeignError> {
    let fixture = TempDir::new("foreign-encoded-flags")?;
    write_foreign_crate(fixture.path(), "foreign-encoded", "pub fn witness() {}\n")?;
    write_pass_fixture(
      fixture.path(),
      r#"
#[cfg(not(trybuild))]
compile_error!("the generated compiler must see trybuild's cfg");
#[cfg(strict_trybuild_host_only)]
compile_error!("a host-only cfg reached the generated compiler");

fn main() {}
"#,
    )?;
    let child = capture_ignored_test_with("tests::pass_foreign_case_child", |request| {
      configure_foreign_child(request, fixture.path(), &fixture.child("target-root"));
      request.environment.push(EnvironmentChange::Set {
        name:  "CARGO_ENCODED_RUSTFLAGS".into(),
        value: "--cfg\u{1f}strict_trybuild_host_only".into(),
      });
    });
    ensure_silent_success(
      fixture,
      child,
      "the generated compiler uses trybuild's configuration under encoded host flags",
    )
  }

  #[test]
  fn try_run_rewrites_locations_in_build_script_output() -> Result<(), ForeignError> {
    let fixture = TempDir::new("foreign-out-dir")?;
    write_foreign_crate(
      fixture.path(),
      "foreign-out-dir",
      "include!(concat!(env!(\"OUT_DIR\"), \"/generated.rs\"));\n",
    )?;
    fs::write(
      fixture.child("build.rs"),
      r#"
use std::env;
use std::fs;
use std::io;
use std::path::Path;

fn main() -> io::Result<()> {
    let out_dir = env::var_os("OUT_DIR").ok_or(io::ErrorKind::NotFound)?;
    fs::write(Path::new(&out_dir).join("generated.rs"), "pub fn need_u8(_: u8) {}\n")
}
"#,
    )?;
    write_stale_case(fixture.path(), "generated", "fn main() { foreign_out_dir::need_u8(\"wrong\"); }\n")?;
    let child = capture_ignored_test_with("tests::build_script_output_child", |request| {
      configure_foreign_child(request, fixture.path(), &fixture.child("target-root"));
    });
    ensure_silent_success(fixture, child, "a location in the output of a real build script is rewritten")
  }

  /// Check the manifest's exact inheritance set independent of the child's execution result.
  #[allow(
    clippy::single_call_fn,
    reason = "the generated manifest oracle checks parsed dependency aliases separately from compilation under the inherited profile"
  )]
  fn retains_used_inheritance(generated: &GeneratedManifest) -> bool {
    let Some(manifest) = decoded_manifest(generated) else {
      return false;
    };
    let Some(deps) = manifest
      .get("workspace")
      .and_then(|workspace| workspace.get("dependencies"))
      .and_then(toml::Value::as_table)
    else {
      return false;
    };
    let local = |entry: &toml::Value| {
      entry
        .get("path")
        .and_then(toml::Value::as_str)
        .is_some_and(|path| Path::new(path).is_relative())
    };
    let field = |key| {
      deps
        .get("normal_dep")
        .and_then(|dep| dep.get(key))
        .and_then(toml::Value::as_str)
    };
    deps.len() == INHERITED_ALIASES.len()
      && INHERITED_ALIASES.into_iter().all(|alias| deps.get(alias).is_some_and(local))
      && field("package") == Some("profile-library")
      && field("version") == Some("=0.0.0")
      && field("registry") == Some("fixture")
      && manifest
        .get("dependencies")
        .and_then(|entries| entries.get("local_dep"))
        .is_some_and(local)
      && manifest
        .get("bin")
        .and_then(toml::Value::as_array)
        .is_some_and(|bins| bins.len() == 2 && bins.iter().all(local))
  }

  /// Check the generated feature table against the fixture's complete expected translation.
  #[allow(
    clippy::single_call_fn,
    reason = "the feature oracle compares the parsed generated feature table with every expected entry independently of compilation"
  )]
  fn translates_features(generated: &GeneratedManifest) -> bool {
    decoded_manifest(generated)
      .and_then(|manifest| manifest.get("features"))
      .and_then(toml::Value::as_table)
      .is_some_and(|features| {
        features.len() == TRANSLATED_FEATURES.len()
          && TRANSLATED_FEATURES.iter().all(|&(name, enables)| {
            features
              .get(name)
              .and_then(toml::Value::as_array)
              .is_some_and(|values| values.iter().map(toml::Value::as_str).eq(enables.iter().copied().map(Some)))
          })
      })
  }

  /// The generated manifest, when it was both read and decoded.
  fn decoded_manifest(generated: &GeneratedManifest) -> Option<&toml::Table> {
    generated.as_ref().ok().and_then(|decoded| decoded.as_ref().ok())
  }

  #[test]
  #[ignore = "driven by the foreign project fixtures via capture_ignored_test_with"]
  fn pass_foreign_case_child() -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");

    ensure_that(
      cases.try_run(trybuild::Update::Verify),
      "the generated foreign pass case compiles and runs",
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
  #[ignore = "driven by inherited_path_must_satisfy_the_registry_version via capture_ignored_test_with"]
  fn incompatible_version_child() -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");
    ensure_that(
      cases.try_run(trybuild::Update::Verify),
      "Cargo rejects the inherited path with its mismatched version",
      |outcome| {
        matches!(outcome, &Err(trybuild::TryBuildError::Build(trybuild::BuildError::DependencyBuild(ref build)))
        if build.output.contains("profile-library") && build.output.contains("0.0.0") && build.output.contains("0.0.1"))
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
      "try_run retains the dependency's compiler diagnostic in its typed failure",
      retains_dependency_diagnostic,
    )
    .map(drop)
    .map_err(Box::new)
  }

  #[test]
  #[ignore = "driven by the foreign dependency build failure test via capture_ignored_test_with"]
  fn dependency_build_failure_human_child() -> HumanChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.pass("tests/ui/pass.rs");

    ensure_that(
      cases.run(),
      "the human runner still returns the captured compiler diagnostic as a typed failure",
      retains_dependency_diagnostic,
    )
    .map(drop)
    .map_err(Box::new)
  }

  /// Check the real Cargo failure payload without replacing the typed result.
  fn retains_dependency_diagnostic<T>(outcome: &Result<T, trybuild::TryBuildError>) -> bool {
    matches!(outcome, &Err(trybuild::TryBuildError::Build(trybuild::BuildError::DependencyBuild(ref build)))
      if build.output.contains(DEPENDENCY_DIAGNOSTIC))
  }

  #[test]
  #[ignore = "driven by try_run_sets_up_foreign_projects_and_normalizes_nested_path_dependencies via capture_ignored_test_with"]
  fn nested_dev_path_dependency_child() -> ChildResult {
    ensure_normalized_mismatch("tests/ui/nested.rs", "nested dev path dependency child", |actual| {
      actual.contains("$NESTED_DEV/src/lib.rs")
        && !actual.contains("$PARENT_DEP/nested/src/lib.rs")
        && !actual.contains("/deps/parent/nested")
    })
  }

  #[test]
  #[ignore = "driven by try_run_rewrites_locations_in_build_script_output via capture_ignored_test_with"]
  fn build_script_output_child() -> ChildResult {
    ensure_normalized_mismatch(
      "tests/ui/generated.rs",
      "the generated file's location names its crate and omits the line number",
      |actual| actual.contains("--> $OUT_DIR[foreign-out-dir]/generated.rs\n") && !actual.contains("/out/generated.rs"),
    )
  }

  /// Run the compile-fail case at `path` against its stale snapshot. Require the normalized
  /// diagnostic to satisfy `accepts`.
  fn ensure_normalized_mismatch(path: &str, context: &'static str, accepts: fn(&str) -> bool) -> ChildResult {
    let mut cases = trybuild::TestCases::new();
    cases.compile_fail(path);

    ensure_that(cases.try_run(trybuild::Update::Verify), context, |outcome| {
      let diagnostic = outcome
        .as_ref()
        .ok()
        .and_then(|report| report.cases.first())
        .map(|case| &case.outcome);
      let Some(&Err(trybuild::TryBuildError::Diagnostics(trybuild::DiagnosticsError::Mismatch(ref detail)))) = diagnostic else {
        return false;
      };
      accepts(&detail.actual)
    })
    .map(drop)
    .map_err(Box::new)
  }
}
