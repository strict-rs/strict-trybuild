//! Fuzz target exercising `normalize::diagnostics`.
#![no_main]

/// Run the library normalizer with fixed source roots and path dependencies.
#[path = "../../src/internal"]
mod internal {
  /// Shared value types used by the included normalizer.
  pub(in crate::internal) mod model {
    use std::path::Path;

    /// A path dependency whose on-disk location is normalized out of diagnostics.
    pub(in crate::internal) struct PathDependency {
      /// The dependency's crate name.
      pub(in crate::internal) name:            String,
      /// The canonicalized path to the dependency on disk.
      pub(in crate::internal) normalized_path: &'static Path,
      /// Whether the dependency belongs to the historical or expanded discovery set.
      pub(in crate::internal) class:           PathDependencyClass,
    }

    /// The compatibility class of a discovered path dependency.
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    pub(in crate::internal) enum PathDependencyClass {
      /// A root dependency recognized by historical normalization stages.
      LegacyTopLevel,
      /// A dependency discovered from an expanded manifest table.
      Additional,
    }
  }

  /// The diagnostic normalizer under test.
  #[path = "diagnostics"]
  pub(in crate::internal) mod diagnostics {
    #[path = "normalize.rs"]
    pub(in crate::internal) mod normalize;
  }

  use std::path::Path;

  use libfuzzer_sys::fuzz_target;

  use self::diagnostics::normalize;
  use self::diagnostics::normalize::Context;
  use self::model::PathDependency;
  use self::model::PathDependencyClass;

  fuzz_target!(|string: &str| {
    if string.len() > 500 {
      return;
    }
    let context = Context {
      krate:               "trybuild000",
      input_file:          Path::new("tests/ui/error.rs"),
      source_dir:          Path::new("/git/trybuild/test_suite/"),
      relative_source_dir: Path::new("../../../../test_suite/"),
      workspace:           Path::new("/git/trybuild/"),
      target_dir:          Path::new("/git/trybuild/target/"),
      path_dependencies:   &[
        PathDependency {
          name:            String::from("diesel"),
          normalized_path: Path::new("/vendor/diesel/"),
          class:           PathDependencyClass::LegacyTopLevel,
        },
        PathDependency {
          name:            String::from("diesel_derives"),
          normalized_path: Path::new("/vendor/diesel/derives/"),
          class:           PathDependencyClass::Additional,
        },
      ],
    };
    let mut variations = normalize::diagnostics(string, &context);
    let preferred = variations.preferred();
    let _matches_preferred = variations.any(|candidate| candidate == preferred);
    let empty = normalize::diagnostics("", &context);
    variations.concat(&empty);
    drop(normalize::trim(string.as_bytes()));
  });
}
