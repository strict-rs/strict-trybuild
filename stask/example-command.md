<!-- Do not edit; generated file. -->

# Worked `just x` Extension Command

The template ships with an intentionally empty repository-specific extension registry. Standard workflows remain owned by the installed `template` binary; `just x` is the only consumer-compiled command seam.

This example adds `just x release-notes -- --since <REF>` without changing the `justfile`, the installed catalog, or any reusable workflow crate.

## Add the parser dependency

When adding the first typed extension parser, declare `bpaf` in the root workspace with the same source as `template-core`:

```toml
[workspace.dependencies]
bpaf = { version = "0.10", git = "https://github.com/strict-rs/strict-bpaf.git", branch = "async", default-features = false }
```

In `stask/Cargo.toml`, add `bpaf` and `thiserror` and move `template-core` from dev-dependencies to dependencies for the command handler:

```toml
[dependencies]
bpaf.workspace = true
template-core.workspace = true
template-stask.workspace = true
thiserror.workspace = true
```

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
    "repository extensions",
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
