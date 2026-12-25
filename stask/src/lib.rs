//! Consumer-owned repository extension composition.
//!
//! Standard repository workflows execute through the installed `template`
//! binary. This crate compiles only the guarded local `x` registry.

use std::process::ExitCode;

pub mod extensions;

/// Run the guarded repository-specific extension surface.
#[must_use = "return the extension command's exit status from the process entry point"]
pub fn run() -> ExitCode {
  template_stask::run_with_extensions(extensions::commands())
}

#[cfg(test)]
mod tests {
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_that;
  use template_core::cli::command::CommandSurface;

  use super::extensions;

  /// Complete native extension registration result retained by assertions.
  type Registration = template_stask::RegistryResult<()>;

  #[test]
  fn extension_registry_exposes_only_the_local_x_router() -> Result<(), PredicateFailure<Registration>> {
    ensure_that(
      extensions::commands(),
      "the local extension registry must build and expose only the local x extension surface",
      |registration| {
        let Ok(commands) = registration.as_ref() else {
          return false;
        };
        matches!(
            commands.descriptors().as_slice(),
            [router] if router.name() == "x" && router.surface() == CommandSurface::StaskExtension
        )
      },
    )
    .map(drop)
  }
}
