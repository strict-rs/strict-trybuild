//! Constructing and invoking `cargo` subprocesses: building or checking the
//! synthesized test binaries, running pass-tests, and reading `cargo metadata`.

use std::env;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs::File;
use std::io;
use std::io::IsTerminal as _;
use std::iter;
use std::path::Path;
use std::path::PathBuf;

use serde_derive::Deserialize;
use strict_standard::EnvironmentChange;
use strict_standard::OutputPolicy;
use strict_standard::ProcessExecutor;
use strict_standard::ProcessOutput;
use strict_standard::ProcessRequest;
use strict_standard::SystemEffects;
use target_tuple::TARGET;

use crate::internal::build::BuildError;
use crate::internal::build::BuildOutput;
use crate::internal::build::MetadataFailure;
use crate::internal::build::Result;
use crate::internal::error;
use crate::internal::model::Name;
use crate::internal::project::KeepGoing;
use crate::internal::project::Project;
use crate::internal::project::rustflags;
use crate::internal::project::rustflags::RustcThreads;
use crate::internal::sys::SysError;
use crate::internal::sys::directory::Directory;

/// The subset of `cargo metadata --format-version=1` output trybuild reads.
#[derive(Deserialize, Debug)]
pub(in crate::internal) struct Metadata {
  /// The workspace's target directory.
  pub target_directory: Directory,
  /// The directory containing the workspace root manifest.
  pub workspace_root:   Directory,
  /// One entry per workspace member package.
  pub packages:         Vec<PackageMetadata>,
}

/// The subset of a single package's `cargo metadata` entry trybuild reads.
#[derive(Deserialize, Debug)]
pub(in crate::internal) struct PackageMetadata {
  /// The package name.
  pub name:          String,
  /// The package's build targets, inspected to detect a library target.
  pub targets:       Vec<BuildTarget>,
  /// Absolute path to the package's `Cargo.toml`.
  pub manifest_path: PathBuf,
}

/// One build target of a package, reduced to the field trybuild inspects.
#[derive(Deserialize, Debug)]
pub(in crate::internal) struct BuildTarget {
  /// The target's crate types, e.g. `["lib"]` or `["bin"]`.
  pub crate_types: Vec<String>,
}

/// Where to send the captured stderr of the one-time dependency build.
#[derive(Clone, Copy, Debug)]
pub(in crate::internal) enum DependencyOutput {
  /// Retain stderr for typed setup errors without writing to the terminal.
  Capture,
  /// Retain stderr and replay it to the human runner's output stream.
  Replay,
}

/// Deterministic Cargo request planner and executor.
#[derive(Debug)]
struct CargoContext<E> {
  /// Shared process capability.
  executor: E,
  /// Cargo program selected by the host or a deterministic test.
  program:  OsString,
  /// Whether the selected host compiler flags enable coverage instrumentation.
  coverage: bool,
  /// Whether replayed Cargo stderr should request terminal colors.
  color:    bool,
}

impl<E> CargoContext<E>
where
  E: ProcessExecutor,
{
  /// Construct an unconfigured Cargo request.
  fn raw_request<I, S>(&self, arguments: I) -> ProcessRequest
  where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
  {
    let mut request = ProcessRequest::new(self.program.clone(), arguments);
    request.stdout = OutputPolicy::Capture;
    request.stderr = OutputPolicy::Capture;
    request
  }

  /// Construct a project Cargo request with trybuild's deterministic environment
  /// and Rust flags.
  fn project_request<I, S>(&self, project: &Project, arguments: I) -> ProcessRequest
  where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
  {
    self.project_request_with_flags(project, project.rustc_threads.flags(), arguments)
  }

  /// Build a request using either the ordinary compile flags or the probe flags.
  fn project_request_with_flags<I, S>(&self, project: &Project, extra_rustflags: &[&'static str], arguments: I) -> ProcessRequest
  where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
  {
    let rustflags = rustflags::toml_from(self.coverage, extra_rustflags);
    let mut request = self.raw_request(
      [
        OsString::from("--offline"),
        OsString::from(format!("--config=build.rustflags={rustflags}")),
        OsString::from(format!("--config=target.{TARGET}.rustflags={rustflags}")),
      ]
      .into_iter()
      .chain(arguments.into_iter().map(Into::into)),
    );
    configure_project_process(&mut request, project);
    // Cargo gives encoded host flags precedence over the project's --config.
    // The only inherited setting for compilation is coverage, selected above.
    request.environment.push(EnvironmentChange::Remove {
      name: "CARGO_ENCODED_RUSTFLAGS".into(),
    });
    request
  }

  /// Execute one planned request.
  fn execute(&self, request: &ProcessRequest) -> Result<ProcessOutput> {
    self.executor.execute(request).map_err(BuildError::Cargo)
  }
}

/// Apply the generated project's deterministic working directory and process
/// environment to either a Cargo invocation or a directly executed test bin.
fn configure_project_process(request: &mut ProcessRequest, project: &Project) {
  request.current_dir = Some(project.dir.as_ref().to_path_buf());
  request.environment.extend([
    EnvironmentChange::Set {
      name:  "CARGO_TARGET_DIR".into(),
      value: path!(project.target_dir / "tests" / "trybuild").into_os_string(),
    },
    EnvironmentChange::Remove {
      name: "RUSTFLAGS".into()
    },
    EnvironmentChange::Set {
      name:  "CARGO_INCREMENTAL".into(),
      value: "0".into(),
    },
  ]);
}

/// Build a production Cargo context from current host observations.
fn system_cargo() -> CargoContext<SystemEffects> {
  CargoContext {
    executor: SystemEffects,
    program:  env::var_os("CARGO").unwrap_or_else(|| OsString::from("cargo")),
    coverage: rustflags::coverage_enabled(
      env::var_os("CARGO_ENCODED_RUSTFLAGS").as_deref(),
      env::var_os("RUSTFLAGS").as_deref(),
    ),
    color:    supports_color(
      io::stderr().is_terminal(),
      env::var_os("NO_COLOR").as_deref(),
      env::var_os("TERM").as_deref(),
    ),
  }
}

/// Restore Cargo's color when its stderr is piped to a color-capable terminal.
#[allow(
  clippy::single_call_fn,
  reason = "color selection applies the same terminal policy to live system observations and controlled terminal facts"
)]
fn supports_color(is_terminal: bool, no_color: Option<&OsStr>, term: Option<&OsStr>) -> bool {
  is_terminal && no_color.is_none_or(OsStr::is_empty) && term != Some(OsStr::new("dumb"))
}

