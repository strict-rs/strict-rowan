## Extending Automation

`template_stask::empty_registry(...)` keeps `just x` a real extension surface while no repository-specific command is registered. Add a local command with `template_stask::extension_command(...)`, assemble the commands with `template_stask::registry(...)`, and dispatch into a consumer-owned enum and handler. The [worked example](example-command.md) shows the complete change.
