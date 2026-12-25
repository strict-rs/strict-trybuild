//! Orchestration: expanding globs, synthesizing the throwaway project, building
//! the test binaries, and checking each one against its `.stderr` snapshot.
//!
//! The core ([`compute`]) returns a typed per-fixture [`Report`]. The human
//! entry ([`run`]) replays dependency stderr and renders each resolved case
//! through a [`Reporter`]. The programmatic entry ([`try_run`]) returns the
//! report without terminal output.

mod expand;

use std::collections::BTreeMap as Map;
use std::env;
use std::ffi::OsStr;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::mem;
use std::path::Path;
use std::path::PathBuf;
use std::result::Result as StdResult;

use self::expand::ExpandedTest;
use self::expand::expand_globs;
use crate::internal::build::BuildError;
use crate::internal::build::CompileFailure;
use crate::internal::build::cargo;
use crate::internal::build::cargo::DependencyOutput;
use crate::internal::build::cargo::Metadata;
use crate::internal::build::cargo::PackageMetadata;
use crate::internal::build::json::Stderr;
use crate::internal::build::json::parse_cargo_json;
use crate::internal::diagnostics::DiagnosticsError;
use crate::internal::diagnostics::MismatchDetail;
use crate::internal::diagnostics::UnexpectedSuccess;
use crate::internal::diagnostics::normalize;
use crate::internal::diagnostics::normalize::Variations;
use crate::internal::error;
use crate::internal::model::Expected;
use crate::internal::model::Name;
use crate::internal::model::PathDependency;
use crate::internal::model::PathDependencyClass;
use crate::internal::model::Test;
use crate::internal::outcome::CaseReport;
use crate::internal::outcome::Outcome;
use crate::internal::outcome::OverwriteDetail;
use crate::internal::outcome::PassDetail;
use crate::internal::outcome::Report;
use crate::internal::outcome::WipDetail;
use crate::internal::path::CanonicalPath;
use crate::internal::project::KeepGoing;
use crate::internal::project::Project;
use crate::internal::project::ProjectError;
use crate::internal::project::Selected;
use crate::internal::project::dependencies;
use crate::internal::project::dependencies::Dependency;
use crate::internal::project::dependencies::EditionOrInherit;
use crate::internal::project::dependencies::GitSource;
use crate::internal::project::dependencies::TargetDependencies;
use crate::internal::project::features;
use crate::internal::project::manifest::Bin;
use crate::internal::project::manifest::Edition;
use crate::internal::project::manifest::Manifest;
use crate::internal::project::manifest::Package;
use crate::internal::project::manifest::Workspace;
use crate::internal::project::manifest::project_path;
use crate::internal::project::rustflags::RustcThreads;
use crate::internal::report::message::render_case;
use crate::internal::report::message::render_no_tests;
use crate::internal::report::message::render_setup_fail;
use crate::internal::report::reporter::Reporter;
use crate::internal::sys::SysError;
use crate::internal::sys::directory::Directory;
use crate::internal::sys::env::Update;
use crate::internal::sys::flock::Lock;

/// Errors arising while orchestrating or executing the registered test cases.
#[derive(thiserror::Error, Debug)]
pub enum RunnerError {
  /// A pass-test compiled and ran but exited unsuccessfully; carries its output.
  #[error("execution of the test case was unsuccessful")]
  RunFailed(Box<RunOutput>),
  /// A glob entry could not be read.
  #[error(transparent)]
  Glob(#[from] glob::GlobError),
  /// A test-path glob pattern was invalid.
  #[error(transparent)]
  Pattern(#[from] glob::PatternError),
  /// One or more registered test cases failed.
  #[error("{failures} of {total} tests failed")]
  Failed {
    /// How many registered cases failed.
    failures: usize,
    /// How many cases ran in total.
    total:    usize,
  },
  /// New `.stderr` snapshots were created and must be moved into place.
  #[error("successfully created new stderr files for {count} test cases")]
  Wip {
    /// How many `wip` snapshots were created.
    count: usize,
  },
}

/// The captured output of a pass-test that ran but exited unsuccessfully.
#[derive(Debug)]
pub struct RunOutput {
  /// The test binary's captured stdout, with the build stdout prepended.
  pub stdout:   String,
  /// The test binary's captured stderr.
  pub stderr:   String,
  /// The preferred rendering of any build warnings.
  pub warnings: String,
}

/// Result alias for [`runner`](self) operations.
pub(in crate::internal) type Result<T> = StdResult<T, RunnerError>;

/// The reporter-free core: expands globs, synthesizes and builds the project,
/// and checks every case — invoking `view` as each case resolves and collecting
/// every case into a [`Report`].
///
/// The outer `Err` is a setup failure. Per-case failures live in each
/// [`CaseReport::outcome`]. The caller chooses whether to replay dependency stderr.
fn compute(
  registered: &[Test],
  update: Update,
  dependency_output: DependencyOutput,
  view: &mut dyn FnMut(&CaseReport, bool),
) -> error::Result<Report> {
  let mut tests = expand_globs(registered);
  filter(&mut tests);

  let mut cases = Vec::new();
  if tests.is_empty() {
    return Ok(Report {
      cases,
    });
  }

  let mut project = prepare(&mut tests, update)?;
  let _lock = Lock::acquire(path!(project.dir / ".lock"))?;
  write(&mut project, dependency_output)?;

  let show_expected = project.selected.both();

  if project.keep_going == KeepGoing::Yes && !project.selected.has_pass() {
    run_all(&project, tests, view, show_expected, &mut cases)?;
  } else {
    for expanded in tests {
      let ExpandedTest {
        name,
        test: case,
        error: maybe_error,
        is_from_glob: _,
      } = expanded;
      let outcome = maybe_error.map_or_else(|| case.evaluate(&project, &name), Err);
      record_case(case, outcome, view, show_expected, &mut cases);
    }
  }

  Ok(Report {
    cases,
  })
}

/// Wraps one resolved case in a [`CaseReport`], streams it through the run's
/// `view` callback, and collects it for the aggregate [`Report`].
fn record_case(
  case: Test,
  outcome: error::Result<Outcome>,
  view: &mut dyn FnMut(&CaseReport, bool),
  show_expected: bool,
  cases: &mut Vec<CaseReport>,
) {
  let report = CaseReport {
    path: case.path,
    expected: case.expected,
    outcome,
  };
  view(&report, show_expected);
  cases.push(report);
}

/// Programmatic entry: runs every registered case under the given `update` mode
/// without writing to the terminal, returning the per-fixture [`Report`].
///
/// # Errors
///
/// Returns a [`TryBuildError`](crate::TryBuildError) if the throwaway project
/// cannot be set up. Per-case failures are reported through each
/// [`CaseReport::outcome`], not this outer `Err`.
#[allow(
  clippy::single_call_fn,
  reason = "terminal-free orchestration returns the complete per-case outcome model without invoking the human rendering layer"
)]
pub(in crate::internal) fn try_run(registered: &[Test], update: Update) -> error::Result<Report> {
  compute(registered, update, DependencyOutput::Capture, &mut |_case, _show_expected| {})
}