/// Locates the crate-under-test's manifest directory.
///
/// Uses `CARGO_MANIFEST_DIR` when set (the normal case under `cargo test`),
/// otherwise walks up from the current directory looking for a `Cargo.toml`.
#[allow(
  clippy::single_call_fn,
  reason = "manifest discovery is the production boundary that resolves the crate-under-test root from host observations"
)]
pub(in crate::internal) fn manifest_dir() -> error::Result<Directory> {
  manifest_dir_from(env::var_os("CARGO_MANIFEST_DIR"))
}

/// Locates the crate-under-test manifest directory from an injected
/// `CARGO_MANIFEST_DIR` value, or from the current directory when absent.
#[allow(
  clippy::single_call_fn,
  reason = "injected manifest discovery separates explicit Cargo configuration from the upward filesystem search policy"
)]
fn manifest_dir_from(configured_manifest_dir: Option<OsString>) -> error::Result<Directory> {
  if let Some(manifest_dir) = configured_manifest_dir {
    return Ok(Directory::from(manifest_dir));
  }
  find_manifest_dir(Directory::current().map_err(SysError::Io)?)
}

/// Walks up from `dir` until a directory containing `Cargo.toml` is found.
#[allow(
  clippy::single_call_fn,
  reason = "the upward manifest walk defines the fallback root-discovery rule independently of environment parsing"
)]
fn find_manifest_dir(mut dir: Directory) -> error::Result<Directory> {
  loop {
    if dir.join("Cargo.toml").exists() {
      return Ok(dir);
    }
    dir = dir.parent().ok_or(BuildError::ProjectDir)?;
  }
}

/// Seeds the generated project's lockfile, builds its dependencies once up
/// front, and probes whether this cargo supports `--keep-going`.
///
/// Copies the workspace `Cargo.lock` if present (or has cargo generate one),
/// then builds the placeholder `main.rs` bin so dependency compilation happens
/// before the per-test builds. Records the detected `--keep-going` capability
/// on `project`, enabling the batched build fast path.
#[allow(
  clippy::single_call_fn,
  reason = "dependency preparation binds production Cargo execution to lockfile seeding, keep-going detection, and suite cleanup"
)]
pub(in crate::internal) fn build_dependencies(project: &mut Project, dependency_output: DependencyOutput) -> Result<()> {
  build_dependencies_with(&system_cargo(), project, dependency_output)
}

/// Execute dependency preparation through an injected Cargo context.
#[allow(
  clippy::single_call_fn,
  reason = "injected dependency preparation defines the ordered Cargo request protocol and its terminal failure boundary"
)]
fn build_dependencies_with<E>(cargo: &CargoContext<E>, project: &mut Project, dependency_output: DependencyOutput) -> Result<()>
where
  E: ProcessExecutor,
{
  // Try copying or generating lockfile.
  match File::open(path!(project.workspace / "Cargo.lock")) {
    Ok(mut workspace_cargo_lock) => {
      if let Ok(mut new_cargo_lock) = File::create(path!(project.dir / "Cargo.lock")) {
        // Not fs::copy in order to avoid producing a read-only destination
        // file if the source file happens to be read-only. Best-effort:
        // if the copy does not complete, cargo regenerates the lockfile.
        let _seeded = io::copy(&mut workspace_cargo_lock, &mut new_cargo_lock);
      }
    }
    Err(err) => {
      if err.kind() == io::ErrorKind::NotFound {
        // Best-effort: a failure surfaces from the build invocation below.
        // Captured (not inherited) so `try_run` writes nothing to the terminal.
        let request = cargo.project_request(project, ["generate-lockfile"]);
        let _generated = cargo.execute(&request);
      }
    }
  }

  let mut options = target();
  options.extend(["--bin", project.name.as_str()]);
  let features = features(project);
  options.extend(features.iter().map(String::as_str));

  project.rustc_threads = probe_rustc_threads(cargo, project, &options);
  let verb = if project.selected.has_pass() { "build" } else { "check" };
  let mut request = cargo.project_request(project, iter::once(verb).chain(options));
  if matches!(dependency_output, DependencyOutput::Replay) {
    request.stderr = OutputPolicy::CaptureAndReplay;
    if cargo.color {
      request.arguments.push(r#"--config=term.color="always""#.into());
    }
  }

  // Both modes pipe stderr so Cargo cannot infer a second diagnostic width
  // from the terminal. A failed build still carries the captured diagnostic.
  let output = cargo.execute(&request)?;
  if !output.status.success() {
    return Err(BuildError::DependencyBuild(Box::new(BuildOutput {
      output: String::from_utf8_lossy(&output.stderr).into_owned(),
    })));
  }

  // Check if this Cargo contains https://github.com/rust-lang/cargo/pull/10383
  let mut keep_going_request = request;
  keep_going_request.arguments.push("--keep-going".into());
  keep_going_request.stdout = OutputPolicy::Discard;
  keep_going_request.stderr = OutputPolicy::Discard;
  let supports_keep_going = cargo
    .execute(&keep_going_request)
    .is_ok_and(|observed| observed.status.success());
  project.keep_going = if supports_keep_going {
    KeepGoing::Yes
  } else {
    KeepGoing::No
  };

  // Best-effort suite-level clean: dependency artifacts remain reusable, while
  // stale generated-package diagnostics from a prior run are cleared once.
  let mut clean_request = cargo.project_request(project, [
    OsString::from("clean"),
    OsString::from("--package"),
    OsString::from(project.name.as_str()),
    OsString::from("--color=never"),
  ]);
  clean_request.stdout = OutputPolicy::Discard;
  clean_request.stderr = OutputPolicy::Discard;
  let _cleaned = cargo.execute(&clean_request);

  Ok(())
}

/// Probe with the same target and features as the placeholder build. Run the
/// probe first so every actual compile agrees on flags and reuses its artifacts.
#[allow(
  clippy::single_call_fn,
  reason = "compiler thread probing distinguishes a compiler that accepts the thread flag from one that rejects the probe"
)]
fn probe_rustc_threads<E>(cargo: &CargoContext<E>, project: &Project, options: &[&str]) -> RustcThreads
where
  E: ProcessExecutor,
{
  let mut request = cargo.project_request_with_flags(
    project,
    rustflags::THREAD_PROBE_FLAGS,
    iter::once("rustc").chain(options.iter().copied()).chain(["--color=never"]),
  );
  request.stdout = OutputPolicy::Discard;
  let supported = cargo.execute(&request).is_ok_and(|output| {
    let stderr = String::from_utf8_lossy(&output.stderr);
    !output.status.success()
      && stderr.contains("unknown print request: `xxx`")
      && !stderr.contains("the option `Z` is only accepted on the nightly compiler")
  });
  if supported {
    RustcThreads::Single
  } else {
    RustcThreads::CompilerDefault
  }
}

