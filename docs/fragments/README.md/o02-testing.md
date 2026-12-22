## Testing

Run `just test-all` to exercise the library, examples, integration tests, and doctests. The [Rust syntax tests](tests/rust_syntax.rs) parse and edit Rust source with `ra_ap_syntax`, resolve copied pointers, and pass a name built with the Strict builder to the Rust AST.
