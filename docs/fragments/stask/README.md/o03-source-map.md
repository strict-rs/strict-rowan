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
