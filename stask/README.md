<!-- Do not edit; generated file. -->

# stask

This crate is the consumer-compiled repository-specific extension seam. It exposes only the guarded `x` router; every standard repository workflow is provided by the installed `template` binary and reached through the root `justfile`.

strict-rowan registers no extension commands. Local tests cover the registered surface and the guard of the built binary; `template-stask` tests the shared runner and registry behavior.

## Entry Point

Invoke repository extensions as `just x <name>`. The `RunnerMode::Stask` guard rejects direct unguarded execution unless `STASK_VIA_JUST=1` or `CI` is present. Extension-runner color policy uses `STASK_COLOR` and falls back to `CARGO_TERM_COLOR`.

## Source Map

```text
stask/
|-- Cargo.toml              # depends on the shared template-stask runner
|-- README.md               # generated from docs/fragments/stask/README.md
|-- AGENTS.md               # generated maintainer guidance
|-- example-command.md      # generated worked extension example
|-- src/
|   |-- lib.rs              # local registry composition
|   |-- main.rs             # thin call to stask::run()
|   `-- extensions.rs       # repository-specific just-x registry
`-- tests/
    `-- guard_contracts.rs  # guard and empty-registry behavior of the built binary
```

## Extending Automation

`template_stask::empty_registry(...)` keeps `just x` a real extension surface while no repository-specific command is registered. Add a local command with `template_stask::extension_command(...)`, assemble the commands with `template_stask::registry(...)`, and dispatch into a consumer-owned enum and handler. The [worked example](example-command.md) shows the complete change.
