# Migrating to Rowan 0.17

Rowan 0.17 replaces its locally unsafe green-tree allocation and mutable red-cursor machinery with safe immutable shared handles, fallible construction and query contracts, and an exclusively borrowed transactional editor. This is an intentional breaking release: there are no compatibility aliases, deprecated panic wrappers, or parallel legacy APIs.

## API replacements

| Rowan 0.16 or earlier | Rowan 0.17 |
|---|---|
| `&GreenNodeData` | `&GreenNode` |
| `&GreenTokenData` | `&GreenToken` |
| `SyntaxNode::green() -> Cow<GreenNodeData>` | `SyntaxNode::green() -> &GreenNode` |
| Infallible `GreenNode::new` and `GreenToken::new` | Propagate `Result<_, GreenError>` |
| Infallible builder mutation | Propagate `BuildError` with `?` |
| `start_node_at(checkpoint, kind)` | `start_node_at(&checkpoint, kind)` |
| `new_root_mut`, `clone_for_update`, red `detach`, and red `splice_children` | Construct `SyntaxEditor`, edit by stable IDs, then call `into_syntax` |
| Panicking query preconditions | Handle `RangeError` |
| `SyntaxNode::new_root(green) -> SyntaxNode` and infallible `clone_subtree` | `Result<SyntaxNode, CursorError>` |
| Child, sibling, and token navigation returning `Option<T>` | `Result<Option<T>, CursorError>` |
| Child, sibling, descendant, and preorder iterators yielding `T` | Yield `Result<T, CursorError>` |
| `ast::support::child` and `ast::support::token` returning `Option<T>` | `Result<Option<T>, CursorError>` |
| `TokenAtOffset::map` | `TokenAtOffset::map_tokens`. `map` now calls `Iterator::map`. |
| `String::from(text)` and `text.into()` for a `SyntaxText` | `String::try_from(text)` |
| `SyntaxNodePtr::to_node` and `SyntaxNodePtr::try_to_node` | `SyntaxNodePtr::resolve` |
| `AstPtr::to_node` and `AstPtr::try_to_node` | `AstPtr::resolve` |
| Infallible `AstNode::clone_subtree` | `Result<Self, AstError>` |
| Public raw `to_next_sibling*` | No public replacement; use ordinary borrowed navigation. Consuming allocation reuse is now private. |

## Green construction

Green nodes and tokens are still immutable and structurally shared. Their constructors now validate text-coordinate limits and return every allocation failure as a `GreenError`. `AllocationFailed` reports a node or token allocation. `StorageReservationFailed` and `CacheReservationFailed` keep the original reservation error:

```rust
use rowan::{GreenElement, GreenNode, GreenToken, SyntaxKind};

# fn build() -> Result<GreenNode, rowan::GreenError> {
let identifier = GreenToken::new(SyntaxKind(1), "name")?;
let root = GreenNode::new(SyntaxKind(0), [GreenElement::from(identifier)])?;
# Ok(root)
# }
```

Each node stores the number of elements below it. `GreenError::ElementCountOverflow` rejects a node whose count is not representable. Only a tree that reuses the same subtree many times over can reach that count.

`GreenNode::children` now yields `GreenElementRef<'_>`, whose node/token values are borrowed `&GreenNode` and `&GreenToken` handles. Call `GreenElementRef::to_owned` when an owned shared handle is required.

## Comparing, hashing, printing and dropping

`==`, `Hash`, `Display` and the indented `{:#?}` output of a tree allocate nothing, so they cannot fail. Each green node stores its hash and its element count, which makes a node 16 bytes larger on a 64-bit target. Hashing a `GreenNode`, a `SyntaxNodePtr` or an `AstPtr` reads the stored hash. Comparing two trees is slower below 64 levels of nesting.

Dropping the last handle to a tree frees it without recursion, so the depth of a tree no longer limits whether it can be dropped.

## Builder failures and checkpoints

`GreenNodeBuilder::new`, `with_cache`, `token`, `start_node`, `finish_node`, `start_node_at`, and `finish` return `Result`. `GreenNodeBuilder` no longer implements `Default`, because creating a builder allocates and can fail. A rejected operation leaves the reusable builder state unchanged. Checkpoints are reusable opaque values, but are no longer `Copy`; pass them by reference:

```rust
use rowan::{GreenNodeBuilder, SyntaxKind};

# fn build() -> Result<rowan::GreenNode, rowan::BuildError> {
let mut builder = GreenNodeBuilder::new()?;
builder.start_node(SyntaxKind(0))?;
let checkpoint = builder.checkpoint();
builder.token(SyntaxKind(1), "value")?;
builder.start_node_at(&checkpoint, SyntaxKind(2))?;
builder.finish_node()?;
builder.finish_node()?;
builder.finish()
# }
```

Handle `BuildError` as a protocol or construction failure. Parser diagnostics such as an unmatched delimiter remain successful parser outcomes in the parser's own diagnostic collection.

## Navigation

Each step to another node or token allocates a cursor. `CursorError::AllocationFailed` reports a failed allocation. `CursorError::OffsetOverflow` reports a child whose absolute range is not representable; a tree built through Rowan's constructors never has one. `Ok(None)` means that there is no such element. `parent` and `ancestors` allocate nothing and stay infallible. A cursor stores its range when it is created, so `text_range` only reads it.

```rust
use rowan::{CursorError, Language, SyntaxNode};

# fn visit<L: Language>(root: &SyntaxNode<L>) -> Result<(), CursorError> {
if let Some(first) = root.first_child()? {
  let _kind = first.kind();
}
for child in root.children() {
  let _range = child?.text_range();
}
# Ok(())
# }
```

An iterator yields a failed step once and then ends.

## Immutable queries and text

Cursor offsets are absolute, while `SyntaxText` offsets are relative to the selected text view. Cursor range queries now return `RangeError`. `SyntaxText::slice`, `char_at`, `contains_char`, `find_char`, and chunk visitors validate range and UTF-8 boundaries rather than panicking.

`SyntaxText` reads its text from the green tree by offset. It creates no cursors, so no text operation can fail for lack of memory. A chunk visitor receives only chunks that hold at least one byte of the view.

Copying a `SyntaxText` into a `String` can fail to reserve storage. `String::try_from(text)` returns that failure as `ChunkError::Callback` with the standard library's `TryReserveError`.

Chunk callbacks distinguish Rowan validation from caller failure:

```rust
# use rowan::{ChunkError, SyntaxText};
# fn visit(text: &SyntaxText) -> Result<(), ChunkError<std::convert::Infallible>> {
text.try_for_each_chunk(|chunk| {
  let _byte_len = chunk.len();
  Ok::<(), std::convert::Infallible>(())
})
# }
```

Preorder `skip_subtree` also returns `TraversalError`. A skip is valid only immediately after the iterator yields `WalkEvent::Enter(Node(_))`.

## Transactional editing

Mutable red cursors have been removed. `SyntaxEditor` materializes one source subtree into an editor-owned arena and addresses elements with stable, opaque IDs. IDs remain valid across detach, move, and reinsertion operations, but an ID from one editor is rejected by another. `EditError::ForeignId` carries the rejected ID. `EditError::InconsistentRecord` names an arena slot whose record is missing or has the wrong contents; it reports a defect in the editor, not a caller mistake. `SyntaxEditor::new` returns an `EditError` when the source cannot be loaded.

```rust
use rowan::{Language, SyntaxEditor, SyntaxNode};

# fn remove_first_child<L: Language>(root: &SyntaxNode<L>) -> Result<SyntaxNode<L>, rowan::EditError> {
let mut editor = SyntaxEditor::new(root)?;
let root_id = editor.root_id();
if let Some(first) = editor.children(&root_id)?.first().cloned() {
  let _detached = editor.detach(&first)?;
}
editor.into_syntax(&root_id)
# }
```

`splice_children` validates ownership, ranges, duplicate insertions, cycles, text lengths, offsets, and all derived metadata before committing. Every error leaves the editor unchanged. Removed elements are returned by `SpliceOutcome`; moved insertion elements are not reported as detached because they remain connected at the destination.

`into_syntax` accepts only a detached node component. It reuses unchanged green allocations and rebuilds only dirty ancestor paths. The immutable source passed to `SyntaxEditor::new` is never modified.

## AST pointers

Use `SyntaxNodePtr::resolve` or `AstPtr::resolve` and handle `ResolveError::RootHasParent` when the supplied cursor is not a root. A missing, wrong-kind, or non-equivalent tree location returns `Ok(None)`. `AstNode::clone_subtree` now reports a faulty wrapper whose `cast` rejects its own cloned syntax as `AstError::CloneCastRejected`.
