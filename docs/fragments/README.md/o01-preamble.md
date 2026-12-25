Trybuild
========

The [Strict fork of Trybuild](https://github.com/strict-rs/strict-trybuild) runs Rust compiler tests and checks their diagnostics. If you are migrating from [upstream](https://github.com/dtolnay/trybuild), register cases on a mutable `TestCases` and call `run()` or `try_run()` explicitly. Dropping the collection leaves every case unexecuted.

<p align="center">
<a href="#compile-fail-tests">
<img src="https://user-images.githubusercontent.com/1940490/57186574-76469e00-6e96-11e9-8cb5-b63b657170c9.png" width="600">
</a>
</p>

Such tests are commonly useful for testing error reporting involving procedural
macros. We would write test cases triggering either errors detected by the macro
or errors detected by the Rust compiler in the resulting expanded code, and
compare against the expected errors to ensure that they remain user-friendly.

This style of testing is sometimes called *ui tests* because they test aspects
of the user's interaction with a library outside of what would be covered by
ordinary API tests.

Nothing here is specific to macros; trybuild would work equally well for testing
misuse of non-macro APIs.

With Rust `1.100` or later and the `cargo-strict` registry configured, add this development dependency to the crate that owns the fixtures.

```toml
[dev-dependencies]
trybuild = { version = "1.0.130", registry = "cargo-strict" }
```

<br>
