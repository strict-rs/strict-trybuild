//! Guarded extension behavior through the compiled `stask` executable.

#[cfg(test)]
mod tests {
  use std::convert::Infallible;
  use std::path::Path;

  use strict_standard::EnvironmentChange;
  use strict_test_support::BinaryCaptureError;
  use strict_test_support::CapturedBinary;
  use strict_test_support::PredicateFailure;
  use strict_test_support::capture_binary_with;
  use strict_test_support::ensure_that;

  /// Native command preparation and execution outcome.
  type Invocation = Result<CapturedBinary, BinaryCaptureError<Infallible>>;

  /// Rejected help or dispatch observations, retaining both complete outcomes.
  type CliFailure = Box<PredicateFailure<[Invocation; 2]>>;

  /// Pass the same guard signal that the `just x` recipe exports.
  fn invoke(arguments: &[&str]) -> Invocation {
    capture_binary_with(Path::new(env!("CARGO_BIN_EXE_stask")), arguments, |request| {
      request.environment.push(EnvironmentChange::Set {
        name:  "STASK_VIA_JUST".into(),
        value: "1".into(),
      });
      Ok(())
    })
  }

  #[test]
  fn guarded_x_serves_help_and_reports_empty_dispatch() -> Result<(), CliFailure> {
    ensure_that(
      [invoke(&["--no-color", "x", "--", "--help"]), invoke(&["--no-color", "x"])],
      "guarded help succeeds and dispatch reports the empty extension registry",
      |observed| match *observed {
        [Ok(ref help), Ok(ref empty)] => {
          (
            help.output.status.success(),
            String::from_utf8_lossy(&help.output.stdout).contains("Project extension commands"),
            empty.output.status.code(),
            String::from_utf8_lossy(&empty.output.stderr).contains("no repository-specific extension commands are registered"),
          ) == (true, true, Some(1), true)
        }
        _ => false,
      },
    )
    .map(drop)
    .map_err(Box::new)
  }
}