/// Human entry: runs every registered case, streaming per-case progress to the
/// terminal and returning the aggregate outcome.
///
/// # Errors
///
/// Returns a [`TryBuildError`](crate::TryBuildError) when any case fails, when a
/// new `wip` snapshot was created, or when the throwaway project cannot be set
/// up.
#[allow(
  clippy::single_call_fn,
  reason = "human orchestration owns environment-selected reconciliation, streaming terminal rendering, and aggregate failure semantics"
)]
pub(in crate::internal) fn run(registered: &[Test]) -> error::Result<()> {
  let mut reporter = Reporter::new();

  let update = match Update::env() {
    Ok(update) => update,
    Err(sys_error) => {
      let error = sys_error.into();
      render_setup_fail(&mut reporter, &error);
      return Err(error);
    }
  };

  reporter.emit(format_args!("\n\n"));
  // Bind before matching so the borrowing render closure is dropped here,
  // freeing `reporter` for the `Err` arm and the trailing output below.
  let computed = compute(registered, update, DependencyOutput::Replay, &mut |case, show_expected| {
    render_case(&mut reporter, case, show_expected);
  });
  let report = match computed {
    Ok(report) => report,
    Err(err) => {
      render_setup_fail(&mut reporter, &err);
      return Err(err);
    }
  };
  if report.cases.is_empty() {
    render_no_tests(&mut reporter);
  }
  reporter.emit(format_args!("\n\n"));

  aggregate(&report)
}

/// Collapses a per-fixture [`Report`] into the aggregate `run()` result.
#[allow(
  clippy::single_call_fn,
  reason = "aggregate collapse defines failure-count precedence over newly created snapshot outcomes for the human run contract"
)]
fn aggregate(report: &Report) -> error::Result<()> {
  let total = report.cases.len();
  let failures = report.cases.iter().filter(|case| case.outcome.is_err()).count();
  let created_wip = report
    .cases
    .iter()
    .filter(|case| matches!(case.outcome, Ok(Outcome::CreatedWip(_))))
    .count();

  if failures > 0 {
    return Err(
      RunnerError::Failed {
        failures,
        total,
      }
      .into(),
    );
  }
  if created_wip > 0 {
    return Err(
      RunnerError::Wip {
        count: created_wip
      }
      .into(),
    );
  }
  Ok(())
}

/// Synthesizes the throwaway [`Project`] for `tests`: reads cargo metadata and
/// the crate manifest, discovers path dependencies and the active feature set,
/// and builds the generated manifest under the requested `update` mode.
#[allow(
  clippy::single_call_fn,
  reason = "project preparation is the orchestration phase that converts registered cases and Cargo metadata into one throwaway build \
            model"
)]
fn prepare(tests: &mut [ExpandedTest], update: Update) -> error::Result<Project> {
  let Metadata {
    target_directory: target_dir,
    workspace_root: workspace,
    packages,
  } = cargo::metadata()?;

  let mut has_pass = false;
  let mut has_compile_fail = false;
  for expanded in &*tests {
    match expanded.test.expected {
      Expected::Pass => has_pass = true,
      Expected::CompileFail => has_compile_fail = true,
    }
  }
  let selected = Selected::from_flags(has_pass, has_compile_fail);

  let source_dir = cargo::manifest_dir()?;
  let source_manifest = dependencies::get_manifest(&source_dir)?;

  // Reject unusable inputs before synthesizing bin targets. Cargo may reject
  // an entire batch if its manifest points to a missing case source.
  for expanded in tests.iter_mut().filter(|expanded| expanded.error.is_none()) {
    expanded.error = check_source(&source_dir, &expanded.test.path).err();
  }

  let mut features = features::find();

  let path_dependencies = path_dependencies_of(&source_manifest, &packages);

  let crate_name = &source_manifest.package.name;
  let project_dir = path!(target_dir / "tests" / "trybuild" / crate_name /);
  let relative_source_dir = Directory::new(project_path(&project_dir, source_dir.as_ref()).map_err(ProjectError::TomlSer)?);
  fs::create_dir_all(&project_dir).map_err(SysError::Io)?;

  let project_name = format!("{crate_name}-tests");
  let manifest = make_manifest(&workspace, &project_name, &source_dir, &packages, tests, source_manifest)?;

  retain_known_features(&mut features, &manifest);

  Ok(Project {
    dir: project_dir,
    source_dir,
    relative_source_dir,
    target_dir,
    name: project_name,
    update,
    selected,
    features,
    workspace,
    path_dependencies,
    manifest,
    keep_going: KeepGoing::No,
    rustc_threads: RustcThreads::CompilerDefault,
  })
}

/// Discovers non-workspace path dependencies from the crate-under-test manifest.
#[allow(
  clippy::single_call_fn,
  reason = "path-dependency selection excludes workspace members and canonicalizes only external dependencies for diagnostic normalization"
)]
fn path_dependencies_of(source_manifest: &dependencies::Manifest, packages: &[PackageMetadata]) -> Vec<PathDependency> {
  let mut path_dependencies = Vec::new();
  let mut collect = |dependency_table: &Map<String, Dependency>, class: PathDependencyClass| {
    for (name, dependency) in dependency_table {
      let Some(path) = dependency.path.as_ref() else {
        continue;
      };
      if packages.iter().any(|package| &package.name == name) {
        // Skip path dependencies coming from the workspace itself.
        continue;
      }
      let Ok(normalized_path) = path.canonicalize() else {
        continue;
      };
      path_dependencies.push(PathDependency {
        name: name.clone(),
        normalized_path,
        class,
      });
    }
  };

  collect(&source_manifest.dependencies, PathDependencyClass::LegacyTopLevel);
  collect(&source_manifest.dev_dependencies, PathDependencyClass::Additional);
  for target in source_manifest.target.values() {
    collect(&target.dependencies, PathDependencyClass::Additional);
    collect(&target.dev_dependencies, PathDependencyClass::Additional);
  }

  path_dependencies
}

/// Drops active feature names that the generated manifest does not define.
#[allow(
  clippy::single_call_fn,
  reason = "active feature retention intersects observed test-binary features with the generated manifest's declared feature vocabulary"
)]
fn retain_known_features(features: &mut Option<Vec<String>>, manifest: &Manifest) {
  if let Some(enabled_features) = features.as_mut() {
    enabled_features.retain(|feature| manifest.features.contains_key(feature));
  }
}

