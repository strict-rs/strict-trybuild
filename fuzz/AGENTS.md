<!-- Do not edit; generated file. -->

# Diagnostic normalizer fuzz target

`fuzz/Cargo.toml` owns an independent, private Cargo workspace. Match its package version to `trybuild`. Keep its strict lint policy and its direct dependency on `libfuzzer-sys`. Check the graph whenever the normalizer gains an import.

`fuzz_targets/normalize.rs` exercises the library's `normalize::diagnostics` inside `crate::internal`. Keep the normalizer free of test wiring. The library registers its snapshot cases in `src/internal/diagnostics.rs`.

Supply directories as borrowed paths with trailing separators. Keep the absolute and project-relative source directories consistent. Exercise both dependency classes with the nested path below the parent so the longest matching root can win.

Use nightly for the independent check and lint. A fuzz campaign requires a separate request.

```sh
cargo +nightly check --manifest-path fuzz/Cargo.toml --all-targets
cargo +nightly clippy --manifest-path fuzz/Cargo.toml --all-targets -- -D warnings
```

With `cargo-fuzz` installed, `cargo fuzz check` builds the target, and `cargo fuzz run normalize` starts a campaign.
