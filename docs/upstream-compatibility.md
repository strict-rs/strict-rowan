# Rebuilding Rowan on the upstream API

Build unmodified `ra_ap_syntax` against this checkout and exercise its parser, syntax pointers, and editor. The reference consumer is `ra_ap_syntax 0.0.373`. Its published dependency on `rowan 0.18.0-alpha.2` identifies the source contract that exposed the regression. These versions describe the reproduction. Keep dependency requirements open to compatible upgrades.

## Establish the source baseline

1. Keep a recoverable reference to the outgoing `strict` tip and preserve the pending manifest and lockfile changes. Keep this plan available across the reset. Leave the legacy `strict` registry and all four published releases untouched. Prepare future distribution through `cargo-strict`.
2. Reset the local `strict` branch to the fetched `upstream/master`. The reviewed upstream tip is [`e3640be`](https://github.com/rust-analyzer/rowan/commit/e3640be87f7e147350cea3f16c3f9fd928225ed3). Compare it with the [published source](https://github.com/rust-analyzer/rowan/commit/d9c5dc89127aaaf6947aa9ac3b9862f60326aa52), including the later corrections for zero-width tokens, trivia, and empty ranges. Use the upstream public types, signatures, trait bounds, features, and semantics as the starting point.
3. Retain the repository's Rust edition, toolchain, dependency policy, independent `stask`, and standard `just` workflows. Reconcile their inputs against the new source tree. Replace exact registry patch constraints with compatible requirements. Keep the local `[patch.crates-io]` entry for `rowan` at `.` in the product and `..` in the runner. Keep the runner's patch for the registry its dependencies request pointing to the same checkout. Align both locks through Cargo.
4. Review the saved implementation by capability. Reuse proven safe components where they implement the upstream contract. Map tests for live behavior to their owners before replacing a module. Preserve the original source and tests in the recovery reference through integration.

## Prove substitution before reworking storage

The consuming workspace controls each source override. Run the consumer with its ordinary features and an override for the source it requests. Confirm the selected package identity and source for each edge, including any independent workspace. A build can succeed while a registry copy supplies the implementation being tested.

```text
Unmodified Rust syntax consumer  ── crates.io override ──┐
                                                       ├── checkout Rowan
Runner's syntax dependency      ── registry override ────┘
```

Check the Rust syntax consumer independently first. Exercise parsing a file with comments and whitespace, resolving a field pointer, replacing an identifier, and reparsing the result. Check token order, precise text ranges, preserved trivia, the selected node, and the original tree after the edit. Include malformed Rust, a missing location, and a zero-width boundary. Record the package selected in each run. A second copy of Rowan on the tested edge invalidates the substitution result.

## Reimplement the internals in dependency order

| Owner | Contract to preserve | Evidence that would catch drift |
| --- | --- | --- |
| Green storage and interning | Keep distinct `GreenNodeData` and `GreenTokenData`, borrowed children, `Deref`, `Borrow`, `ToOwned`, and structural sharing. Use safe shared storage and iterative destruction. | Borrow the first token through the public types, distinguish a node in the same slot, and check allocation reuse, mixed child offsets, and deeply nested drops. |
| Token trivia and text | Track leading and trailing trivia, inclusive and trimmed ranges, and UTF-8 boundaries using the same offsets as navigation. | Exercise empty text, multibyte text, nested empty nodes, adjacent trivia, and tokens whose entire width comes from trivia. |
| Builders and edits | Preserve `Default`, checkpoints, green construction, range-based splicing, and immutable path replacement. Validate a complete replacement before exposing it. | Build and edit a valid tree, compare the untouched siblings, and exercise stale checkpoints, invalid ranges, and overflow. |
| Cursors and traversal | Keep `tree_top`, optional token indices, direct iterator items, optional navigation, and root construction. Remove per-step allocation where an infallible read requires it. | Walk forward and backward across nested nodes, trivia, and boundaries. Check the root, detached subtree, missing child, and traversal order. |
| AST pointers | Keep `SyntaxNodePtr` copyable and location-based. Keep structural content verification explicit wherever an operation promises it. | Resolve a copied pointer in an independently constructed equivalent tree. Distinguish wrong kind, wrong range, a non-root input, and changed text at a matching location. |

Repeat the consumer check after each affected public boundary. Keep unsafe code out of the finished implementation. Preserve complete typed failures for operations that can fail. A failed lookup must never select a substitute node, and a failed edit must never yield a successful partial tree.

## Resolve incompatible contracts before shipping

Upstream `SyntaxNodePtr::to_node` panics when resolution fails. `GreenNodeBuilder::finish` also requires a completed root. A builder with no root has no valid node to return. Eliminate avoidable failures by construction and follow the addendum below for the remaining upstream contracts. Keep downstream Rust Analyzer sources untouched.

The distributed Strict API also has callers that propagate errors from `SyntaxNode::new_root`, builder operations, and iterator steps. Establish the migration needed by each such caller and test it against the new implementation before release. Protect the transactional editor and its failure atomicity when integrating compatible capabilities. Any API retirement or consumer migration requires a separate decision.

## Acceptance and distribution

Run `just fmt`, `just check`, `just lint`, `just test-all`, and `just doc` across the product and runner, then evaluate coverage and code quality on the changed implementation. Check deep-tree behavior, layout, allocation costs, and sharing against the source baseline. Resolve every relevant diagnostic and inspect each command's exit status.

Require a successful consumer check with this checkout selected, followed by an integrated build with the intended consumer graph. Compare the candidate's API with the published Strict line and its version with incoming Cargo requirements. A breaking `0.19` release falls outside a `0.18` requirement. Decide release identity and consumer eligibility before publication. Preserve distinct evidence for local compatibility, registry availability, and independent consumer resolution.

## Addendum — two public contracts backed by a single implementation

Provide a Strict-adhering API while retaining backward compatibility with upstream's public API. An upstream API that promises to panic on invalid input cannot simultaneously guarantee panic freedom on that same input. Isolate that conflict to the upstream-facing API and make the Strict API fallible wherever failure is meaningful.

### Proposed architecture

Organize Rowan around three responsibilities.

```text
                  Upstream-compatible API
                  rowan::{...}
                  Existing signatures
                  Existing public types
                  Existing behavior
                           │
                           ▼
              ┌─────────────────────────┐
              │  Shared implementation  │
              │                         │
              │  Safe ownership         │
              │  Checked construction   │
              │  Validated operations   │
              │  Structural sharing     │
              │  Typed failures         │
              │  Transactional editing  │
              └─────────────────────────┘
                           ▲
                           │
                     Strict API
                     rowan::strict::{...}
                     Fallible operations
                     Panic-free contracts
                     Explicit validation
```

The `rowan::strict` namespace is a first-class public API for Strict consumers. Its organization depends on which operations genuinely require different types.

Both surfaces share the same green-tree representation, reference-counted allocations, token and trivia storage, structural hashing and equality, node cache, cursor implementation, range validation, builder state machine, transactional editing machinery, and typed error model. There is one implementation of each fundamental operation. The public contracts determine how callers supply inputs and receive outcomes.

Preserve `GreenNodeData`, `GreenTokenData`, `GreenNode`, `GreenToken`, `SyntaxNodePtr`, and the other established upstream abstractions.

### Assessment of all seven lint categories

The initial 46 reports include repeated diagnostics across compilation targets. The first three categories concern what an operation must do when it cannot succeed. The final four concern how an API is expressed.

| Lint | Reports | Strict implementation | Upstream compatibility |
| --- | ---: | --- | --- |
| `clippy::panic` | 28 | Return typed `Result` or `Option` from the operation that owns validation. | Preserve the existing return type and specified failure behavior. |
| `clippy::disallowed_macros` | 8 | Replace assertions with explicit validation or eliminate invalid states through representation. | Preserve upstream preconditions and associated behavior. |
| `clippy::unwrap_used` | 2 | Propagate the actual failure through a typed outcome. | Preserve the existing signature. |
| `clippy::wrong_self_convention` | 2 | Use an appropriately named operation such as `resolve`, with the correct receiver. | Preserve `SyntaxNodePtr::to_node(&self, ...)`. |
| `clippy::same_name_method` | 2 | Expose an unambiguous operation such as `map_tokens`. | Preserve `TokenAtOffset::map` and its `Iterator` implementation. |
| `clippy::trivially_copy_pass_by_ref` | 2 | Pass the small, copyable borrowed element by value. | Preserve the existing borrowed receiver. |
| `clippy::needless_pass_by_value` | 2 | Borrow the range when the operation only inspects it. | Preserve `SyntaxText::slice(range)`. |

After implementing the shared operations and Strict API, apply the authorized lint allowances only to the remaining irreducible upstream-facing sites. Each allowance names its lint and explains the public contract that requires it. Keep the shared implementation, Strict operations, and tests panic-free. Preserve the workspace lint catalog and the prohibition on unsafe code. An error must never produce a fabricated result, an unnoticed partial edit, or a silent fallback.

### Concrete implementation examples

#### GreenNodeBuilder::finish

The upstream contract is `pub fn finish(self) -> GreenNode`. The checked operation is `pub fn try_finish(self) -> Result<GreenNode, BuildError>`. A dedicated Strict builder can expose `pub fn finish(self) -> Result<GreenNode, BuildError>`. Both use the same underlying builder state and completion machinery.

| Scenario | Upstream contract | Strict contract |
| --- | --- | --- |
| One completed root, all frames closed | Return the root. | `Ok(root)` |
| No completed root | Panic. | `Err(BuildError::InvalidRootArity { count: 0 })` |
| Multiple completed roots | Panic. | `Err(BuildError::InvalidRootArity { count })` |
| Root is a token | Panic. | `Err(BuildError::RootMustBeNode)` |
| Unclosed frames | Preserve upstream's existing completion semantics. | `Err(BuildError::UnclosedNodes { count })` |

Upstream's `finish` checks the completed children without explicitly checking whether every parent frame has been closed. The Strict implementation validates that additional invariant first. Share root extraction while applying the respective validation requirements.

#### SyntaxNodePtr

Preserve a compact, copyable source location with a typed kind and an absolute range. Upstream retains `to_node(&self, root)` and `try_to_node(&self, root)`. The Strict operation `resolve(self, root)` returns `Result<Option<SyntaxNode<L>>, ResolveError>` and distinguishes an invalid root from an absent node.

Callers requiring structural verification can use `resolve_equivalent(&self, root, expected: &GreenNodeData)`. A same-width identifier rename can preserve location while changing structural content. Keep the expected subtree with the caller so the location remains copyable.

#### AstNode::clone_subtree

Upstream calls `Self::cast(self.syntax().clone_subtree()).unwrap()`. The Strict operation `try_clone_subtree(&self) -> Result<Self, AstError>` reports cursor allocation failure or a consumer-defined AST wrapper rejecting its own cloned syntax kind. Rowan cannot prove that every external implementation of `cast` accepts the syntax node returned by that implementation's `syntax` method.

#### TokenAtOffset::map

The inherent operation maps `TokenAtOffset::Between(left, right)` to another `TokenAtOffset` containing the transformed left and right values. Standard `Iterator::map` produces a lazy iterator adapter. Both are useful. Provide `map_tokens` for the boundary-preserving transformation and retain both upstream operations.

#### GreenElementRef::kind

Upstream uses `kind(&self)`. The Strict convention favors a by-value operation on a small, copyable enum of borrowed references. Ordinary method calls generally work with either receiver, but changing it can break `GreenElementRef::kind(&element)` and function pointers. Preserve the upstream receiver and provide by-value access through the Strict surface.

#### SyntaxText::slice

Upstream declares `slice<R: SyntaxTextRange>(&self, range: R) -> SyntaxText`. The checked operation `try_slice<R: SyntaxTextRange + ?Sized>(&self, range: &R) -> Result<SyntaxText, RangeError>` validates reversed ranges, out-of-bounds ranges, offset arithmetic overflow, invalid UTF-8 character boundaries, and nested view-relative offsets. Preserve the timing of observable upstream failures when a byte range splits a code point.

### Additive methods and genuinely different types

Apply these strategies in order.

1. **Preserve the existing type and implement the operation safely.** Eliminate failures structurally wherever possible. Green node and token ownership, borrowed access, structural sharing, cursor identity, iterative traversal and destruction, cached offsets and lengths, and copyable syntax pointers should have one shared implementation and one public type.
2. **Add a checked operation to an existing type.** Use this when both contracts can coexist naturally.
3. **Introduce a distinct Strict type when the contract requires it.** Use this when the APIs require incompatible signatures, different state invariants, or different iterator item types.

| Upstream operation | Checked operation |
| --- | --- |
| `GreenNode::new` | `GreenNode::try_new` |
| `GreenToken::with_trivia` | `GreenToken::try_with_trivia` |
| `GreenNodeData::splice_children` | `GreenNodeData::try_splice_children` |
| `SyntaxNode::new_root` | `SyntaxNode::try_new_root` |
| `SyntaxNode::replace_with` | `SyntaxNode::try_replace_with` |
| `SyntaxNode::token_at_offset` | `SyntaxNode::try_token_at_offset` |
| `SyntaxNode::covering_element` | `SyntaxNode::try_covering_element` |
| `SyntaxText::slice` | `SyntaxText::try_slice` |
| `AstNode::clone_subtree` | `AstNode::try_clone_subtree` |

The strongest candidates for distinct contracts are a Strict builder enforcing checkpoint ownership and frame validity, cursor iterators that can report allocation and traversal failures, source pointers that need to own structural evidence, and text views that guarantee validated boundaries.

A Strict builder can expose familiar method names with Strict return types.

```rust
use rowan::strict::GreenNodeBuilder;

let mut builder = GreenNodeBuilder::new()?;
builder.start_node(ROOT)?;
builder.token(IDENT, "example")?;
builder.finish_node()?;
let green = builder.finish()?;
```

An upstream consumer can continue using the established builder.

```rust
use rowan::GreenNodeBuilder;

let mut builder = GreenNodeBuilder::new();
builder.start_node(ROOT);
builder.token(IDENT, "example");
builder.finish_node();
let green = builder.finish();
```

Both produce the same underlying `GreenNode` representation.

### Rust Analyzer and Taplo

| Consumer | Intended behavior |
| --- | --- |
| Rust Analyzer | Compile unchanged against the upstream-compatible Rowan API. |
| Strict Taplo | Use Strict construction, traversal, and editing contracts. |
| Other unmodified upstream consumers | Continue using the established Rowan API. |
| New Strict consumers | Use checked operations and Strict types where fallibility is required. |

Taplo consumes fallible iterator items, while upstream Rowan returns syntax nodes and tokens directly. Preserve real failure reporting wherever it remains meaningful. Confirm each caller's error handling and item types before assuming an import change is sufficient. Keep one Rowan implementation without a Rust Analyzer port, consumer-specific version pins, or two incompatible releases in the same graph.

### Rust and Cargo constraints

Rust [rejects duplicate inherent method definitions](https://doc.rust-lang.org/error_codes/E0592.html). Different names or distinct receiver types are required. An extension trait alone cannot reliably change the operation existing callers obtain through [ordinary method syntax](https://doc.rust-lang.org/reference/expressions/method-call-expr.html).

Cargo normally [unifies features](https://doc.rust-lang.org/cargo/reference/features.html#feature-unification) requested by multiple consumers of the same dependency. A feature that changes existing return types could change the API visible to Rust Analyzer when Taplo enables it. Make both contracts available in the same build.

### Remediation sequence

1. **Preserve the upstream public surface.** Inventory public types, signatures, trait implementations, method receivers, feature names, and behavior against `upstream/master`. Preserve the Rust Analyzer regression suite.
2. **Complete the shared Strict implementation.** Eliminate unnecessary failure paths, validate construction and traversal at their owners, and preserve typed outcomes without discarding information.
3. **Establish the native Strict API.** Use additive checked methods wherever possible. Introduce dedicated Strict types only when incompatible contracts genuinely require them.
4. **Classify every remaining upstream-facing lint individually.** Eliminate what can be removed without altering compatibility, then apply the authorized item-local allowances for the remaining contracts.
5. **Reconcile the consumer graph.** Keep Rust Analyzer unchanged. Migrate Strict Taplo to the native Strict surface once that repository is authorized for modification.
6. **Verify both contracts independently and together.** Exercise upstream callers, checked callers, invalid inputs, allocation failures, transactional behavior, structural sharing, and mixed dependency resolution. Run the repository's canonical verification workflows.
7. **Prepare distribution through the new Cargo registries.** Reconcile registry destinations, package identities, compatible dependency requirements, and publication order. Leave the legacy registry intact.