/// Writes the generated `Cargo.toml` and placeholder `main.rs` to disk and
/// builds the project's dependencies once up front.
#[allow(
  clippy::single_call_fn,
  reason = "project materialization writes the generated crate and completes dependency preparation before case compilation begins"
)]
fn write(project: &mut Project, dependency_output: DependencyOutput) -> error::Result<()> {
  let manifest_toml = project.manifest.render(&project.dir).map_err(ProjectError::TomlSer)?;
  fs::write(path!(project.dir / "Cargo.toml"), manifest_toml).map_err(SysError::Io)?;

  let main_rs = b"fn main() {}\n";
  fs::write(path!(project.dir / "main.rs"), &main_rs[..]).map_err(SysError::Io)?;

  cargo::build_dependencies(project, dependency_output)?;

  Ok(())
}

/// Builds the generated project's [`Manifest`]: merges the crate's deps and
/// dev-deps, adds a path dependency on the crate under test, copies the
/// workspace profiles, patches and replacements, and registers one `[[bin]]`
/// per test file.
#[allow(
  clippy::single_call_fn,
  reason = "manifest synthesis owns dependency merging, target registration, feature pruning, and workspace inheritance as one \
            convergence phase"
)]
fn make_manifest(
  workspace: &Directory,
  project_name: &str,
  source_dir: &Directory,
  packages: &[PackageMetadata],
  tests: &[ExpandedTest],
  source_manifest: dependencies::Manifest,
) -> error::Result<Manifest> {
  let crate_name = source_manifest.package.name;
  let workspace_manifest = dependencies::try_get_workspace_manifest(workspace).unwrap_or_default();

  let edition = resolve_edition(source_manifest.package.edition, workspace_manifest.workspace.package.edition)?;

  let cargo_toml_path = source_dir.join("Cargo.toml");
  let mut has_lib_target = true;
  for package_metadata in packages {
    if package_metadata.manifest_path == cargo_toml_path {
      has_lib_target = package_metadata.targets.iter().any(|target| target.crate_types != ["bin"]);
    }
  }

  let dependencies = merge_dependencies(
    &crate_name,
    source_dir,
    source_manifest.dependencies,
    source_manifest.dev_dependencies,
    has_lib_target,
  );

  let mut targets = source_manifest.target;
  for target in targets.values_mut() {
    let dev_dependencies = mem::take(&mut target.dev_dependencies);
    target.dependencies.extend(dev_dependencies);
  }

  let features = prune_features(&source_manifest.features, &dependencies, &targets, has_lib_target, &crate_name);

  let mut workspace_dependencies = workspace_manifest.workspace.dependencies;
  workspace_dependencies
    .retain(|name, _dependency| dependencies_named(name, &dependencies, &targets).any(|dependency| dependency.workspace));

  let mut cargo_features = source_manifest.cargo_features;
  for feature in workspace_manifest.cargo_features {
    if !cargo_features.contains(&feature) {
      cargo_features.push(feature);
    }
  }

  let mut manifest = Manifest {
    cargo_features,
    package: Package {
      name: project_name.to_owned(),
      version: "0.0.0".to_owned(),
      edition,
      resolver: source_manifest.package.resolver,
      publish: false,
    },
    features,
    dependencies,
    target: targets,
    bins: Vec::new(),
    workspace: Some(Workspace {
      dependencies: workspace_dependencies,
    }),
    // Cargo applies these tables from the workspace root.
    profile: workspace_manifest.profile,
    patch: workspace_manifest.patch,
    replace: workspace_manifest.replace,
  };

  manifest.bins.push(Bin {
    name: Name(project_name.to_owned()),
    path: Path::new("main.rs").to_owned(),
  });

  for expanded in tests {
    if expanded.error.is_none() {
      manifest.bins.push(Bin {
        name: expanded.name.clone(),
        path: source_dir.join(&expanded.test.path),
      });
    }
  }

  Ok(manifest)
}

/// Resolves the generated package's edition, inheriting the workspace default
/// when the crate under test declares `edition.workspace = true`.
#[allow(
  clippy::single_call_fn,
  reason = "edition resolution defines the direct-versus-workspace inheritance state transition and its missing-workspace failure"
)]
fn resolve_edition(edition: EditionOrInherit, workspace_edition: Option<Edition>) -> error::Result<Edition> {
  match edition {
    EditionOrInherit::Edition(specified) => Ok(specified),
    EditionOrInherit::Inherit => workspace_edition.ok_or_else(|| ProjectError::NoWorkspaceManifest.into()),
  }
}

/// Merges the crate-under-test's dependencies and dev-dependencies into one map,
/// adding a path dependency on the crate itself when it exposes a library
/// target.
#[allow(
  clippy::single_call_fn,
  reason = "dependency convergence merges normal and development dependencies and conditionally inserts the crate-under-test library edge"
)]
fn merge_dependencies(
  crate_name: &str,
  source_dir: &Directory,
  source_dependencies: Map<String, Dependency>,
  source_dev_dependencies: Map<String, Dependency>,
  has_lib_target: bool,
) -> Map<String, Dependency> {
  let mut dependencies = Map::new();
  dependencies.extend(source_dependencies);
  dependencies.extend(source_dev_dependencies);
  if has_lib_target {
    let _previous = dependencies.insert(crate_name.to_owned(), Dependency {
      version:          None,
      path:             Some(source_dir.clone()),
      optional:         false,
      default_features: Some(false),
      features:         Vec::new(),
      git:              GitSource::default(),
      workspace:        false,
      rest:             Map::new(),
    });
  }
  dependencies
}

/// Rewrites each feature's entries in terms of the generated project's
/// dependency tables, dropping entries that name nothing declared there, and
/// prefixes the crate's own `<crate>/<feature>` enable when it exposes a
/// library target.
///
/// The `<crate>/<feature>` edge cannot reach the crate's dev-dependencies,
/// because Cargo never activates a dependency's dev-dependencies for its
/// dependents. The generated project declares those dev-dependencies itself, so
/// each feature keeps its own `<dependency>/<feature>` entries to build them
/// with the features the test binary was built with.
#[allow(
  clippy::single_call_fn,
  reason = "feature translation keeps every source entry the generated dependency tables satisfy and prefixes the crate-under-test \
            feature edge when a library exists"
)]
fn prune_features(
  features: &Map<String, Vec<String>>,
  dependencies: &Map<String, Dependency>,
  targets: &Map<String, TargetDependencies>,
  has_lib_target: bool,
  crate_name: &str,
) -> Map<String, Vec<String>> {
  features
    .iter()
    .map(|(feature, enables)| {
      let crate_enable = has_lib_target.then(|| format!("{crate_name}/{feature}"));
      let kept = enables
        .iter()
        .filter_map(|enable| generated_enable(enable, features, dependencies, targets));
      (feature.clone(), crate_enable.into_iter().chain(kept).collect())
    })
    .collect()
}

