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