/// Builds (or checks) a single named test bin, capturing its JSON diagnostics.
///
/// The suite has already cleaned the generated package once, so rustc emits
/// diagnostics without forcing every fixture to throw away prior bin builds.
#[allow(
  clippy::single_call_fn,
  reason = "single-case build binds production Cargo execution to the named-bin diagnostic request contract"
)]
pub(in crate::internal) fn build_test(project: &Project, name: &Name) -> Result<ProcessOutput> {
  build_test_with(&system_cargo(), project, name)
}

/// Execute one named test build through an injected Cargo context.
#[allow(
  clippy::single_call_fn,
  reason = "injected single-case build constructs the exact named-bin diagnostic request independently of host execution"
)]
fn build_test_with<E>(cargo: &CargoContext<E>, project: &Project, name: &Name) -> Result<ProcessOutput>
where
  E: ProcessExecutor,
{
  let arguments = build_arguments(project, BuildSelection::Named(name), false);
  let request = cargo.project_request(project, arguments);
  cargo.execute(&request)
}

/// Builds all test bins at once with `--keep-going`, capturing the combined
/// JSON diagnostics.
///
/// The batched fast path taken when every case is `compile_fail` and cargo
/// supports `--keep-going`; the suite-level clean has already made diagnostics
/// fresh for this run.
#[allow(
  clippy::single_call_fn,
  reason = "batched build binds production Cargo execution to the all-bins keep-going diagnostic contract"
)]
pub(in crate::internal) fn build_all_tests(project: &Project) -> Result<ProcessOutput> {
  build_all_tests_with(&system_cargo(), project)
}

/// Execute the batched test build through an injected Cargo context.
#[allow(
  clippy::single_call_fn,
  reason = "injected batched build constructs the all-bins keep-going Cargo grammar independently of host execution"
)]
fn build_all_tests_with<E>(cargo: &CargoContext<E>, project: &Project) -> Result<ProcessOutput>
where
  E: ProcessExecutor,
{
  let arguments = build_arguments(project, BuildSelection::All, true);
  let request = cargo.project_request(project, arguments);
  cargo.execute(&request)
}

/// Runs a successfully built pass-test's binary and captures its output.
///
/// Prefer the executable path cargo reported in the build JSON, avoiding a
/// second cargo invocation after the diagnostic build has already produced the
/// binary. Fall back to `cargo run` only when cargo omitted that artifact path.
#[allow(
  clippy::single_call_fn,
  reason = "pass-test execution binds production process effects to the direct-binary and Cargo-fallback selection policy"
)]
pub(in crate::internal) fn run_test(project: &Project, name: &Name, executable_path: Option<&Path>) -> Result<ProcessOutput> {
  run_test_with(&system_cargo(), project, name, executable_path)
}

/// Execute one pass test through an injected Cargo context.
#[allow(
  clippy::single_call_fn,
  reason = "injected pass-test execution selects between the direct executable request and Cargo fallback without host coupling"
)]
fn run_test_with<E>(cargo: &CargoContext<E>, project: &Project, name: &Name, executable_path: Option<&Path>) -> Result<ProcessOutput>
where
  E: ProcessExecutor,
{
  if let Some(path) = executable_path {
    let request = built_executable_request(project, path);
    return cargo.execute(&request);
  }
  let request = cargo_run_request(cargo, project, name);
  cargo.execute(&request)
}

/// Construct a direct request for one already-built pass-test executable.
#[allow(
  clippy::single_call_fn,
  reason = "this planner defines the direct pass-test execution contract separately from the Cargo fallback grammar"
)]
fn built_executable_request(project: &Project, executable: &Path) -> ProcessRequest {
  let mut request = ProcessRequest::new(executable, iter::empty::<OsString>());
  configure_project_process(&mut request, project);
  request.stdout = OutputPolicy::Capture;
  request.stderr = OutputPolicy::Capture;
  request
}

/// Compatibility fallback for cargo versions or edge cases that omit an
/// executable path from the build JSON.
#[allow(
  clippy::single_call_fn,
  reason = "this planner preserves the distinct Cargo-run fallback grammar used only when build JSON omits an executable"
)]
fn cargo_run_request<E>(cargo: &CargoContext<E>, project: &Project, name: &Name) -> ProcessRequest
where
  E: ProcessExecutor,
{
  let mut arguments = vec![OsString::from("run")];
  arguments.extend(target().into_iter().map(OsString::from));
  arguments.extend([OsString::from("--bin"), name.as_ref().to_os_string()]);
  arguments.extend(features(project).into_iter().map(OsString::from));
  arguments.extend([OsString::from("--quiet"), OsString::from("--color=never")]);
  cargo.project_request(project, arguments)
}

/// Runs `cargo metadata --no-deps` and deserializes the [`Metadata`] trybuild
/// needs; cargo's stderr is captured into the error if deserialization fails.
#[allow(
  clippy::single_call_fn,
  reason = "metadata discovery binds production Cargo execution to trybuild's workspace-fact decoding boundary"
)]
pub(in crate::internal) fn metadata() -> Result<Metadata> {
  metadata_with(&system_cargo())
}