/// Rewrites one source feature entry for the generated project, or returns
/// `None` when the entry names nothing the generated project declares.
///
/// `dep:<name>` stays only for an optional dependency. `<name>/<feature>` stays
/// for any declared dependency. The weak `<name>?/<feature>` stays while some
/// declaration of `<name>` is optional and becomes `<name>/<feature>` when
/// every declaration is required, because a dev-dependency that replaced an
/// optional dependency is always present. A plain `<name>` stays when it names
/// another feature or an optional dependency's implicit feature.
#[allow(
  clippy::single_call_fn,
  reason = "entry translation applies Cargo's feature-value grammar to one source entry against the generated dependency tables"
)]
fn generated_enable(
  enable: &str,
  features: &Map<String, Vec<String>>,
  dependencies: &Map<String, Dependency>,
  targets: &Map<String, TargetDependencies>,
) -> Option<String> {
  let is_declared = |name: &str| dependencies_named(name, dependencies, targets).next().is_some();
  let is_optional = |name: &str| dependencies_named(name, dependencies, targets).any(|dependency| dependency.optional);
  if let Some(dependency) = enable.strip_prefix("dep:") {
    return is_optional(dependency).then(|| enable.to_owned());
  }
  match enable.split_once('/') {
    Some((dependency, feature)) => match dependency.strip_suffix('?') {
      Some(weak_dependency) if is_optional(weak_dependency) => Some(enable.to_owned()),
      Some(weak_dependency) => is_declared(weak_dependency).then(|| format!("{weak_dependency}/{feature}")),
      None => is_declared(dependency).then(|| enable.to_owned()),
    },
    None => (features.contains_key(enable) || is_optional(enable)).then(|| enable.to_owned()),
  }
}

/// Visits every declaration of a dependency name across the merged top-level
/// and target-specific dependency tables.
fn dependencies_named<'manifest>(
  name: &'manifest str,
  dependencies: &'manifest Map<String, Dependency>,
  targets: &'manifest Map<String, TargetDependencies>,
) -> impl Iterator<Item = &'manifest Dependency> {
  dependencies
    .get(name)
    .into_iter()
    .chain(targets.values().filter_map(move |target| target.dependencies.get(name)))
}

/// The batched fast path: builds all `compile_fail` bins at once with
/// `--keep-going`, then checks each against its snapshot from the combined
/// output, collecting one [`CaseReport`] per case.
#[allow(
  clippy::single_call_fn,
  reason = "batched evaluation attributes one keep-going Cargo result across every compile-fail case before applying per-case snapshot \
            policy"
)]
fn run_all(
  project: &Project,
  tests: Vec<ExpandedTest>,
  view: &mut dyn FnMut(&CaseReport, bool),
  show_expected: bool,
  cases: &mut Vec<CaseReport>,
) -> error::Result<()> {
  let mut path_map = Map::new();
  for expanded in tests.iter().filter(|expanded| expanded.error.is_none()) {
    let src_path = CanonicalPath::new(&project.source_dir.join(&expanded.test.path));
    let _previous = path_map.insert(src_path, (&expanded.name, &expanded.test));
  }

  let output = cargo::build_all_tests(project)?;
  let parsed = parse_cargo_json(project, &output.stdout, &path_map);
  let fallback = Stderr::default();

  for expanded in tests {
    let ExpandedTest {
      name,
      test: case,
      error: maybe_error,
      is_from_glob: _,
    } = expanded;
    let outcome = if let Some(error) = maybe_error {
      Err(error)
    } else if let Err(error) = check_source(&project.source_dir, &case.path) {
      Err(error)
    } else {
      let src_path = CanonicalPath::new(&project.source_dir.join(&case.path));
      let this_test = parsed.stderrs.get(&src_path).unwrap_or(&fallback);
      case.check(project, &name, this_test, "", None)
    };
    record_case(case, outcome, view, show_expected, cases);
  }

  Ok(())
}

impl Test {
  /// Builds and checks one test case on its own (the per-test path),
  /// producing its [`Outcome`] or the typed failure.
  #[allow(
    clippy::single_call_fn,
    reason = "single-case evaluation is the state transition from source registration through Cargo output attribution to typed outcome \
              policy"
  )]
  fn evaluate(&self, project: &Project, name: &Name) -> error::Result<Outcome> {
    check_source(&project.source_dir, &self.path)?;

    let mut path_map = Map::new();
    let src_path = CanonicalPath::new(&project.source_dir.join(&self.path));
    let _previous = path_map.insert(src_path.clone(), (name, self));

    let output = cargo::build_test(project, name)?;
    let parsed = parse_cargo_json(project, &output.stdout, &path_map);
    let fallback = Stderr::default();
    let this_test = parsed.stderrs.get(&src_path).unwrap_or(&fallback);
    let executable = parsed.executables.get(&src_path).map(PathBuf::as_path);
    self.check(project, name, this_test, &parsed.stdout, executable)
  }

  /// Dispatches to [`check_pass`](Self::check_pass) or
  /// [`check_compile_fail`](Self::check_compile_fail) by the case's expectation.
  fn check(
    &self,
    project: &Project,
    name: &Name,
    result: &Stderr,
    build_stdout: &str,
    executable: Option<&Path>,
  ) -> error::Result<Outcome> {
    match self.expected {
      Expected::Pass => Self::check_pass(project, name, result.success, build_stdout, &result.stderr, executable),
      Expected::CompileFail => self.check_compile_fail(project, name, result.success, build_stdout, &result.stderr, executable),
    }
  }

  /// Checks a pass-test: it must compile, then its binary must run without
  /// failing — carrying the run output either way.
  #[allow(
    clippy::single_call_fn,
    reason = "pass-case interpretation requires successful compilation followed by successful executable completion with captured \
              diagnostics"
  )]
  fn check_pass(
    project: &Project,
    name: &Name,
    success: bool,
    build_stdout: &str,
    variations: &Variations,
    executable: Option<&Path>,
  ) -> error::Result<Outcome> {
    let preferred = variations.preferred();
    if !success {
      return Err(
        BuildError::CompileFailed(Box::new(CompileFailure {
          diagnostics: preferred.to_owned(),
        }))
        .into(),
      );
    }

    let mut output = cargo::run_test(project, name, executable)?;
    // Prepend the build stdout; `splice` must drop here so the edit applies
    // before `output` is read below.
    drop(output.stdout.splice(..0, build_stdout.bytes()));
    let stdout = normalize::trim(&output.stdout);
    let stderr = normalize::trim(&output.stderr);
    let warnings = preferred.to_owned();
    if output.status.success() {
      Ok(Outcome::Passed(Box::new(PassDetail {
        stdout,
        stderr,
        warnings,
      })))
    } else {
      Err(
        RunnerError::RunFailed(Box::new(RunOutput {
          stdout,
          stderr,
          warnings,
        }))
        .into(),
      )
    }
  }

  /// Checks a `compile_fail` test: it must fail to build, and its diagnostics
  /// must match the saved `.stderr` snapshot — creating, overwriting, or
  /// reporting a missing/mismatched snapshot per the update mode.
  #[allow(
    clippy::single_call_fn,
    reason = "compile-fail interpretation requires failed compilation followed by snapshot reconciliation under the selected update policy"
  )]
  fn check_compile_fail(
    &self,
    project: &Project,
    _name: &Name,
    success: bool,
    build_stdout: &str,
    variations: &Variations,
    _executable: Option<&Path>,
  ) -> error::Result<Outcome> {
    let preferred = variations.preferred();

    if success {
      return Err(
        DiagnosticsError::ShouldNotHaveCompiled(Box::new(UnexpectedSuccess {
          stdout:   build_stdout.to_owned(),
          warnings: preferred.to_owned(),
        }))
        .into(),
      );
    }

    let stderr_path = self.path.with_extension("stderr");

    if !stderr_path.exists() {
      return missing_snapshot(project.update, stderr_path, preferred);
    }

    let expected = fs::read_to_string(&stderr_path)
      .map_err(DiagnosticsError::ReadStderr)?
      .replace("\r\n", "\n");

    if variations.any(|stderr| expected == stderr) {
      return Ok(Outcome::Passed(Box::new(PassDetail {
        stdout:   String::new(),
        stderr:   String::new(),
        warnings: String::new(),
      })));
    }

    match project.update {
      Update::Verify | Update::Wip => Err(
        DiagnosticsError::Mismatch(Box::new(MismatchDetail {
          expected,
          actual: preferred.to_owned(),
        }))
        .into(),
      ),
      Update::Overwrite => overwrite_snapshot(stderr_path, preferred),
    }
  }
}

