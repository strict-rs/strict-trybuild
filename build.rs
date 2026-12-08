//! Build script for trybuild: declares custom `cfg` flags and rerun triggers.

use std::io;

use trybuild_build_directives::write_cargo_directives;

fn main() -> io::Result<()> {
  // Warning: build.rs is not published to crates.io.

  write_cargo_directives(io::stdout().lock())
}
