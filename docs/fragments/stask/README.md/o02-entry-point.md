## Entry Point

Invoke repository extensions as `just x <name>`. The `RunnerMode::Stask` guard rejects direct unguarded execution unless `STASK_VIA_JUST=1` or `CI` is present. Extension-runner color policy uses `STASK_COLOR` and falls back to `CARGO_TERM_COLOR`.