/// Reconciles a missing `.stderr` snapshot per the update mode: failing under
/// [`Verify`](Update::Verify), writing a `wip` copy under [`Wip`](Update::Wip),
/// or creating it in place under [`Overwrite`](Update::Overwrite).
#[allow(
  clippy::single_call_fn,
  reason = "missing-snapshot reconciliation exhaustively maps Verify, Wip, and Overwrite modes onto typed failures or filesystem \
            transitions"
)]
fn missing_snapshot(update: Update, stderr_path: PathBuf, preferred: &str) -> error::Result<Outcome> {
  match update {
    Update::Verify => Err(
      DiagnosticsError::SnapshotMissing {
        path: stderr_path
      }
      .into(),
    ),
    Update::Wip => {
      let wip_dir = Path::new("wip");
      fs::create_dir_all(wip_dir).map_err(SysError::Io)?;
      let gitignore_path = wip_dir.join(".gitignore");
      fs::write(gitignore_path, "*\n").map_err(SysError::Io)?;
      let stderr_name = stderr_path.file_name().unwrap_or_else(|| OsStr::new("test.stderr"));
      let wip_path = wip_dir.join(stderr_name);
      fs::write(&wip_path, preferred).map_err(DiagnosticsError::WriteStderr)?;
      Ok(Outcome::CreatedWip(Box::new(WipDetail {
        wip_path,
        stderr_path,
        stderr: preferred.to_owned(),
      })))
    }
    Update::Overwrite => overwrite_snapshot(stderr_path, preferred),
  }
}

/// Writes the preferred rendering over the `.stderr` snapshot in place, per
/// [`Overwrite`](Update::Overwrite), and reports the overwrite as its outcome.
fn overwrite_snapshot(stderr_path: PathBuf, preferred: &str) -> error::Result<Outcome> {
  fs::write(&stderr_path, preferred).map_err(DiagnosticsError::WriteStderr)?;
  Ok(Outcome::Overwrote(Box::new(OverwriteDetail {
    stderr_path,
    stderr: preferred.to_owned(),
  })))
}

/// Resolve a registered source the same way Cargo does and retain the original
/// path in any error reported to the caller.
fn check_source(source_dir: &Directory, path: &Path) -> error::Result<()> {
  let metadata = fs::metadata(source_dir.join(path)).map_err(|source| SysError::Open(path.to_owned(), source))?;
  if metadata.is_dir() {
    return Err(SysError::Open(path.to_owned(), io::Error::from(io::ErrorKind::IsADirectory)).into());
  }
  Ok(())
}

/// Restricts `tests` to those selected by a `trybuild=<filter>` command-line
/// argument; with no such argument every case is kept.
///
/// ```text
/// $ cargo test -- ui trybuild=tuple_structs.rs
/// ```
///
/// The first argument after `--` must be the trybuild test name (the `#[test]`
/// function that calls trybuild) so Cargo runs the test at all. The next
/// argument starting with `trybuild=` provides a filename filter: only cases
/// whose filename contains the filter string are run.
#[allow(
  clippy::single_call_fn,
  reason = "the command-line filter boundary isolates host argument observation from deterministic case-selection policy"
)]
fn filter(tests: &mut Vec<ExpandedTest>) {
  filter_with(tests, env::args_os());
}

/// Restricts `tests` to those selected by `trybuild=<filter>` arguments.
#[allow(
  clippy::single_call_fn,
  reason = "iterator-parameterized filtering defines deterministic trybuild argument selection independently of process arguments"
)]
fn filter_with(tests: &mut Vec<ExpandedTest>, args: impl Iterator<Item = OsString>) {
  let filters = TrybuildFilters::from_args(args);

  if filters.fragments.is_empty() {
    return;
  }

  tests.retain(|expanded| filters.matches_path(&expanded.test.path));
}

/// The `trybuild=<fragment>` command-line filters selected for this run.
struct TrybuildFilters {
  /// Non-empty path fragments matched against registered test paths.
  fragments: Vec<String>,
}

impl TrybuildFilters {
  /// Extracts non-empty `trybuild=<fragment>` filters from process arguments.
  #[allow(
    clippy::single_call_fn,
    reason = "filter parsing owns the nonempty `trybuild=` argument grammar before path selection is applied"
  )]
  fn from_args(args: impl Iterator<Item = OsString>) -> Self {
    let fragments = args
      .flat_map(OsString::into_string)
      .filter_map(|arg| {
        const PREFIX: &str = "trybuild=";
        arg.strip_prefix(PREFIX).filter(|rest| !rest.is_empty()).map(ToOwned::to_owned)
      })
      .collect();
    Self {
      fragments,
    }
  }

  /// Whether `path` matches at least one selected filter fragment.
  #[allow(
    clippy::single_call_fn,
    reason = "path matching is the filter value object's core query and names the OR semantics across fragments"
  )]
  fn matches_path(&self, path: &Path) -> bool {
    let rendered = path.to_string_lossy();
    self.fragments.iter().any(|fragment| rendered.contains(fragment))
  }
}