/// Execute metadata discovery through an injected Cargo context.
#[allow(
  clippy::single_call_fn,
  reason = "this injected metadata boundary keeps raw process bytes separate from trybuild's Cargo metadata interpretation"
)]
fn metadata_with<E>(cargo: &CargoContext<E>) -> Result<Metadata>
where
  E: ProcessExecutor,
{
  let request = cargo.raw_request([
    OsString::from("metadata"),
    OsString::from("--no-deps"),
    OsString::from("--format-version=1"),
  ]);
  let output = cargo.execute(&request)?;

  serde_json::from_slice(&output.stdout).map_err(|source| {
    BuildError::Metadata(Box::new(MetadataFailure {
      source,
      stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }))
  })
}

/// Build-target selection for generated test binaries.
#[derive(Clone, Copy, Debug)]
enum BuildSelection<'name> {
  /// Build one named binary.
  Named(&'name Name),
  /// Build every generated binary.
  All,
}

/// Construct the Cargo arguments shared by single and batched diagnostic builds.
fn build_arguments(project: &Project, selection: BuildSelection<'_>, keep_going: bool) -> Vec<OsString> {
  let mut arguments = vec![OsString::from(if project.selected.has_pass() { "build" } else { "check" })];
  arguments.extend(target().into_iter().map(OsString::from));
  match selection {
    BuildSelection::Named(name) => {
      arguments.extend([OsString::from("--bin"), name.as_ref().to_os_string()]);
    }
    BuildSelection::All => arguments.push("--bins".into()),
  }
  arguments.extend(features(project).into_iter().map(OsString::from));
  arguments.extend([
    OsString::from("--quiet"),
    OsString::from("--color=never"),
    OsString::from("--message-format=json"),
  ]);
  if keep_going {
    arguments.push("--keep-going".into());
  }
  arguments
}

/// The `--no-default-features` / `--features` arguments selecting the active
/// feature set, or no arguments when no features were detected.
fn features(project: &Project) -> Vec<String> {
  project.features.as_ref().map_or_else(Vec::new, |features| {
    vec!["--no-default-features".to_owned(), "--features".to_owned(), features.join(",")]
  })
}

/// The `--target <host triple>` arguments passed to cargo by default.
///
/// Empty under the `trybuild_no_target` cfg; the inline comment explains why a
/// coverage build needs that escape hatch.
fn target() -> Vec<&'static str> {
  // When --target flag is passed, cargo does not pass RUSTFLAGS to rustc when
  // building proc-macro and build script even if the host and target triples
  // are the same. Therefore, if we always pass --target to cargo, tools such
  // as coverage that require RUSTFLAGS do not work for tests run by trybuild.
  //
  // To avoid that problem, do not pass --target to cargo if we know that it
  // has not been passed.
  //
  // Currently, cargo does not have a way to tell the build script whether
  // --target has been passed or not, and there is no heuristic that can
  // handle this well.
  //
  // Therefore, expose a cfg to always treat the target as host.
  if cfg!(trybuild_no_target) {
    vec![]
  } else {
    vec!["--target", TARGET]
  }
}

#[cfg(test)]
mod tests {
  /// Native outputs from every build entrypoint and their workspace.
  type EntrypointObservations = (TempDir, [Result<ProcessOutput>; 3]);
  use crate::internal::build::json::ParsedOutputs;
  /// Dependency preparation and its complete recorded requests.
  type DependencyObservation = (TempDir, Project, Result<()>, Vec<ProcessRequest>);
  /// Build output and its recorded request.
  type BuildObservation = (TempDir, Result<ProcessOutput>, Vec<ProcessRequest>);
  /// Failed preparation and the observed request boundary.
  type FailedPreparation = (TempDir, Result<()>, Vec<ProcessRequest>);

  use std::collections::BTreeMap as Map;
  use std::ffi::OsStr;
  use std::fs;
  use std::path::PathBuf;
  use std::result::Result as StdResult;

  use strict_test_support::ComparisonFailure;
  use strict_test_support::RecordingEffects;
  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_that;
  use strict_test_support::process_output;

  use super::*;
  use crate::internal::build::json::parse_cargo_json;
  use crate::internal::model::Expected;
  use crate::internal::model::Test;
  use crate::internal::path::CanonicalPath;
  use crate::internal::project::KeepGoing;
  use crate::internal::project::Selected;
  use crate::internal::project::manifest::Bin;
  use crate::internal::project::manifest::Manifest;
  use crate::internal::sys::env::Update;
  use crate::internal::test_support::TestError;
  use crate::internal::test_support::TestResult;
  use crate::internal::test_support::generated_manifest_fixture;

  /// Completed build, its parsed artifacts, and optional direct execution.
  type ExecutableObservation = (TempDir, Result<ProcessOutput>, Option<ParsedOutputs>, Option<Result<ProcessOutput>>);
  /// Complete request grammar and native process output.
  type SingleBuildObservation = (TempDir, Project, Result<ProcessOutput>, Vec<ProcessRequest>, Vec<OsString>);
  /// Run and metadata operations with their shared project and request sequence.
  type RunMetadataObservation = (TempDir, Project, Result<ProcessOutput>, Result<Metadata>, Vec<ProcessRequest>);
  /// The temporary manifest root and the original discovery result.
  type ManifestDiscovery = (TempDir, error::Result<Directory>);
  /// A real dependency build, its project state, and its native outcome.
  type DependencyBuildObservation = (TempDir, Project, Result<()>);
  /// The actual and expected color decisions survive an assertion failure.
  type ColorFailure = ComparisonFailure<[bool; 5], [bool; 5]>;

  /// The complete request sequence and its observed project and process outcomes.
  #[derive(Debug)]
  struct PreparationObservation {
    /// Project state after compiler and keep-going detection.
    project:     Project,
    /// The native dependency-preparation result.
    preparation: Result<()>,
    /// Named and batched build outputs and the Cargo-run fallback output.
    builds:      [Result<ProcessOutput>; 3],
    /// Requests recorded across preparation and all build entry points.
    requests:    Vec<ProcessRequest>,
  }

