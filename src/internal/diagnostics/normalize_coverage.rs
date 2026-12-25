use std::path::PathBuf;

use strict_test_support::ComparisonFailure;
use strict_test_support::PredicateFailure;
use strict_test_support::ensure_eq;
use strict_test_support::ensure_that;

use super::normalize;
use super::normalize::Context;
use crate::internal::model::PathDependency;
use crate::internal::model::PathDependencyClass;
use crate::internal::sys::directory::Directory;

struct Fixture {
  source_dir:          Directory,
  relative_source_dir: Directory,
  workspace:           Directory,
  target_dir:          Directory,
  input_file:          PathBuf,
  path_deps:           Vec<PathDependency>,
}

impl Fixture {
  fn new() -> Self {
    let dep_dir = Directory::new("/vendor/helper");
    Self {
      source_dir:          Directory::new("/workspace/crate"),
      relative_source_dir: Directory::new("../../../../crate"),
      workspace:           Directory::new("/workspace"),
      target_dir:          Directory::new("/workspace/target"),
      input_file:          PathBuf::from("tests/ui/case.rs"),
      path_deps:           vec![PathDependency {
        name:            "helper".to_owned(),
        normalized_path: dep_dir,
        class:           PathDependencyClass::LegacyTopLevel,
      }],
    }
  }

  fn context(&self) -> Context<'_> {
    Context {
      krate:               "demo",
      source_dir:          self.source_dir.as_ref(),
      relative_source_dir: self.relative_source_dir.as_ref(),
      workspace:           self.workspace.as_ref(),
      input_file:          &self.input_file,
      target_dir:          self.target_dir.as_ref(),
      path_dependencies:   &self.path_deps,
    }
  }

  fn preferred(&self, input: &str) -> String {
    normalize::diagnostics(input, &self.context()).preferred().to_owned()
  }
}

/// A rendered diagnostic and every fragment required by the scenario.
type RequiredFragments<const COUNT: usize> = (String, [&'static str; COUNT]);

/// A missing fragment retains the rendered output and its expected fragments.
type FragmentFailure<const COUNT: usize> = Box<PredicateFailure<RequiredFragments<COUNT>>>;

/// Check a set of required fragments without discarding the output on failure.
fn ensure_fragments<const COUNT: usize>(
  rendered: String,
  expected: [&'static str; COUNT],
  context: &'static str,
) -> Result<RequiredFragments<COUNT>, FragmentFailure<COUNT>> {
  ensure_that((rendered, expected), context, |observation| {
    observation.1.iter().all(|fragment| observation.0.contains(fragment))
  })
  .map_err(Box::new)
}

/// Check that the newest normalization rewrites `input` to `expected` and that an earlier one keeps
/// `input` unchanged.
fn ensure_appended_rewrite(
  input: &str,
  expected: &str,
  context: &'static str,
) -> Result<normalize::Variations, Box<PredicateFailure<normalize::Variations>>> {
  let fixture = Fixture::new();
  ensure_that(normalize::diagnostics(input, &fixture.context()), context, |variations| {
    variations.preferred() == expected && variations.any(|candidate| candidate == input)
  })
  .map_err(Box::new)
}

/// The result of comparing a rendered diagnostic with its input. Success and failure both keep the
/// two texts.
type InputComparison = Result<(String, &'static str), ComparisonFailure<String, &'static str>>;

/// Check that the newest normalization keeps `input` unchanged.
fn ensure_unchanged(input: &'static str, context: &'static str) -> InputComparison {
  ensure_eq(Fixture::new().preferred(input), input, context)
}

#[test]
fn generated_locations_preserve_the_input_and_distinguish_neighboring_crates() -> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  ensure_appended_rewrite(
    "error: example\n --> ../../../../crate/tests/ui/case.rs:5:6\n ::: ../../../../crate-other/tests/ui/case.rs:7:8\n",
    "error: example\n --> tests/ui/case.rs:5:6\n ::: ../../../../crate-other/tests/ui/case.rs:7:8\n",
    "only the generated project's complete source directory prefix belongs to the tested crate",
  )
  .map(drop)
}

#[test]
fn generated_paths_in_suggestions_preserve_the_input_spelling_and_older_snapshots()
-> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  ensure_appended_rewrite(
    "help: consider adding a `main` function to `../../../../crate/tests/ui/case.rs` or `..\\..\\..\\..\\Crate\\Tests\\Mixed.rs`\n",
    "help: consider adding a `main` function to `$DIR/tests/ui/case.rs` or `$DIR/Tests/Mixed.rs`\n",
    "normalize both path separators in quoted suggestions and keep the historical rendering available",
  )
  .map(drop)
}

#[test]
fn unrelated_text_and_quoted_paths_outside_the_crate_keep_their_identity() -> Result<(), ComparisonFailure<String, &'static str>> {
  ensure_unchanged(
    "help: `../../../../crate-other/test.rs`, `../../../../crate/../other/test.rs`, and `prefix/../../../../crate/test.rs`\nnote: \
     ../../../../crate/unquoted.rs and `../../../../crate/unfinished.rs\n",
    "only a complete quoted path rooted at the tested source directory is a generated source reference",
  )
  .map(drop)
}

#[test]
fn trim_variation_any_and_concat_cover_empty_and_nonempty_paths() -> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  let fixture = Fixture::new();
  let mut first = normalize::diagnostics("error: first\n", &fixture.context());
  let empty = normalize::diagnostics("", &fixture.context());
  let second = normalize::diagnostics("error: second\n", &fixture.context());

  first.concat(&empty);
  first.concat(&second);

  ensure_that(
    first,
    "trim variation any and concat cover empty and nonempty paths",
    |checked_first| {
      (normalize::trim("").is_empty())
        && (normalize::trim("text  \n\n") == "text\n")
        && (checked_first.any(|variation| variation.contains("error: second")))
        && (checked_first.preferred().contains("error: first"))
        && (checked_first.preferred().contains("error: second"))
    },
  )
  .map(drop)
  .map_err(Box::new)
}

