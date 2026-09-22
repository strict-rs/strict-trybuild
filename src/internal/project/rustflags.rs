//! Assembling the rustflags passed to the test crates: trybuild's own cfgs,
//! ignored lints, and any coverage flags forwarded from the environment.

use std::ffi::OsString;

use toml::Value;

/// Lints silenced in the test crates, where warnings would be noise.
const IGNORED_LINTS: &[&str] = &["dead_code"];

/// Builds the rustflags TOML value from an injected `RUSTFLAGS` value.
#[allow(
  clippy::single_call_fn,
  reason = "the injectable rustflags builder separates pure flag policy from the environment-reading entry point"
)]
pub(in crate::internal) fn toml_from(rustflags_env: Option<OsString>, extra_rustflags: &[&'static str]) -> Value {
  let mut rustflags = vec!["--cfg", "trybuild", "--verbose"];

  for &lint in IGNORED_LINTS {
    rustflags.push("-A");
    rustflags.push(lint);
  }

  if let Some(flags) = rustflags_env {
    // Trybuild deliberately forwards only the coverage instrumentation flag it
    // understands; unrelated host compilation policy must not leak into the
    // generated diagnostic project.
    if flags.to_string_lossy().contains("-C instrument-coverage") {
      rustflags.extend(["-C", "instrument-coverage"]);
    }
  }

  rustflags.extend(extra_rustflags);

  Value::Array(rustflags.into_iter().map(|flag| Value::String(flag.to_owned())).collect())
}

#[cfg(test)]
mod tests {
  use strict_test_support::ComparisonFailure;
  use strict_test_support::ensure_eq;

  use super::*;

  #[test]
  fn toml_from_builds_default_and_extra_flags() -> Result<(), ComparisonFailure<Value, Value>> {
    ensure_eq(
      toml_from(None, &["--diagnostic-width=140"]),
      Value::Array(
        ["--cfg", "trybuild", "--verbose", "-A", "dead_code", "--diagnostic-width=140"]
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
      toml_from(Some(OsString::from("-C instrument-coverage")), &[]),
      Value::Array(
        ["--cfg", "trybuild", "--verbose", "-A", "dead_code", "-C", "instrument-coverage"]
          .into_iter()
          .map(|flag| Value::String(flag.to_owned()))
          .collect(),
      ),
      "coverage instrumentation is forwarded after the default flags",
    )
    .map(drop)
  }
}