  fn project(fixture: &TempDir, project_name: &str, selected: Selected, features: Option<Vec<String>>) -> Project {
    Project {
      dir: Directory::new(fixture.child("project")),
      source_dir: Directory::new(fixture.child("source")),
      target_dir: Directory::new(fixture.child("target")),
      name: project_name.to_owned(),
      update: Update::Verify,
      selected,
      features,
      workspace: Directory::new(fixture.child("workspace")),
      path_dependencies: Vec::new(),
      manifest: Manifest {
        features: iter::once(("extra".to_owned(), Vec::new())).collect(),
        bins: vec![Bin {
          name: Name(project_name.to_owned()),
          path: PathBuf::from("main.rs"),
        }],
        ..generated_manifest_fixture(project_name)
      },
      keep_going: KeepGoing::No,
      rustc_threads: RustcThreads::CompilerDefault,
    }
  }

  /// Build the deterministic Cargo capability used by request-planning tests.
  fn recording_cargo(recorder: &RecordingEffects, coverage: bool) -> CargoContext<RecordingEffects> {
    CargoContext {
      executor: recorder.clone(),
      program: OsString::from("cargo-fixture"),
      coverage,
      color: false,
    }
  }

  /// Verify the shared generated-project working directory and deterministic
  /// environment without reusing the production configurator.
  fn project_process_context_matches(request: &ProcessRequest, project: &Project) -> bool {
    let &[
      EnvironmentChange::Set {
        name: ref target_name,
        value: ref target_dir,
      },
      EnvironmentChange::Remove {
        name: ref removed_name,
      },
      EnvironmentChange::Set {
        name: ref incremental_name,
        value: ref incremental,
      },
      EnvironmentChange::Remove {
        name: ref removed_encoded_name,
      },
    ] = request.environment.as_slice()
    else {
      return false;
    };
    let expected_dir = project.target_dir.join("tests").join("trybuild");
    (
      request.current_dir.as_deref(),
      target_name.as_os_str(),
      target_dir.as_os_str(),
      removed_name.as_os_str(),
      incremental_name.as_os_str(),
      incremental.as_os_str(),
      removed_encoded_name.as_os_str(),
    ) == (
      Some(project.dir.as_ref()),
      OsStr::new("CARGO_TARGET_DIR"),
      expected_dir.as_os_str(),
      OsStr::new("RUSTFLAGS"),
      OsStr::new("CARGO_INCREMENTAL"),
      OsStr::new("0"),
      OsStr::new("CARGO_ENCODED_RUSTFLAGS"),
    )
  }

  fn write_project(project: &Project, main_rs: &str) -> io::Result<()> {
    fs::create_dir_all(project.dir.as_ref())?;
    fs::create_dir_all(project.workspace.as_ref())?;
    fs::write(
      project.dir.join("Cargo.toml"),
      format!(
        r#"[package]
name = "fixture"
version = "0.0.0"
edition = "2024"

[features]
extra = []

[[bin]]
name = "{}"
path = "main.rs"
"#,
        project.name
      ),
    )?;
    fs::write(project.dir.join("main.rs"), main_rs)
  }

  /// Create a dependency-preparation project with both directory roots and a
  /// workspace lockfile, leaving each test to specialize the destination state.
  fn dependency_project_with_workspace_lockfile(fixture: &TempDir, contents: &str) -> io::Result<Project> {
    let project = project(fixture, "demo-tests", Selected::CompileFailOnly, None);
    fs::create_dir_all(project.workspace.as_ref())?;
    fs::create_dir_all(project.dir.as_ref())?;
    fs::write(project.workspace.join("Cargo.lock"), contents)?;
    Ok(project)
  }

  /// Verify the location selected by manifest discovery while retaining the result.
  fn ensure_manifest_root(
    fixture: TempDir,
    found: error::Result<Directory>,
    context: &'static str,
  ) -> StdResult<ManifestDiscovery, TestError<ManifestDiscovery>> {
    ensure_that((fixture, found), context, |observation| {
      observation
        .1
        .as_ref()
        .is_ok_and(|directory| directory.as_ref() == observation.0.path())
    })
    .map_err(Into::into)
  }

  /// Observe a real dependency build and apply its scenario-specific expectation.
  fn ensure_dependency_build(
    fixture: TempDir,
    mut project: Project,
    context: &'static str,
    expected: impl FnOnce(&DependencyBuildObservation) -> bool,
  ) -> StdResult<DependencyBuildObservation, TestError<DependencyBuildObservation>> {
    let outcome = build_dependencies(&mut project, DependencyOutput::Capture);
    ensure_that((fixture, project, outcome), context, expected).map_err(Into::into)
  }

  #[test]
  fn manifest_dir_from_uses_the_env_value_when_present() -> TestResult<ManifestDiscovery> {
    let fixture = TempDir::new("manifest-env")?;
    let found = manifest_dir_from(Some(fixture.path().to_path_buf().into_os_string()));
    ensure_manifest_root(fixture, found, "manifest dir from uses the env value when present").map(drop)
  }