#[test]
fn location_rewrites_cover_source_workspace_path_deps_registry_and_out_dir() -> Result<(), FragmentFailure<7>> {
  let fixture = Fixture::new();
  let rendered = fixture.preferred(
    "error: paths\n--> /workspace/crate/src/lib.rs:10:20\n::: /workspace/crate/src/other.rs:30:40\n--> generated from \
     /workspace/crate/src/inline.rs:50:60\n--> /vendor/helper/src/lib.rs:5:6\n--> \
     /home/me/.cargo/registry/src/index.crates.io-1949cf8c6b5b557f/serde_json-1.0.64/src/de.rs:1:2\n--> \
     /workspace/target/debug/build/build_helper-0123456789abcdef/out/generated.rs:7:8\n--> \
     /workspace/target/debug/build/not-an-out-dir/out/generated.rs:9:10\n",
  );

  ensure_fragments(
    rendered,
    [
      "--> src/lib.rs",
      "::: src/other.rs",
      "--> generated from $DIR/src/inline.rs",
      "--> $HELPER/src/lib.rs",
      "--> $CARGO/serde_json-$VERSION/src/de.rs",
      "--> $OUT_DIR[build_helper]/generated.rs",
      "not-an-out-dir/out/generated.rs",
    ],
    "location rewrites cover source workspace path deps registry and out dir",
  )
  .map(drop)
}

#[test]
fn custom_registry_normalization_is_appended_and_preserves_historical_output() -> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  ensure_appended_rewrite(
    concat!(
      "error: custom registry\n",
      "--> /home/me/.cargo/registry/src/my-cdn.example.com-abcdef1234567890/demo-1.2.3/src/lib.rs:4:5\n",
    ),
    "error: custom registry\n--> $CARGO/demo-$VERSION/src/lib.rs\n",
    "custom registry normalization is appended and preserves historical output",
  )
  .map(drop)
}

#[test]
fn separate_crate_name_normalization_is_appended_and_preserves_historical_output()
-> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  ensure_appended_rewrite(
    concat!(
      "error: separate crate name\n",
      "--> /workspace/target/debug/build/build_helper/0123456789abcdef/out/generated.rs:4:5\n",
    ),
    "error: separate crate name\n--> $OUT_DIR[build_helper]/generated.rs\n",
    "separate crate name normalization is appended and preserves historical output",
  )
  .map(drop)
}

