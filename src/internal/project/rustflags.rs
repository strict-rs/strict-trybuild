//! Assembling the rustflags passed to the test crates: trybuild's own cfgs,
//! ignored lints, and any coverage flags forwarded from the environment.

use std::ffi::OsStr;

use toml::Value;

/// Lints silenced in the test crates, where warnings would be noise.
const IGNORED_LINTS: &[&str] = &["dead_code"];

/// Requests one compiler thread when the active compiler accepts this flag.
const SINGLE_THREAD: &str = "-Zthreads=1";

/// The probe deliberately fails at the print request if rustc accepts the thread flag.
pub(in crate::internal) const THREAD_PROBE_FLAGS: &[&str] = &[SINGLE_THREAD, "--print=xxx"];

/// Thread selection established by probing the active compiler once per suite.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::internal) enum RustcThreads {
  /// Leave thread selection to the compiler.
  CompilerDefault,
  /// Use one compiler thread.
  Single,
}

impl RustcThreads {
  /// Return the thread flags for ordinary compilation after the probe.
  pub(in crate::internal) const fn flags(self) -> &'static [&'static str] {
    match self {
      Self::CompilerDefault => &[],
      Self::Single => &[SINGLE_THREAD],
    }
  }
}

/// Read the coverage setting from Cargo's selected host flag source. An encoded
/// value takes precedence, including when it is empty.
#[allow(
  clippy::single_call_fn,
  reason = "coverage selection owns the flag grammar and precedence separately from reading the host environment"
)]
pub(in crate::internal) fn coverage_enabled(encoded: Option<&OsStr>, plain: Option<&OsStr>) -> bool {
  let Some(flags) = encoded.or(plain) else {
    return false;
  };
  let separator = if encoded.is_some() { '\u{1f}' } else { ' ' };
  let mut codegen_argument = false;
  let mut coverage = false;
  for flag in flags.to_string_lossy().split(separator).filter(|flag| !flag.is_empty()) {
    let option = if codegen_argument {
      Some(flag)
    } else {
      flag.strip_prefix("-C").or_else(|| flag.strip_prefix("--codegen="))
    };
    if option == Some("instrument-coverage") {
      coverage = true;
    }
    if let Some(setting) = option.and_then(|argument| argument.strip_prefix("instrument-coverage=")) {
      coverage = matches!(setting, "y" | "yes" | "on" | "true");
    }
    codegen_argument = matches!(flag, "-C" | "--codegen");
  }
  coverage
}

/// Build project-owned flags, forwarding the selected host coverage setting.
#[allow(
  clippy::single_call_fn,
  reason = "the shared flag builder gives dependency and case Cargo requests the same diagnostic and instrumentation policy"
)]
pub(in crate::internal) fn toml_from(coverage: bool, extra_rustflags: &[&'static str]) -> Value {
  let mut rustflags = vec!["--cfg", "trybuild", "--verbose", "--diagnostic-width=140"];

  for &lint in IGNORED_LINTS {
    rustflags.push("-A");
    rustflags.push(lint);
  }

  if coverage {
    rustflags.extend(["-C", "instrument-coverage"]);
  }

  rustflags.extend(extra_rustflags);

  Value::Array(rustflags.into_iter().map(|flag| Value::String(flag.to_owned())).collect())
}

#[cfg(test)]
mod tests {
  use strict_test_support::ComparisonFailure;
  use strict_test_support::ensure_eq;

  use super::*;

  /// Actual and expected forwarding decisions for both Cargo flag sources.
  type CoverageFailure = ComparisonFailure<[bool; 7], [bool; 7]>;

  #[test]
  fn coverage_selection_respects_flag_boundaries_and_cargo_precedence() -> Result<(), CoverageFailure> {
    let plain_coverage = Some(OsStr::new("-Dwarnings -C instrument-coverage"));
    ensure_eq(
      [
        coverage_enabled(None, plain_coverage),
        coverage_enabled(Some(OsStr::new("-C\u{1f}instrument-coverage")), None),
        coverage_enabled(Some(OsStr::new("--codegen=instrument-coverage=yes")), None),
        coverage_enabled(Some(OsStr::new("")), plain_coverage),
        coverage_enabled(Some(OsStr::new("--cfg=host-only -C instrument-coverage")), plain_coverage),
        coverage_enabled(None, Some(OsStr::new("-Cinstrument-coverage -C instrument-coverage=off"))),
        coverage_enabled(None, None),
      ],
      [true, true, true, false, false, false, false],
      "only the effective host coverage setting is forwarded",
    )
    .map(drop)
  }

  #[test]
  fn toml_from_builds_default_and_extra_flags() -> Result<(), ComparisonFailure<Value, Value>> {
    ensure_eq(
      toml_from(false, RustcThreads::Single.flags()),
      Value::Array(
        [
          "--cfg", "trybuild", "--verbose", "--diagnostic-width=140", "-A", "dead_code", "-Zthreads=1",
        ]
        .into_iter()
        .map(|flag| Value::String(flag.to_owned()))
        .collect(),
      ),
      "default flags retain their order, append extra flags, and omit coverage instrumentation",
    )
    .map(drop)
  }

  #[test]
  fn toml_from_forwards_coverage_instrumentation() -> Result<(), ComparisonFailure<Value, Value>> {
    ensure_eq(
      toml_from(true, &[]),
      Value::Array(
        [
          "--cfg", "trybuild", "--verbose", "--diagnostic-width=140", "-A", "dead_code", "-C", "instrument-coverage",
        ]
        .into_iter()
        .map(|flag| Value::String(flag.to_owned()))
        .collect(),
      ),
      "coverage instrumentation is forwarded after the default flags",
    )
    .map(drop)
  }
}