  #[test]
  fn manifest_dir_from_walks_from_current_dir_when_env_is_absent() -> TestResult<error::Result<Directory>> {
    ensure_that(
      manifest_dir_from(None),
      "manifest discovery walks from the current directory",
      |checked_found| checked_found.as_ref().is_ok_and(|dir| dir.join("Cargo.toml").exists()),
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn find_manifest_dir_walks_up_to_the_nearest_manifest() -> TestResult<ManifestDiscovery> {
    let fixture = TempDir::new("manifest-walk")?;
    let nested = fixture.child("nested/deeper");
    fs::create_dir_all(&nested)?;
    fs::write(fixture.child("Cargo.toml"), "[package]\nname = \"fixture\"\n")?;

    let found = find_manifest_dir(Directory::new(&nested));
    ensure_manifest_root(fixture, found, "find manifest dir walks up to the nearest manifest").map(drop)
  }

  #[test]
  fn find_manifest_dir_errors_when_no_manifest_exists() -> TestResult<(TempDir, error::Result<Directory>)> {
    let fixture = TempDir::new("manifest-missing")?;

    let found = find_manifest_dir(Directory::new(fixture.path()));
    ensure_that((fixture, found), "missing manifests return a discovery error", |observation| {
      let checked_fixture = &observation.0;
      let checked_found = &observation.1;
      checked_found.is_err() && !checked_fixture.child("Cargo.toml").exists()
    })
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn build_dependencies_generates_lockfile_and_records_keep_going() -> TestResult<DependencyBuildObservation> {
    let fixture = TempDir::new("build-dependencies")?;
    let project = project(&fixture, "demo-tests", Selected::CompileFailOnly, Some(vec!["extra".to_owned()]));
    write_project(&project, "fn main() {}\n")?;

    ensure_dependency_build(
      fixture,
      project,
      "build dependencies generates lockfile and records keep going",
      |observation| {
        let checked_project = &observation.1;
        let checked_outcome = &observation.2;
        checked_outcome.is_ok() && checked_project.dir.join("Cargo.lock").exists() && checked_project.keep_going == KeepGoing::Yes
      },
    )
    .map(drop)
  }

  #[test]
  fn build_dependencies_reports_dependency_build_errors() -> TestResult<DependencyBuildObservation> {
    let fixture = TempDir::new("build-dependencies-error")?;
    let project = project(&fixture, "demo-tests", Selected::CompileFailOnly, None);
    write_project(&project, "compile_error!(\"dependency build failed\");\n")?;

    ensure_dependency_build(
      fixture,
      project,
      "a failed dependency build retains the compiler error",
      |observation| {
        matches!(observation.2, Err(BuildError::DependencyBuild(ref failure)) if failure.output.contains("dependency build failed"))
      },
    )
    .map(drop)
  }

  #[test]
  fn build_dependencies_ignores_non_missing_workspace_lockfile_errors() -> TestResult<DependencyBuildObservation> {
    let fixture = TempDir::new("build-dependencies-lock-error")?;
    let mut project = project(&fixture, "demo-tests", Selected::CompileFailOnly, None);
    write_project(&project, "fn main() {}\n")?;
    let workspace_file = fixture.child("workspace-file");
    fs::write(&workspace_file, "")?;
    project.workspace = Directory::new(workspace_file);

    ensure_dependency_build(
      fixture,
      project,
      "build dependencies ignores non missing workspace lockfile errors",
      |observation| {
        let checked_outcome = &observation.2;
        checked_outcome.is_ok()
      },
    )
    .map(drop)
  }

  #[test]
  fn dependency_preparation_continues_when_the_destination_lockfile_cannot_be_seeded() -> TestResult<DependencyObservation> {
    let fixture = TempDir::new("dependency-lock-destination")?;
    let mut project = dependency_project_with_workspace_lockfile(&fixture, "workspace lockfile")?;
    fs::create_dir_all(project.dir.join("Cargo.lock")).map_err(|source| TestFailure::Io {
      context: "a directory collision must make the destination lockfile uncreatable",
      source,
    })?;
    let recorder = RecordingEffects::default();
    for status in [1, 0, 0, 0] {
      recorder.queue_process_result(Ok(process_output(status, Vec::new(), Vec::new())?));
    }
    let cargo = recording_cargo(&recorder, false);

    let outcome = build_dependencies_with(&cargo, &mut project, DependencyOutput::Capture);
    let requests = recorder.process_requests();
    ensure_that(
      (fixture, project, outcome, requests),
      "unseedable lockfiles defer to Cargo without skipping preparation",
      |observation| {
        let checked_project = &observation.1;
        let checked_outcome = &observation.2;
        let checked_requests = &observation.3;
        checked_outcome.is_ok() && checked_project.dir.join("Cargo.lock").is_dir() && checked_requests.len() == 4
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn run_test_falls_back_to_cargo_run_when_executable_is_absent() -> TestResult<(TempDir, Result<ProcessOutput>)> {
    let fixture = TempDir::new("run-test-cargo")?;
    let project = project(&fixture, "demo-tests", Selected::PassOnly, None);
    write_project(&project, "fn main() { println!(\"fallback\"); }\n")?;

    let output = run_test(&project, &Name("demo-tests".to_owned()), None);
    ensure_that(
      (fixture, output),
      "Cargo fallback runs the fixture and captures stdout",
      |observation| {
        let checked_outcome = &observation.1;

        checked_outcome
          .as_ref()
          .is_ok_and(|completed| completed.status.success() && String::from_utf8_lossy(&completed.stdout).contains("fallback"))
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn build_entrypoints_capture_single_and_batched_json_output() -> TestResult<EntrypointObservations> {
    let fixture = TempDir::new("build-entrypoints")?;
    let compile_only = project(&fixture, "demo-tests", Selected::CompileFailOnly, None);
    write_project(&compile_only, "fn main() {}\n")?;
    let pass_build = project(&fixture, "demo-tests", Selected::PassOnly, None);

    let outcomes = [
      build_test(&compile_only, &Name("demo-tests".to_owned())),
      build_all_tests(&compile_only),
      build_all_tests(&pass_build),
    ];
    ensure_that(
      (fixture, outcomes),
      "single and batched entrypoints return successful build outputs",
      |observation| {
        let checked_outcomes = &observation.1;

        checked_outcomes
          .iter()
          .all(|outcome| outcome.as_ref().is_ok_and(|output| output.status.success()))
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn run_test_executes_the_artifact_reported_by_a_completed_build() -> TestResult<ExecutableObservation> {
    let fixture = TempDir::new("run-test-executable")?;
    let project = project(&fixture, "demo-tests", Selected::PassOnly, None);
    write_project(&project, "fn main() { println!(\"direct\"); }\n")?;
    let name = Name("demo-tests".to_owned());
    let source = project.dir.join("main.rs");
    let source_path = CanonicalPath::new(&source);
    let case = Test {
      path:     PathBuf::from("main.rs"),
      expected: Expected::Pass,
    };
    let mut path_map = Map::new();
    let _previous = path_map.insert(source_path.clone(), (&name, &case));

    let build_output = build_test(&project, &name);
    let parsed = build_output
      .as_ref()
      .ok()
      .map(|output| parse_cargo_json(&project, &output.stdout, &path_map));
    let output = parsed
      .as_ref()
      .and_then(|decoded| decoded.executables.get(&source_path))
      .map(|executable| run_test(&project, &name, Some(executable)));
    ensure_that(
      (fixture, build_output, parsed, output),
      "a completed build publishes the executable that runs directly with captured output",
      |observation| {
        let checked_build_output = &observation.1;
        let checked_parsed = &observation.2;
        let checked_output = &observation.3;

        checked_build_output
          .as_ref()
          .is_ok_and(|resolved_output| resolved_output.status.success())
          && checked_parsed.is_some()
          && checked_output.as_ref().is_some_and(|result| {
            result
              .as_ref()
              .is_ok_and(|completed| completed.status.success() && completed.stdout == b"direct\n")
          })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn single_build_plans_the_exact_cargo_request() -> TestResult<SingleBuildObservation> {
    let fixture = TempDir::new("single-build-request")?;
    let project = project(&fixture, "demo-tests", Selected::CompileFailOnly, Some(vec!["extra".to_owned()]));
    let recorder = RecordingEffects::default();
    recorder.queue_process_result(Ok(process_output(0, b"json".to_vec(), Vec::new())?));
    let cargo = recording_cargo(&recorder, true);

    let output = build_test_with(&cargo, &project, &Name("case-name".to_owned()));
    let requests = recorder.process_requests();
    let rustflags = rustflags::toml_from(true, &[]);
    let mut expected_arguments = vec![
      OsString::from("--offline"),
      OsString::from(format!("--config=build.rustflags={rustflags}")),
      OsString::from(format!("--config=target.{TARGET}.rustflags={rustflags}")),
      OsString::from("check"),
    ];
    expected_arguments.extend(target().into_iter().map(OsString::from));
    expected_arguments.extend([
      OsString::from("--bin"),
      OsString::from("case-name"),
      OsString::from("--no-default-features"),
      OsString::from("--features"),
      OsString::from("extra"),
      OsString::from("--quiet"),
      OsString::from("--color=never"),
      OsString::from("--message-format=json"),
    ]);
    ensure_that(
      (fixture, project, output, requests, expected_arguments),
      "single-build requests preserve context, exact Cargo grammar, and captured output",
      |observation| {
        let checked_project = &observation.1;
        let checked_output = &observation.2;
        let checked_requests = &observation.3;
        let checked_expected_arguments = &observation.4;

        checked_output
          .as_ref()
          .is_ok_and(|resolved_output| resolved_output.stdout == b"json")
          && matches!(checked_requests.as_slice(), [request] if project_process_context_matches(request, checked_project)
          && request.program == "cargo-fixture" && request.arguments == *checked_expected_arguments
          && request.stdout == OutputPolicy::Capture && request.stderr == OutputPolicy::Capture)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn batched_build_keeps_nonzero_status_as_trybuild_data() -> TestResult<BuildObservation> {
    let fixture = TempDir::new("batched-build-request")?;
    let project = project(&fixture, "demo-tests", Selected::CompileFailOnly, None);
    let recorder = RecordingEffects::default();
    recorder.queue_process_result(Ok(process_output(101, b"compiler-json".to_vec(), b"compiler-stderr".to_vec())?));
    let cargo = recording_cargo(&recorder, false);

    let output = build_all_tests_with(&cargo, &project);
    let requests = recorder.process_requests();
    ensure_that(
      (fixture, output, requests),
      "batched builds retain nonzero compiler status and the all-bins keep-going grammar",
      |observation| {
        let checked_output = &observation.1;
        let checked_requests = &observation.2;

        checked_output
          .as_ref()
          .is_ok_and(|resolved_output| resolved_output.status.code() == Some(101))
          && matches!(checked_requests.as_slice(), [request] if request.arguments.iter().any(|argument| argument == "--bins")
          && request.arguments.iter().any(|argument| argument == "--keep-going")
          && request.arguments.iter().all(|argument| argument != "--bin"))
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn dependency_preparation_stops_after_a_terminal_build_failure() -> TestResult<FailedPreparation> {
    let fixture = TempDir::new("dependency-terminal-failure")?;
    let mut project = dependency_project_with_workspace_lockfile(&fixture, "")?;
    let recorder = RecordingEffects::default();
    recorder.queue_process_result(Ok(process_output(1, Vec::new(), b"unsupported compiler flag".to_vec())?));
    recorder.queue_process_result(Ok(process_output(101, Vec::new(), b"dependency failed".to_vec())?));
    let cargo = recording_cargo(&recorder, false);

    let outcome = build_dependencies_with(&cargo, &mut project, DependencyOutput::Capture);
    let requests = recorder.process_requests();
    ensure_that(
      (fixture, outcome, requests),
      "terminal dependency failures stop keep-going probing and cleanup",
      |observation| {
        let checked_outcome = &observation.1;
        let checked_requests = &observation.2;
        matches!(checked_outcome, Err(BuildError::DependencyBuild(failure)) if failure.output == "dependency failed")
          && checked_requests.len() == 2
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn dependency_preparation_applies_the_probe_result_to_every_build() -> TestResult<(TempDir, Vec<PreparationObservation>)> {
    let fixture = TempDir::new("dependency-probes")?;
    let mut observations = Vec::new();
    for (thread_diagnostic, keep_going_status, stderr) in [
      ("unknown print request: `xxx`", 0, DependencyOutput::Replay),
      (
        "unknown print request: `xxx`\nthe option `Z` is only accepted on the nightly compiler",
        1,
        DependencyOutput::Capture,
      ),
    ] {
      let mut project = dependency_project_with_workspace_lockfile(&fixture, "")?;
      project.features = Some(vec!["extra".to_owned()]);
      let recorder = RecordingEffects::default();
      recorder.queue_process_result(Ok(process_output(1, Vec::new(), thread_diagnostic.as_bytes().to_vec())?));
      for status in [0, keep_going_status, 0, 0, 0, 0] {
        recorder.queue_process_result(Ok(process_output(status, Vec::new(), Vec::new())?));
      }
      let mut cargo = recording_cargo(&recorder, true);
      cargo.color = true;
      let preparation = build_dependencies_with(&cargo, &mut project, stderr);
      let name = Name("case-name".to_owned());
      let builds = [
        build_test_with(&cargo, &project, &name),
        build_all_tests_with(&cargo, &project),
        run_test_with(&cargo, &project, &name, None),
      ];
      observations.push(PreparationObservation {
        project,
        preparation,
        builds,
        requests: recorder.process_requests(),
      });
    }
    ensure_that(
      (fixture, observations),
      "a supported compiler gets consistent flags and a rejecting compiler keeps its default",
      |checked| {
        let expected = [
          (RustcThreads::Single, KeepGoing::Yes, OutputPolicy::CaptureAndReplay),
          (RustcThreads::CompilerDefault, KeepGoing::No, OutputPolicy::Capture),
        ];
        checked.1.len() == expected.len()
          && checked
            .1
            .iter()
            .zip(expected)
            .all(|(observation, (threads, keep_going, dependency_stderr))| {
              preparation_matches(observation, threads, keep_going, dependency_stderr)
            })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  /// Verify the order, effective rustflags and stream handling of the recorded build requests.
  #[allow(
    clippy::single_call_fn,
    reason = "the request protocol is checked against the same independent expectations for supported and rejecting toolchains"
  )]
  fn preparation_matches(
    observation: &PreparationObservation,
    threads: RustcThreads,
    keep_going: KeepGoing,
    dependency_stderr: OutputPolicy,
  ) -> bool {
    let Ok(requests) = <&[ProcessRequest; 7]>::try_from(observation.requests.as_slice()) else {
      return false;
    };
    let [thread_probe, dependencies, keep_going_probe, clean, named, batched, fallback] = requests.each_ref();
    let probe_flags = rustflags::toml_from(true, rustflags::THREAD_PROBE_FLAGS);
    let build_flags = rustflags::toml_from(true, threads.flags());
    let has_color = dependencies
      .arguments
      .iter()
      .any(|argument| argument == r#"--config=term.color="always""#);
    let build_requests = [dependencies, keep_going_probe, clean, named, batched, fallback];
    let actual_order = requests
      .each_ref()
      .map(|request| request.arguments.get(3).map(OsString::as_os_str));
    let expected_order = ["rustc", "check", "check", "clean", "check", "check", "run"].map(|verb| Some(OsStr::new(verb)));
    let actual_policy = (
      observation.project.rustc_threads,
      observation.project.keep_going,
      dependencies.stderr,
      has_color,
    );
    let expected_policy = (
      threads,
      keep_going,
      dependency_stderr,
      dependency_stderr == OutputPolicy::CaptureAndReplay,
    );
    observation.preparation.is_ok()
      && observation.builds.iter().all(StdResult::is_ok)
      && actual_order == expected_order
      && actual_policy == expected_policy
      && uses_flags(thread_probe, &probe_flags)
      && thread_probe
        .arguments
        .array_windows::<2>()
        .any(|arguments| arguments.each_ref().map(OsString::as_os_str) == [OsStr::new("--features"), OsStr::new("extra")])
      && thread_probe.stderr == OutputPolicy::Capture
      && keep_going_probe.arguments.iter().any(|argument| argument == "--keep-going")
      && [keep_going_probe, clean]
        .into_iter()
        .all(|request| request.stdout == OutputPolicy::Discard && request.stderr == OutputPolicy::Discard)
      && build_requests.into_iter().all(|request| uses_flags(request, &build_flags))
  }

  /// Compare both Cargo rustflags sources as complete arguments.
  fn uses_flags(request: &ProcessRequest, flags: &toml::Value) -> bool {
    request.arguments.starts_with(&[
      "--offline".into(),
      format!("--config=build.rustflags={flags}").into(),
      format!("--config=target.{TARGET}.rustflags={flags}").into(),
    ])
  }

  #[test]
  fn dependency_color_respects_terminal_presence_and_opt_outs() -> StdResult<(), ColorFailure> {
    let xterm = OsStr::new("xterm");
    ensure_eq(
      [
        supports_color(true, None, Some(xterm)),
        supports_color(true, Some(OsStr::new("")), None),
        supports_color(false, None, Some(xterm)),
        supports_color(true, Some(OsStr::new("1")), Some(xterm)),
        supports_color(true, None, Some(OsStr::new("dumb"))),
      ],
      [true, true, false, false, false],
      "dependency color follows upstream's terminal and opt-out policy",
    )
    .map(drop)
  }

  #[test]
  fn run_and_metadata_requests_keep_distinct_domain_grammars() -> TestResult<RunMetadataObservation> {
    let fixture = TempDir::new("run-metadata-requests")?;
    let project = project(&fixture, "demo-tests", Selected::PassOnly, None);
    let recorder = RecordingEffects::default();
    recorder.queue_process_result(Ok(process_output(7, b"run".to_vec(), Vec::new())?));
    let metadata_json = format!(
      r#"{{"target_directory":"{}","workspace_root":"{}","packages":[]}}"#,
      fixture.child("target").display(),
      fixture.path().display(),
    );
    recorder.queue_process_result(Ok(process_output(0, metadata_json.into_bytes(), Vec::new())?));
    let cargo = recording_cargo(&recorder, false);

    let run_output = run_test_with(&cargo, &project, &Name("demo-tests".to_owned()), None);
    let metadata = metadata_with(&cargo);
    let requests = recorder.process_requests();
    let expected_metadata_arguments = ["metadata", "--no-deps", "--format-version=1"].map(OsString::from);
    ensure_that(
      (fixture, project, run_output, metadata, requests),
      "run and metadata requests retain their distinct grammars and outcomes",
      |observation| {
        let checked_project = &observation.1;
        let checked_run_output = &observation.2;
        let checked_metadata = &observation.3;
        let checked_requests = &observation.4;

        checked_run_output.as_ref().is_ok_and(|output| output.status.code() == Some(7))
          && checked_metadata
            .as_ref()
            .is_ok_and(|resolved_metadata| resolved_metadata.packages.is_empty())
          && matches!(checked_requests.as_slice(), [run_request, metadata_request]
          if project_process_context_matches(run_request, checked_project) && run_request.arguments.iter().any(|argument| argument == "run")
          && metadata_request.arguments == expected_metadata_arguments)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