#[test]
fn malformed_registry_paths_remain_unchanged() -> Result<(), ComparisonFailure<String, &'static str>> {
  ensure_unchanged(
    concat!(
      "error: malformed registries\n",
      "--> /cargo/registry/src/custom-abcdef123456789/demo/src/lib.rs:1:2\n",
      "--> /cargo/registry/src/custom-ABCDEF1234567890/demo/src/lib.rs:3:4\n",
      "--> /cargo/registry/src/custom-abcdef123456789g/demo/src/lib.rs:5:6\n",
      "--> /cargo/registry/src/-abcdef1234567890/demo/src/lib.rs:7:8\n",
      "--> /cargo/registry/src/unqualified/demo/src/lib.rs:9:10\n",
      "--> /cargo/registry/src/custom-abcdef1234567890\n",
      "--> /cargo/registry/source/custom-abcdef1234567890/demo/src/lib.rs:11:12\n",
    ),
    "malformed registry paths and source paths with similar names keep their original locations",
  )
  .map(drop)
}

#[test]
fn out_paths_without_a_crate_and_hash_directory_remain_unchanged() -> Result<(), ComparisonFailure<String, &'static str>> {
  ensure_unchanged(
    concat!(
      "error: malformed output directories\n",
      "--> /workspace/target/debug/build/build_helper/0123456789abcde/out/generated.rs:1:2\n",
      "--> /workspace/target/debug/build/build_helper/0123456789abcdef0/out/generated.rs:3:4\n",
      "--> /workspace/target/debug/build/build_helper/0123456789ABCDEF/out/generated.rs:5:6\n",
      "--> /workspace/target/debug/build/build_helper/0123456789abcdeg/out/generated.rs:7:8\n",
      "--> /workspace/target/debug/build/build_helper/0123456789abcdef/nested/out/generated.rs:9:10\n",
      "--> /workspace/target/0123456789abcdef/out/generated.rs:11:12\n",
    ),
    "an `out` directory keeps its location unless a crate directory and a hash directory precede it",
  )
  .map(drop)
}

#[test]
fn expanded_path_dependencies_choose_longest_match_and_keep_first_tie_and_historical_match()
-> Result<(), Box<PredicateFailure<normalize::Variations>>> {
  let mut fixture = Fixture::new();
  fixture.path_deps = vec![
    PathDependency {
      name:            "parent".to_owned(),
      normalized_path: Directory::new("/vendor/parent"),
      class:           PathDependencyClass::LegacyTopLevel,
    },
    PathDependency {
      name:            "nested_first".to_owned(),
      normalized_path: Directory::new("/vendor/parent/nested"),
      class:           PathDependencyClass::Additional,
    },
    PathDependency {
      name:            "nested_second".to_owned(),
      normalized_path: Directory::new("/vendor/parent/nested"),
      class:           PathDependencyClass::Additional,
    },
  ];
  let variations = normalize::diagnostics(
    "error: nested\n--> /vendor/parent/nested/src/lib.rs:1:2\n--> /vendor/parentish/src/lib.rs:3:4\n",
    &fixture.context(),
  );

  ensure_that(
    variations,
    "expanded path dependencies choose longest match and keep first tie and historical match",
    |checked_variations| {
      let preferred = checked_variations.preferred();
      (preferred.contains("--> $NESTED_FIRST/src/lib.rs"))
        && (!preferred.contains("$NESTED_SECOND"))
        && (checked_variations.any(|candidate| candidate.contains("--> $PARENT/nested/src/lib.rs")))
        && (preferred.contains("/vendor/parentish/src/lib.rs"))
    },
  )
  .map(drop)
  .map_err(Box::new)
}

