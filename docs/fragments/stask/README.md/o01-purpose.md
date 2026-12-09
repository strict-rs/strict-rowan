# stask

This crate is the consumer-compiled repository-specific extension seam. It exposes only the guarded `x` router; every standard repository workflow is provided by the installed `template` binary and reached through the root `justfile`.

strict-rowan registers no extension commands. Local tests cover the registered surface and the guard of the built binary; `template-stask` tests the shared runner and registry behavior.
