## Extending Automation

This checkout intentionally starts with `template_stask::empty_registry(...)`, so `just x` remains a real extension surface even when no repository-specific command is registered.

Add a local command with `template_stask::extension_command(...)`, assemble unique nested commands with `template_stask::registry(...)`, and dispatch into a consumer-owned enum and handler. Do not add a standard installed command set or move reusable behavior into this local crate.

Changes needed by more than one repository belong in the capability-owning `template-rs` crate and are exposed through `template-cli` when they are standard commands.
