<!-- Do not edit; generated file. -->

# `trybuild-build-directives`

Emit the Cargo build instructions that `trybuild` uses to watch its test sources and declare its conditional compilation settings.

Call `write_cargo_directives` with a writer. A build script can supply standard output, while a test can supply a byte buffer to inspect the complete ordered stream. A failed write returns the original I/O error.