#[cfg(test)]
mod tests {
  /// Library and binary dependency merges with the source directory.
  type DependencyMerges = (Directory, Map<String, Dependency>, Map<String, Dependency>);
  /// The fixture directory and the outcomes of validating its registered paths.
  type SourceObservations = (TempDir, [error::Result<()>; 3]);
  use std::io;
  /// Snapshot transitions, resulting contents, and their workspace.
  type SnapshotObservations = (TempDir, [error::Result<Outcome>; 3], io::Result<String>);
  /// Complete reports and aggregate outcomes.
  type AggregationObservations = ([Report; 3], [error::Result<()>; 3]);
  /// Both feature-retention outcomes and their manifest.
  type FeatureRetention = (Manifest, Option<Vec<String>>, Option<Vec<String>>);
  /// Feature pruning with and without a library target.
  type FeaturePruning = (Map<String, Vec<String>>, Map<String, Vec<String>>);

  use std::iter;
  use std::path::PathBuf;

  use strict_test_support::TempDir;
  use strict_test_support::TestFailure;
  use strict_test_support::ensure_that;

  use super::*;
  use crate::internal::build::cargo::BuildTarget;
  use crate::internal::test_support::TestResult;
  use crate::internal::test_support::generated_manifest_fixture;

  fn expanded(path: impl Into<PathBuf>, expected: Expected) -> ExpandedTest {
    ExpandedTest {
      name:         Name("trybuild000".to_owned()),
      test:         Test {
        path: path.into(),
        expected,
      },
      error:        None,
      is_from_glob: false,
    }
  }

  fn dependency_path(path: impl Into<PathBuf>) -> Dependency {
    Dependency {
      version:          None,
      path:             Some(Directory::new(path.into())),
      optional:         false,
      default_features: None,
      features:         Vec::new(),
      git:              GitSource::default(),
      workspace:        false,
      rest:             Map::new(),
    }
  }

  fn dependency(optional: bool) -> Dependency {
    Dependency {
      version: None,
      path: None,
      optional,
      default_features: None,
      features: Vec::new(),
      git: GitSource::default(),
      workspace: false,
      rest: Map::new(),
    }
  }

  fn case_report(path: &str, outcome: error::Result<Outcome>) -> CaseReport {
    CaseReport {
      path: PathBuf::from(path),
      expected: Expected::CompileFail,
      outcome,
    }
  }

  fn has_case(tests: &[ExpandedTest], file: &str) -> bool {
    tests.iter().any(|case| case.test.path.ends_with(Path::new(file)))
  }

