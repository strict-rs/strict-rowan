<!-- Do not edit; generated file. -->

# Rowan

[![docs.rs](https://docs.rs/rowan/badge.svg)](https://docs.rs/rowan/)
[![Crates.io](https://img.shields.io/crates/v/rowan.svg)](https://crates.io/crates/rowan)
[![Crates.io](https://img.shields.io/crates/d/rowan.svg)](https://crates.io/crates/rowan)

Rowan is a library for lossless syntax trees, inspired in part by Swift's [libsyntax](https://github.com/apple/swift/tree/5e2c815edfd758f9b1309ce07bfc01c4bc20ec23/lib/Syntax).

A conceptual overview is available in the [rust-analyzer book](https://rust-analyzer.github.io/book/contributing/syntax.html).

See the [S-expression parser](examples/s_expressions.rs) for a tutorial and [rust-analyzer](https://github.com/rust-analyzer/rust-analyzer/) for real-world usage.

## Choosing a parser API

Both builders produce the same `GreenNode`. Use `rowan::GreenNodeBuilder` for the upstream parser contract. Use [`rowan::strict::GreenNodeBuilder`](src/strict.rs) when the parser needs to report invalid events, reject checkpoints from another parse, or detect an unclosed branch at completion.

| Operation | Upstream API | Checked API |
| --- | --- | --- |
| Finish a parse with no root | `finish()` panics | The Strict builder returns `Err(BuildError::InvalidRootArity { count: 0 })` |
| Visit child nodes | `children()` yields each node directly | `try_children()` yields a `Result` for each step and stops after an error |
| Resolve a location | `try_to_node(&root)` returns an optional node | `resolve(&root)` distinguishes a missing location from a root with a parent |
| Slice text through a UTF-8 character | `slice(range)` defers the failure until the split chunk is read | `try_slice(&range)` rejects the boundary immediately |

The [compatibility plan](docs/upstream-compatibility.md) describes how the two APIs share storage, traversal, and validation.

## Testing

Run `just test-all` to exercise the library, examples, integration tests, and doctests. The [Rust syntax tests](tests/rust_syntax.rs) parse and edit Rust source with `ra_ap_syntax`, resolve copied pointers, and pass a name built with the Strict builder to the Rust AST.

## License

Rowan is primarily distributed under the terms of both the MIT
license and the Apache License (Version 2.0).

See LICENSE-APACHE and LICENSE-MIT for details.