#[test]
fn rustlib_and_near_miss_registry_paths_take_opposite_branches() -> Result<(), Box<PredicateFailure<String>>> {
  let fixture = Fixture::new();
  let rendered = fixture.preferred(
    "error: rust paths\n--> /rustc/0123456789abcdef0123456789abcdef01234567/library/core/src/lib.rs:1:2\n--> \
     /rustc/not-a-valid-hash/library/core/src/lib.rs:3:4\n--> \
     /rustc/0123456789abcdef0123456789abcdef01234567/compiler/rustc_driver/src/lib.rs:4:5\n--> \
     /home/me/.cargo/registry/src/index.crates.io-notvalid/serde_json-1.0.64/src/de.rs:5:6\n",
  );

  ensure_that(
    rendered,
    "standard-library paths are normalized and compiler or malformed paths retain their locations",
    |checked_rendered| {
      (checked_rendered.contains("--> $RUST/core/src/lib.rs"))
        && (checked_rendered.contains("/rustc/not-a-valid-hash/library/core/src/lib.rs"))
        && (checked_rendered.contains("/rustc/0123456789abcdef0123456789abcdef01234567/compiler/rustc_driver/src/lib.rs:4:5"))
        && (checked_rendered.contains("index.crates.io-notvalid"))
    },
  )
  .map(drop)
  .map_err(Box::new)
}

#[test]
fn strip_line_variants_remove_rustc_trailers_and_keep_near_misses() -> Result<(), Box<PredicateFailure<String>>> {
  let fixture = Fixture::new();
  let rendered = fixture.preferred(
    "error: main\n= note: this compiler was built on 2026-01-01; consider upgrading it if it is out of date\nerror: Could not compile \
     `demo`.\nerror: could not compile `demo`.\nSome errors have detailed explanations: E0001, E0002.\nFor more information about an \
     error, try `rustc --explain E0001`.\nFor more information about this error, try `rustc --explain E0001`.\nTo learn more, run the \
     command again with --verbose.\n= note: this compiler was built yesterday; consider upgrading it if it is out of date\nwarning: kept\n",
  );

  ensure_that(
    rendered,
    "strip line variants remove rustc trailers and keep near misses",
    |checked_rendered| {
      (!checked_rendered.contains("Could not compile"))
        && (!checked_rendered.contains("could not compile"))
        && (!checked_rendered.contains("detailed explanations"))
        && (!checked_rendered.contains("built on 2026"))
        && (checked_rendered.contains("built yesterday"))
        && (checked_rendered.contains("warning: kept"))
    },
  )
  .map(drop)
  .map_err(Box::new)
}

#[test]
fn list_and_note_normalizers_cover_digit_and_textual_variants() -> Result<(), Box<PredicateFailure<String>>> {
  let fixture = Fixture::new();
  let rendered = fixture.preferred(concat!(
    "error: lists\n",
    "= help: the following types implement trait Example:\n",
    "            Type01\n",
    "            Type02\n",
    "            Type03\n",
    "            Type04\n",
    "            Type05\n",
    "            Type06\n",
    "            Type07\n",
    "            Type08\n",
    "            Type09\n",
    "            Type10\n",
    "            Type11\n",
    "and 12 others\n",
    "and many others\n",
    "= note: the full type name has been written to '/tmp/long-type.txt'\n",
    "= note: the full name for the type has been written to '/tmp/other-long-type.txt'\n",
  ));

  ensure_that(
    rendered,
    "list and note normalizers cover digit and textual variants",
    |checked_rendered| {
      (checked_rendered.contains("and $N others"))
        && (checked_rendered.contains("and many others"))
        && (!checked_rendered.contains("long-type.txt"))
        && (!checked_rendered.contains("Type11"))
    },
  )
  .map(drop)
  .map_err(Box::new)
}

#[test]
fn unindent_handles_heading_notes_suggestions_and_arrow_lookahead() -> Result<(), FragmentFailure<5>> {
  let fixture = Fixture::new();
  let rendered = fixture.preferred(
    "note: standalone heading\n--> tests/ui/case.rs:1:1\n|\n1 | fn main() {\n| ^^^^^^^^^\n| + let value = 1;\n| - let value = 0;\n= note: \
     continuation\nmore detail\nwarning: nested\n::: tests/ui/case.rs:2:1\n|\n2 | helper();\n",
  );

  ensure_fragments(
    rendered,
    [
      "note: standalone heading", "| + let value = 1;", "| - let value = 0;", "more detail", "warning: nested",
    ],
    "unindent handles heading notes suggestions and arrow lookahead",
  )
  .map(drop)
}