  #[test]
  fn filter_with_keeps_only_matching_trybuild_arguments() -> TestResult<Vec<ExpandedTest>> {
    let mut tests = vec![
      expanded("tests/ui/alpha.rs", Expected::Pass),
      expanded("tests/ui/beta.rs", Expected::CompileFail),
    ];

    filter_with(&mut tests, [OsString::from("test"), OsString::from("trybuild=beta.rs")].into_iter());

    ensure_that(tests, "filter with keeps only matching trybuild arguments", |checked_tests| {
      (checked_tests.len() == 1)
        && (checked_tests
          .first()
          .is_some_and(|only| only.test.path == Path::new("tests/ui/beta.rs")))
    })
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn filter_with_leaves_tests_when_no_filter_is_present() -> TestResult<Vec<ExpandedTest>> {
    let mut tests = vec![
      expanded("tests/ui/alpha.rs", Expected::Pass),
      expanded("tests/ui/beta.rs", Expected::CompileFail),
    ];

    filter_with(&mut tests, [OsString::from("test")].into_iter());

    ensure_that(tests, "filter with leaves tests when no filter is present", |checked_tests| {
      (checked_tests.len() == 2) && (has_case(checked_tests, "alpha.rs")) && (has_case(checked_tests, "beta.rs"))
    })
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn filter_with_matches_any_non_empty_trybuild_argument() -> TestResult<Vec<ExpandedTest>> {
    let mut tests = vec![
      expanded("tests/ui/alpha.rs", Expected::Pass),
      expanded("tests/ui/beta.rs", Expected::CompileFail),
      expanded("tests/ui/gamma.rs", Expected::CompileFail),
    ];

    filter_with(
      &mut tests,
      [
        OsString::from("test"),
        OsString::from("trybuild=alpha"),
        OsString::from("trybuild="),
        OsString::from("trybuild=gamma"),
      ]
      .into_iter(),
    );

    ensure_that(tests, "filter with matches any non empty trybuild argument", |checked_tests| {
      (checked_tests.len() == 2)
        && (has_case(checked_tests, "alpha.rs"))
        && (has_case(checked_tests, "gamma.rs"))
        && (!has_case(checked_tests, "beta.rs"))
    })
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn filter_with_can_select_no_cases() -> TestResult<Vec<ExpandedTest>> {
    let mut tests = vec![
      expanded("tests/ui/alpha.rs", Expected::Pass),
      expanded("tests/ui/beta.rs", Expected::CompileFail),
    ];

    filter_with(&mut tests, [OsString::from("test"), OsString::from("trybuild=missing")].into_iter());

    ensure_that(tests, "a filter with no matching path removes every case", Vec::is_empty)
      .map(drop)
      .map_err(Into::into)
  }

  #[test]
  fn retain_known_features_drops_unknown_active_features() -> TestResult<FeatureRetention> {
    let manifest = Manifest {
      features: [("diff".to_owned(), Vec::new()), ("serde".to_owned(), Vec::new())]
        .into_iter()
        .collect(),
      ..generated_manifest_fixture("trybuild-tests")
    };
    let mut features = Some(vec!["diff".to_owned(), "unknown".to_owned(), "serde".to_owned()]);

    retain_known_features(&mut features, &manifest);
    let mut no_features = None;
    retain_known_features(&mut no_features, &manifest);
    ensure_that(
      (manifest, features, no_features),
      "retention preserves known features and absent detection",
      |observation| {
        let checked_features = &observation.1;
        let checked_no_features = &observation.2;

        checked_features
          .as_ref()
          .is_some_and(|resolved_features| resolved_features == &["diff", "serde"])
          && checked_no_features.is_none()
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn path_dependencies_of_collects_every_table_with_classification_and_exclusions() -> TestResult<(TempDir, Vec<PathDependency>)> {
    let fixture = TempDir::new("path-deps")?;
    let legacy_external = fixture.child("legacy-external");
    let dev_external = fixture.child("dev-external");
    let target_external = fixture.child("target-external");
    let target_dev_external = fixture.child("target-dev-external");
    for path in [&legacy_external, &dev_external, &target_external, &target_dev_external] {
      fs::create_dir_all(path).map_err(|source| TestFailure::Io {
        context: "external dependency directory can be created",
        source,
      })?;
    }

    let mut manifest = dependencies::Manifest::default();
    let _legacy_external = manifest
      .dependencies
      .insert("legacy_external".to_owned(), dependency_path(&legacy_external));
    let _legacy_workspace = manifest
      .dependencies
      .insert("legacy_workspace".to_owned(), dependency_path(fixture.child("legacy-workspace")));
    let _legacy_missing = manifest
      .dependencies
      .insert("legacy_missing".to_owned(), dependency_path(fixture.child("legacy-missing")));
    let _registry = manifest.dependencies.insert("registry".to_owned(), dependency(false));
    let _dev_external = manifest
      .dev_dependencies
      .insert("dev_external".to_owned(), dependency_path(&dev_external));
    let _dev_workspace = manifest
      .dev_dependencies
      .insert("dev_workspace".to_owned(), dependency_path(fixture.child("dev-workspace")));
    let _dev_missing = manifest
      .dev_dependencies
      .insert("dev_missing".to_owned(), dependency_path(fixture.child("dev-missing")));

    let mut target = TargetDependencies {
      dependencies:     Map::new(),
      dev_dependencies: Map::new(),
    };
    let _target_external = target
      .dependencies
      .insert("target_external".to_owned(), dependency_path(&target_external));
    let _target_workspace = target
      .dependencies
      .insert("target_workspace".to_owned(), dependency_path(fixture.child("target-workspace")));
    let _target_missing = target
      .dependencies
      .insert("target_missing".to_owned(), dependency_path(fixture.child("target-missing")));
    let _target_dev_external = target
      .dev_dependencies
      .insert("target_dev_external".to_owned(), dependency_path(&target_dev_external));
    let _target_dev_workspace = target.dev_dependencies.insert(
      "target_dev_workspace".to_owned(),
      dependency_path(fixture.child("target-dev-workspace")),
    );
    let _target_dev_missing = target.dev_dependencies.insert(
      "target_dev_missing".to_owned(),
      dependency_path(fixture.child("target-dev-missing")),
    );
    let _target = manifest.target.insert("cfg(unix)".to_owned(), target);

    let packages = ["legacy_workspace", "dev_workspace", "target_workspace", "target_dev_workspace"].map(|name| PackageMetadata {
      name:          name.to_owned(),
      targets:       Vec::<BuildTarget>::new(),
      manifest_path: PathBuf::new(),
    });

    let paths = path_dependencies_of(&manifest, &packages);

    ensure_that(
      (fixture, paths),
      "dependency collection preserves order, classification, canonical paths, and exclusions",
      |observation| {
        let checked_paths = &observation.1;

        (checked_paths.iter().map(|path| path.name.as_str()).collect::<Vec<_>>()
          == ["legacy_external", "dev_external", "target_external", "target_dev_external"])
          && (checked_paths.iter().map(|path| path.class).collect::<Vec<_>>()
            == [
              PathDependencyClass::LegacyTopLevel,
              PathDependencyClass::Additional,
              PathDependencyClass::Additional,
              PathDependencyClass::Additional,
            ])
          && (checked_paths.iter().all(|path| path.normalized_path.as_ref().is_absolute()))
          && (checked_paths.len() == 4)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn aggregate_reports_failures_wip_and_clean_suites() -> TestResult<AggregationObservations> {
    let clean = Report {
      cases: vec![case_report(
        "tests/ui/pass.rs",
        Ok(Outcome::Passed(Box::new(PassDetail {
          stdout:   String::new(),
          stderr:   String::new(),
          warnings: String::new(),
        }))),
      )],
    };
    let failed = Report {
      cases: vec![case_report(
        "tests/ui/fail.rs",
        Err(
          RunnerError::Failed {
            failures: 1, total: 1
          }
          .into(),
        ),
      )],
    };
    let wip = Report {
      cases: vec![case_report(
        "tests/ui/wip.rs",
        Ok(Outcome::CreatedWip(Box::new(WipDetail {
          wip_path:    PathBuf::from("wip/wip.stderr"),
          stderr_path: PathBuf::from("tests/ui/wip.stderr"),
          stderr:      "error: new\n".to_owned(),
        }))),
      )],
    };

    let outcomes = [aggregate(&clean), aggregate(&failed), aggregate(&wip)];
    ensure_that(
      ([clean, failed, wip], outcomes),
      "aggregation accepts clean suites and rejects failures and new snapshots",
      |observation| {
        let checked_outcomes = &observation.1;
        matches!(checked_outcomes, [Ok(()), Err(_), Err(_)])
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn snapshot_helpers_verify_missing_and_overwrite_in_place() -> TestResult<SnapshotObservations> {
    let fixture = TempDir::new("snapshot-overwrite")?;
    let missing = fixture.child("missing.stderr");
    let overwrite = fixture.child("overwrite.stderr");

    let missing_result = missing_snapshot(Update::Verify, missing, "error: missing\n");
    let overwrite_result = missing_snapshot(Update::Overwrite, overwrite.clone(), "error: created\n");
    let replaced = overwrite_snapshot(overwrite.clone(), "error: replaced\n");
    let contents = fs::read_to_string(&overwrite);
    ensure_that(
      (fixture, [missing_result, overwrite_result, replaced], contents),
      "verify rejects absence and overwrite creates and replaces snapshots",
      |observation| {
        let checked_outcomes = &observation.1;
        let checked_contents = &observation.2;

        matches!(checked_outcomes, [Err(_), Ok(_), Ok(_)]) && checked_contents.as_ref().is_ok_and(|text| text == "error: replaced\n")
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn check_source_resolves_from_the_crate_root_and_preserves_rejected_paths() -> TestResult<SourceObservations> {
    let fixture = TempDir::new("check-source")?;
    fs::write(fixture.child("present.rs"), "fn main() {}\n")?;
    fs::create_dir_all(fixture.child("directory.rs"))?;
    let root = Directory::new(fixture.path());
    let outcomes = ["present.rs", "missing.rs", "directory.rs"].map(|name| check_source(&root, Path::new(name)));
    ensure_that(
      (fixture, outcomes),
      "a crate-relative file is usable and native failures retain each rejected registration",
      |checked| {
        matches!(checked.1, [Ok(()),
          Err(crate::TryBuildError::Sys(SysError::Open(ref missing, ref absent))),
          Err(crate::TryBuildError::Sys(SysError::Open(ref directory, ref is_directory)))
        ] if missing == Path::new("missing.rs") && absent.kind() == io::ErrorKind::NotFound
          && directory == Path::new("directory.rs") && is_directory.kind() == io::ErrorKind::IsADirectory)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn merge_dependencies_adds_self_only_for_library_targets() -> TestResult<DependencyMerges> {
    let source_dir = Directory::new("/crate");
    let mut source_dependencies = Map::new();
    let _normal = source_dependencies.insert("normal".to_owned(), dependency(false));
    let mut source_dev_dependencies = Map::new();
    let _dev = source_dev_dependencies.insert("dev".to_owned(), dependency(false));

    let with_lib = merge_dependencies(
      "demo",
      &source_dir,
      source_dependencies.clone(),
      source_dev_dependencies.clone(),
      true,
    );
    let without_lib = merge_dependencies("demo", &source_dir, source_dependencies, source_dev_dependencies, false);
    ensure_that(
      (source_dir, with_lib, without_lib),
      "dependency merging retains normal and dev dependencies and adds self only for libraries",
      |observation| {
        let checked_source_dir = &observation.0;
        let checked_with_lib = &observation.1;
        let checked_without_lib = &observation.2;

        checked_with_lib.contains_key("normal")
          && checked_with_lib.contains_key("dev")
          && checked_with_lib
            .get("demo")
            .is_some_and(|dependency| dependency.path.as_ref().map(Directory::as_ref) == Some(checked_source_dir.as_ref()))
          && !checked_without_lib.contains_key("demo")
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn prune_features_keeps_entries_the_generated_dependencies_declare() -> TestResult<FeaturePruning> {
    let mut dependencies = Map::new();
    let _top = dependencies.insert("top".to_owned(), dependency(true));
    let _plain = dependencies.insert("plain".to_owned(), dependency(false));
    let _lazy = dependencies.insert("lazy".to_owned(), dependency(true));
    let mut target_dependencies = Map::new();
    let _target_dep = target_dependencies.insert("targeted".to_owned(), dependency(true));
    let mut targets = Map::new();
    let _target = targets.insert("cfg(unix)".to_owned(), TargetDependencies {
      dependencies:     target_dependencies,
      dev_dependencies: Map::new(),
    });
    let mut features = Map::new();
    let _feature = features.insert(
      "feat".to_owned(),
      Vec::from(
        [
          "dep:top", "dep:targeted", "dep:plain", "plain", "lazy", "other", "missing", "plain/extra", "targeted/extra", "missing/extra",
          "top?/extra", "plain?/extra", "missing?/extra",
        ]
        .map(str::to_owned),
      ),
    );
    let _other = features.insert("other".to_owned(), Vec::new());

    let with_lib = prune_features(&features, &dependencies, &targets, true, "demo");
    let without_lib = prune_features(&features, &dependencies, &targets, false, "demo");
    ensure_that(
      (with_lib, without_lib),
      "translation keeps entries naming declared dependencies or features, makes weak entries on required dependencies strong, and \
       prefixes the library edge",
      |observation| {
        let kept = [
          "dep:top", "dep:targeted", "lazy", "other", "plain/extra", "targeted/extra", "top?/extra", "plain/extra",
        ];
        let checked_with_lib = &observation.0;
        let checked_without_lib = &observation.1;

        checked_with_lib.len() == 2
          && checked_with_lib
            .get("feat")
            .is_some_and(|enables| enables.iter().map(String::as_str).eq(iter::once("demo/feat").chain(kept)))
          && checked_with_lib.get("other").is_some_and(|enables| enables == &["demo/other"])
          && checked_without_lib.len() == 2
          && checked_without_lib.get("feat").is_some_and(|enables| enables == &kept)
          && checked_without_lib.get("other").is_some_and(Vec::is_empty)
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn make_manifest_keeps_distinct_cargo_features_for_workspace_profiles() -> TestResult<(TempDir, error::Result<Manifest>)> {
    let fixture = TempDir::new("workspace-profile-features")?;
    let workspace = Directory::new(fixture.path());
    fs::write(
      workspace.join("Cargo.toml"),
      "cargo-features = [\"profile-rustflags\", \"codegen-backend\"]\n[profile.dev]\nrustflags = [\"-Cdebuginfo=1\"]\n",
    )?;
    let source_dir = Directory::new(fixture.child("member"));
    let mut source = dependencies::Manifest::default();
    source.package.name = "demo".to_owned();
    source.cargo_features = vec!["per-package-target".to_owned(), "profile-rustflags".to_owned()];
    let generated = make_manifest(&workspace, "demo-tests", &source_dir, &[], &[], source);

    ensure_that(
      (fixture, generated),
      "workspace profiles and their Cargo features survive synthesis",
      |checked| {
        checked.1.as_ref().is_ok_and(|manifest| {
          let expected_flags = toml::Value::Array(vec![toml::Value::String("-Cdebuginfo=1".to_owned())]);
          manifest.cargo_features == ["per-package-target", "profile-rustflags", "codegen-backend"]
            && manifest.profile.get("dev").and_then(|dev| dev.get("rustflags")) == Some(&expected_flags)
        })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }

  #[test]
  fn make_manifest_skips_bins_for_expansion_errors() -> TestResult<(TempDir, error::Result<Manifest>)> {
    let fixture = TempDir::new("make-manifest")?;
    let workspace = Directory::new(fixture.child("workspace"));
    let source_dir = Directory::new(fixture.child("source"));
    fs::create_dir_all(source_dir.as_ref()).map_err(|source| TestFailure::Io {
      context: "source dir can be created",
      source,
    })?;
    let mut source_manifest = dependencies::Manifest::default();
    source_manifest.package.name = "demo".to_owned();
    let tests = vec![expanded("tests/ui/ok.rs", Expected::CompileFail), ExpandedTest {
      name:         Name("trybuild001".to_owned()),
      test:         Test {
        path:     PathBuf::from("tests/ui/bad.rs"),
        expected: Expected::CompileFail,
      },
      error:        Some(
        RunnerError::Failed {
          failures: 1, total: 1
        }
        .into(),
      ),
      is_from_glob: false,
    }];
    let packages = [PackageMetadata {
      name:          "demo".to_owned(),
      targets:       vec![BuildTarget {
        crate_types: vec!["lib".to_owned()],
      }],
      manifest_path: source_dir.join("Cargo.toml"),
    }];

    let manifest = make_manifest(&workspace, "demo-tests", &source_dir, &packages, &tests, source_manifest);

    ensure_that(
      (fixture, manifest),
      "only successful expansions become generated bins",
      |observation| {
        let checked_manifest = &observation.1;

        checked_manifest.as_ref().is_ok_and(|generated| {
          generated.bins.len() == 2
            && generated.bins.iter().any(|bin| bin.path.ends_with("tests/ui/ok.rs"))
            && !generated.bins.iter().any(|bin| bin.path.ends_with("tests/ui/bad.rs"))
        })
      },
    )
    .map(drop)
    .map_err(Into::into)
  }
}
