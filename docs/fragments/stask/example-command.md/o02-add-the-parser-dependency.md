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
