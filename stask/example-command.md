<!-- Do not edit; generated file. -->

# Worked `just x` Extension Command

The template ships with an intentionally empty repository-specific extension registry. Standard workflows remain owned by the installed `template` binary; `just x` is the only consumer-compiled command seam.

This example adds `just x release-notes -- --since <REF>` without changing the `justfile`, the installed catalog, or any reusable workflow crate.

## Add the parser dependency

Extend `[dependencies]` in the independent `stask/Cargo.toml`. When a handler first uses `template-core`, move it from `[dev-dependencies]` to `[dependencies]`. Keep `strict-standard` and `strict-test-support` as development dependencies for the executable tests and `publish = false` on the runner. Match the `bpaf` and `template-core` releases used by `template-stask` so the parser and handler share types.

```toml
[dependencies]
bpaf = { version = "0.10.2", registry = "cargo-strict", default-features = false }
template-core = { version = "0.18.0", registry = "cargo-strict" }
template-stask = { version = "0.18.0", registry = "cargo-strict" }
thiserror = { version = "2.1.2", registry = "cargo-strict" }
```

Let the strict runtime select its compatible derive on the same index. Patch incoming requests for the runtime at their original sources. Refresh the runner lock and inspect the selected package IDs.

## Register the command

Replace the empty body of `stask/src/extensions.rs` with a typed repository-owned command enum and registry:

```rust
//! Consumer-owned registry for `just x <name>` commands.

use bpaf::Parser as _;
use bpaf::construct;
use bpaf::long;
use template_core::cli::output::plain;
use template_stask::ExtensionCommandRegistrationError;
use template_stask::ExtensionCommandSet;
use template_stask::RegistryError;

/// Arguments accepted by the release-note extension.
#[derive(Clone, Debug)]
pub struct ReleaseNotes {
  /// Base Git reference to compare against.
  since: String,
}

/// Every repository-specific extension command.
#[derive(Clone, Debug)]
pub enum ProjectCommand {
  /// Generate release notes from Git history.
  ReleaseNotes(ReleaseNotes),
}

/// Native errors raised while constructing this repository's extension registry.
#[derive(Debug, thiserror::Error)]
pub enum RegistrationError {
  /// The parser could not be registered with the supplied metadata.
  #[error(transparent)]
  Parser(#[from] Box<ExtensionCommandRegistrationError<ReleaseNotes, ProjectCommand>>),
  /// The registry rejected the command or could not construct its router.
  #[error(transparent)]
  Registry(#[from] Box<RegistryError<ProjectCommand>>),
}

/// Build the repository extension registry.
///
/// # Errors
///
/// Returns a typed metadata or duplicate-name error before runner construction.
pub fn commands() -> Result<ExtensionCommandSet, RegistrationError> {
  let since = long("since")
    .help("Base Git reference to compare against")
    .argument::<String>("REF")
    .fallback("HEAD".to_owned());
  let options = construct!(ReleaseNotes {
    since
  })
  .to_options();
  let release_notes = template_stask::extension_command(
    "release-notes",
    "Generate release notes from Git history",
    options,
    ProjectCommand::ReleaseNotes,
  )
  .map_err(Box::new)?;

  template_stask::registry(
    "strict-trybuild extensions",
    vec![release_notes],
    |command, context| match command {
      ProjectCommand::ReleaseNotes(ReleaseNotes {
        since,
      }) => context.stdout(&plain(format!(
        "building release notes since {since} from {}",
        context.invocation_dir().display()
      ))),
    },
  )
  .map_err(RegistrationError::from)
}
```

`template-stask` rejects duplicate nested names before constructing the runner. Its top-level command set contains only `x` and is classified as `StaskExtension`, so a repository extension cannot masquerade as an installed standard command.

## Run the extension

The existing recipe forwards the directory from which `just` was invoked and places extension-owned dashed options after the passthrough separator:

```bash
just x release-notes -- --since v1.2.0
```

Per-command help and parser failures use the shared `bpaf` renderer:

```bash
just x release-notes -- --help
```

Direct `stask` invocation remains guarded. Use `just x` locally; CI may invoke the extension runner with its existing `CI` signal.
