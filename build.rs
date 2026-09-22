//! Build script for trybuild: declares custom `cfg` flags and rerun triggers.

use std::io;

/// Complete ordered instruction stream consumed by Cargo.
const CARGO_DIRECTIVES: &[u8] = b"cargo:rerun-if-changed=src/tests\n\
cargo:rustc-cfg=check_cfg\n\
cargo:rustc-check-cfg=cfg(check_cfg)\n\
cargo:rustc-check-cfg=cfg(trybuild_no_target)\n";

/// Write the complete Cargo instruction stream to `output`.
#[allow(
  clippy::single_call_fn,
  reason = "the build script and its explicit test target compile this shared owner under disjoint cfg modes"
)]
fn write_cargo_directives(mut output: impl io::Write) -> io::Result<()> {
  output.write_all(CARGO_DIRECTIVES)
}

#[cfg(not(test))]
fn main() -> io::Result<()> {
  // Warning: build.rs is not published to crates.io.

  write_cargo_directives(io::stdout().lock())
}

#[cfg(test)]
mod tests {
  /// Directive write result and all emitted bytes.
  type DirectiveOutput = (io::Result<()>, Vec<u8>);
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;

  use super::*;

  #[test]
  fn writes_the_complete_ordered_cargo_directive_stream() -> Result<(), PredicateFailure<DirectiveOutput>> {
    let mut output = Vec::new();
    let written = write_cargo_directives(&mut output);
    ensure_that(
      (written, output),
      "the build script writes every Cargo directive in order",
      |observation| {
        let checked_written = &observation.0;
        let checked_output = &observation.1;
        checked_written.is_ok() && checked_output == CARGO_DIRECTIVES
      },
    )
    .map(drop)
  }

  #[test]
  fn propagates_cargo_directive_write_failures() -> Result<(), PredicateFailure<io::Result<()>>> {
    let mut no_capacity = [];
    ensure_that(
      write_cargo_directives(no_capacity.as_mut_slice()),
      "the rejected write retains its native WriteZero error",
      |checked_outcome| {
        checked_outcome
          .as_ref()
          .is_err_and(|error| error.kind() == io::ErrorKind::WriteZero)
      },
    )
    .map(drop)
  }
}
