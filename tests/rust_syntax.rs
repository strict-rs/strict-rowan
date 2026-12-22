//! Use the published Rust syntax consumer to exercise Rowan through its public types.

#[cfg(test)]
mod tests {
  use ra_ap_syntax::AstNode as _;
  use ra_ap_syntax::Edition;
  use ra_ap_syntax::RustLanguage;
  use ra_ap_syntax::SourceFile;
  use ra_ap_syntax::ast;
  use ra_ap_syntax::ast::HasName as _;
  use ra_ap_syntax::syntax_editor::SyntaxEditor;
  use rowan::EditError;
  use rowan::EditorElementId;
  use rowan::ResolveError;
  use rowan::SyntaxNode;
  use rowan::TextRange;
  use rowan::ast::SyntaxNodePtr;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  /// Resolution can either locate a node or reject the supplied root.
  type Resolution = Option<SyntaxNode<RustLanguage>>;
  /// A structural lookup distinguishes an absent field from the wrong root.
  type Checked = Result<Resolution, ResolveError>;

  /// Failures retain the native syntax and diagnostics across the consumer boundary.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// A checked parser event failed.
    #[error(transparent)]
    Builder(#[from] rowan::BuildError),
    /// An expected identifier was missing.
    #[error(transparent)]
    Identifier(#[from] OptionFailure<ra_ap_syntax::SyntaxToken>),
    /// Checked and direct traversal disagreed on the parsed syntax.
    #[error(transparent)]
    Tree(#[from] PredicateFailure<SyntaxNode<RustLanguage>>),
    /// A splice detached a different list of elements.
    #[error(transparent)]
    Detached(#[from] ComparisonFailure<Vec<EditorElementId>, Vec<EditorElementId>>),
    /// A transactional edit or lookup failed.
    #[error(transparent)]
    Edit(#[from] EditError),
    /// A checked root allocation failed.
    #[error(transparent)]
    Cursor(#[from] rowan::CursorError),
    /// The parsed struct is missing its field.
    #[error(transparent)]
    Field(#[from] OptionFailure<ast::RecordField>),
    /// The parsed field is missing its name.
    #[error(transparent)]
    Name(#[from] OptionFailure<ast::Name>),
    /// The field's source span changed.
    #[error(transparent)]
    Range(#[from] ComparisonFailure<TextRange, TextRange>),
    /// The pointer selected an unexpected field.
    #[error(transparent)]
    Pointer(#[from] ComparisonFailure<Resolution, Resolution>),
    /// Structural validation accepted a changed subtree or rejected an equivalent one.
    #[error(transparent)]
    Equivalent(#[from] ComparisonFailure<Checked, Checked>),
    /// The lossless edit changed the wrong text.
    #[error(transparent)]
    Text(#[from] ComparisonFailure<String, String>),
    /// The parser accepted malformed syntax or rejected a valid edit.
    #[error(transparent)]
    Diagnostics(#[from] PredicateFailure<Vec<ra_ap_syntax::SyntaxError>>),
  }

  #[test]
  fn checked_builder_produces_a_name_accepted_by_the_rust_ast() -> Result<(), TestError> {
    let root = SourceFile::parse("struct S { old: u32 }", Edition::CURRENT).syntax_node();
    let nodes = root.try_descendants().collect::<Result<Vec<_>, _>>()?;
    let elements = root.try_descendants_with_tokens().collect::<Result<Vec<_>, _>>()?;
    let field = ensure_some(nodes.iter().cloned().find_map(ast::RecordField::cast), "expected a field")?;
    let original = ensure_some(field.name(), "expected a name")?;
    let token = ensure_some(original.syntax().first_non_trivia_token(), "expected an identifier")?;
    let mut builder = rowan::strict::GreenNodeBuilder::new()?;
    builder.start_node(original.syntax().green().kind())?;
    builder.token(token.green().kind(), "renamed")?;
    builder.finish_node()?;
    let replacement = SyntaxNode::<RustLanguage>::try_new_root(builder.finish()?)?;
    let name = ensure_some(ast::Name::cast(replacement), "Rust Analyzer must accept a checked Rowan name")?;
    ensure_eq(name.syntax().to_string(), "renamed".to_owned(), "keep the checked spelling").map(drop)?;
    ensure_that(root, "checked traversal keeps every Rust cursor in parser order", |parsed| {
      parsed.descendants().eq(nodes.iter().cloned()) && parsed.descendants_with_tokens().eq(elements.iter().cloned())
    })
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn transactional_edit_on_a_parsed_rust_tree_keeps_the_source_intact() -> Result<(), TestError> {
    let source = "struct S { old: u32 }";
    let original = SourceFile::parse(source, Edition::CURRENT).syntax_node();
    let root = SyntaxNode::<RustLanguage>::try_new_root(original.green().to_owned())?;
    let field = ensure_some(root.descendants().find_map(ast::RecordField::cast), "expected a named field")?;
    let name = ensure_some(field.name(), "expected the source name")?;
    let mut editor = rowan::SyntaxEditor::new(&root)?;
    let field_id = editor.node_id(field.syntax())?;
    let selected = EditorElementId::Node(editor.node_id(name.syntax())?);
    let position = name.syntax().index();
    let replacement = editor.import(ast::make::name("renamed").syntax().clone().into())?;
    let outcome = editor.splice_children(&field_id, position..position.saturating_add(1), [replacement])?;
    ensure_eq(outcome.into_detached(), vec![selected], "detach only the old name").map(drop)?;
    let root_id = editor.root_id();
    let edited = editor.into_syntax(&root_id)?;
    ensure_eq(
      edited.to_string(),
      "struct S { renamed: u32 }".to_owned(),
      "rebuild only the edited name",
    )
    .map(drop)?;
    ensure_eq(original.to_string(), source.to_owned(), "preserve the parser's tree")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn pointer_location_and_content_are_separate_contracts() -> Result<(), TestError> {
    let source = "struct S { old: u32 }";
    let root = SourceFile::parse(source, Edition::CURRENT).syntax_node();
    let field = ensure_some(root.descendants().find_map(ast::RecordField::cast), "expected a record field")?;
    let pointer = SyntaxNodePtr::new(field.syntax());
    let expected = field.syntax().green();
    let same = SourceFile::parse(source, Edition::CURRENT).syntax_node();
    let equivalent = ensure_some(same.descendants().find_map(ast::RecordField::cast), "expected the same field")?;
    ensure_eq(
      pointer.resolve_equivalent(&same, expected),
      Ok(Some(equivalent.syntax().clone())),
      "independent parse matches structurally",
    )
    .map(drop)?;
    let changed = SourceFile::parse("struct S { new: u32 }", Edition::CURRENT).syntax_node();
    let renamed = ensure_some(changed.descendants().find_map(ast::RecordField::cast), "expected the renamed field")?;
    ensure_eq(
      pointer.try_to_node(&changed),
      Some(renamed.syntax().clone()),
      "same-width rename preserves location",
    )
    .map(drop)?;
    ensure_eq(
      pointer.resolve_equivalent(&changed, expected),
      Ok(None),
      "different spelling changes contents",
    )
    .map(drop)?;
    ensure_eq(
      pointer.resolve_equivalent(field.syntax(), expected),
      Err(ResolveError::RootHasParent),
      "require a root for absolute coordinates",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn copied_pointer_and_field_edit_preserve_the_source() -> Result<(), TestError> {
    let source = "struct S { /* a */ old: u32, }\n";
    let expected = "struct S { /* a */ new_name: u32, }\n";
    let parsed = SourceFile::parse(source, Edition::CURRENT);
    let root: SyntaxNode<RustLanguage> = parsed.syntax_node();
    let field = ensure_some(root.descendants().find_map(ast::RecordField::cast), "expected a record field")?;
    let name = ensure_some(field.name(), "expected a named field")?;
    let range = name.syntax().text_range();
    ensure_eq(
      range,
      TextRange::new(19.into(), 22.into()),
      "exclude field trivia from the identifier",
    )
    .map(drop)?;
    let pointer: SyntaxNodePtr<RustLanguage> = ra_ap_syntax::SyntaxNodePtr::new(field.syntax());
    let copy = pointer;
    ensure_eq(copy.try_to_node(&root), Some(field.syntax().clone()), "resolve the copied pointer").map(drop)?;
    let (editor, _) = SyntaxEditor::new(root);
    editor.replace(name.syntax(), ast::make::name("new_name").syntax());
    let edit = editor.finish();
    ensure_eq(edit.old_root().to_string(), source.to_owned(), "keep the original tree intact").map(drop)?;
    ensure_eq(edit.new_root().to_string(), expected.to_owned(), "change only the identifier").map(drop)?;
    let reparsed = parsed.reparse(range, "new_name", Edition::CURRENT);
    ensure_that(reparsed.errors(), "reparse the renamed field", Vec::is_empty).map(drop)?;
    ensure_eq(
      reparsed.syntax_node().to_string(),
      expected.to_owned(),
      "preserve trivia while reparsing",
    )
    .map(drop)?;
    let malformed = SourceFile::parse("struct S {", Edition::CURRENT);
    ensure_that(malformed.errors(), "report the missing closing brace", |errors| !errors.is_empty()).map(drop)?;
    ensure_eq(
      pointer.try_to_node(&malformed.syntax_node()),
      None,
      "a missing field cannot resolve",
    )
    .map(drop)
    .map_err(TestError::from)
  }
}
