//! Transactional, exclusively borrowed syntax-tree editing.

use std::collections::HashMap;
use std::fmt;
use std::hash::Hash;
use std::hash::Hasher;
use std::iter;
use std::ops::Range;

use thiserror::Error;

use self::storage::try_collect;
use self::storage::try_extend;
use self::storage::try_push;
use crate::GreenElement;
use crate::GreenElementRef;
use crate::GreenError;
use crate::GreenNode;
use crate::GreenToken;
use crate::NodeOrToken;
use crate::SyntaxKind;
use crate::TextRange;
use crate::TextSize;
use crate::checked_text_add;
use crate::cursor::CursorError;
use crate::cursor::SyntaxElement;
use crate::cursor::SyntaxNode;
use crate::cursor::SyntaxToken;
use crate::strict::Identity;

mod storage;

/// Define one stable editor ID variant with the shared ownership and slot contract.
macro_rules! define_editor_id {
  ($(#[$metadata:meta])* $name:ident) => {
    $(#[$metadata])*
    #[derive(Clone, Debug, PartialEq, Eq, Hash)]
    pub struct $name {
      /// Editor that owns this ID.
      owner: Identity,
      /// Monotonic arena slot; slots are never reused.
      slot: usize,
    }
  };
}

define_editor_id!(
  /// Stable opaque ID for a node inside one editor.
  EditorNodeId
);
define_editor_id!(
  /// Stable opaque ID for a token inside one editor.
  EditorTokenId
);

/// Stable opaque ID for either editor element variant.
pub type EditorElementId = NodeOrToken<EditorNodeId, EditorTokenId>;

/// Elements detached from the target range by a successful splice.
#[derive(Debug)]
pub struct SpliceOutcome {
  /// Stable IDs of detached component roots in original target order.
  detached: Vec<EditorElementId>,
}

impl SpliceOutcome {
  /// Borrow the detached component IDs.
  #[must_use]
  pub fn detached(&self) -> &[EditorElementId] {
    &self.detached
  }

  /// Consume the outcome and return its detached component IDs.
  #[must_use]
  pub fn into_detached(self) -> Vec<EditorElementId> {
    self.detached
  }
}

/// A rejected editor lookup or transactional edit.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum EditError {
  /// Green-tree validation or allocation failed.
  #[error(transparent)]
  Green(#[from] GreenError),
  /// The cursor for the finished tree could not be created.
  #[error(transparent)]
  Cursor(#[from] CursorError),
  /// An ID belongs to another editor or does not name the requested variant.
  #[error("editor ID {id:?} is foreign")]
  ForeignId {
    /// Rejected ID.
    id: EditorElementId,
  },
  /// An internal editor record is missing or has the wrong contents.
  #[error("editor record {slot} is missing or inconsistent")]
  InconsistentRecord {
    /// Arena slot of the record.
    slot: usize,
  },
  /// A source cursor is outside the original subtree supplied to this editor.
  #[error("source element does not belong to this editor's original subtree")]
  UnknownSourceElement,
  /// A target child range is reversed or out of bounds.
  #[error("child range {start}..{end} is invalid for {child_count} children")]
  InvalidChildRange {
    /// Inclusive range start.
    start:       usize,
    /// Exclusive range end.
    end:         usize,
    /// Number of target children.
    child_count: usize,
  },
  /// The same insertion ID appears more than once.
  #[error("insertion at position {duplicate_position} duplicates position {first_position}")]
  DuplicateInsertion {
    /// First insertion position.
    first_position:     usize,
    /// Repeated insertion position.
    duplicate_position: usize,
  },
  /// An edit would make a node its own ancestor.
  #[error("edit would create a syntax-tree cycle")]
  Cycle,
  /// `into_syntax` was asked to finish a node that still has a parent.
  #[error("syntax root is still attached")]
  RootStillAttached,
}

/// Mutable editor record for a node.
#[derive(Clone)]
struct EditorNodeRecord {
  /// Current parent ID.
  parent:   Option<EditorNodeId>,
  /// Current index, or `None` for a component root.
  index:    Option<usize>,
  /// Component-relative checked offset.
  offset:   TextSize,
  /// Current subtree byte length.
  text_len: TextSize,
  /// Original or most recently materialized immutable green node.
  green:    GreenNode,
  /// Current child IDs in source order.
  children: Vec<EditorElementId>,
  /// Whether this node must be rebuilt during completion.
  dirty:    bool,
}

/// Mutable editor record for a token.
#[derive(Clone)]
struct EditorTokenRecord {
  /// Current parent ID.
  parent: Option<EditorNodeId>,
  /// Current index, or `None` for a detached imported token.
  index:  Option<usize>,
  /// Component-relative checked offset.
  offset: TextSize,
  /// Immutable green token allocation.
  green:  GreenToken,
}

/// One stable editor arena record.
#[derive(Clone)]
enum EditorRecord {
  /// Node record.
  Node(EditorNodeRecord),
  /// Token record.
  Token(EditorTokenRecord),
}

impl EditorRecord {
  /// Borrow the node record.
  #[allow(
    clippy::single_call_fn,
    reason = "Node lookup, completion, and change detection all use this method."
  )]
  const fn as_node(&self) -> Option<&EditorNodeRecord> {
    match *self {
      Self::Node(ref node) => Some(node),
      Self::Token(_) => None,
    }
  }

  /// Borrow the token record.
  #[allow(
    clippy::single_call_fn,
    reason = "token_record uses this method to reject an ID that points at a node."
  )]
  const fn as_token(&self) -> Option<&EditorTokenRecord> {
    match *self {
      Self::Node(_) => None,
      Self::Token(ref token) => Some(token),
    }
  }
}

/// Node/token discriminator in a source cursor locator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SourceVariant {
  /// Node cursor.
  Node,
  /// Token cursor.
  Token,
}

/// Allocation identity plus a complete child-index path from the top cursor root.
#[derive(Clone)]
struct SourceLocator {
  /// Top immutable green root allocation.
  root:    GreenNode,
  /// Complete child-index path from `root`.
  path:    Vec<usize>,
  /// Cursor variant at the path.
  variant: SourceVariant,
}

impl SourceLocator {
  /// A complete path distinguishes repeated empty subtrees at the same offset.
  fn node(source: &SyntaxNode) -> Result<Self, GreenError> {
    let mut current = source;
    let mut path = Vec::new();
    while let Some(parent) = current.data.parent.as_ref() {
      try_push(&mut path, current.index())?;
      current = parent;
    }
    path.reverse();
    Ok(Self {
      root: current.green().to_owned(),
      path,
      variant: SourceVariant::Node,
    })
  }
}

impl PartialEq for SourceLocator {
  fn eq(&self, other: &Self) -> bool {
    self.variant == other.variant && self.path == other.path && self.root.ptr_eq(&other.root)
  }
}

impl Eq for SourceLocator {}

impl Hash for SourceLocator {
  fn hash<HasherType: Hasher>(&self, state: &mut HasherType) {
    self.root.identity().hash(state);
    self.path.hash(state);
    self.variant.hash(state);
  }
}

/// One pending iterative materialization task.
struct MaterializeTask {
  /// Green element to materialize.
  green:  GreenElement,
  /// New parent ID.
  parent: Option<EditorNodeId>,
  /// New index in the parent.
  index:  Option<usize>,
  /// Component-relative offset.
  offset: TextSize,
  /// Optional original-source locator.
  source: Option<SourceLocator>,
}

/// One materialized element with the parent and original-source locator carried by its task.
type MaterializedElement = (EditorElementId, Option<EditorNodeId>, Option<SourceLocator>);

/// Transactional mutable syntax-tree editor.
pub struct SyntaxEditor {
  /// Owner identity shared by every ID.
  owner:      Identity,
  /// Stable, append-only arena.
  records:    Vec<EditorRecord>,
  /// ID of the original source subtree root.
  root:       EditorNodeId,
  /// Original source locators used by `node_id` and `token_id`.
  source_ids: HashMap<SourceLocator, EditorElementId>,
}

impl fmt::Debug for SyntaxEditor {
  fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
    formatter
      .debug_struct("SyntaxEditor")
      .field("record_count", &self.records.len())
      .field("root", &self.root)
      .finish_non_exhaustive()
  }
}

/// Mutable metadata snapshot used to validate an edit before committing it.
#[derive(Clone)]
struct PlannedRecord {
  /// Planned parent.
  parent:   Option<EditorNodeId>,
  /// Planned child index.
  index:    Option<usize>,
  /// Planned component-relative offset.
  offset:   TextSize,
  /// Planned subtree or token length.
  text_len: TextSize,
  /// Variant-specific metadata.
  content:  PlannedContent,
}

/// Variant-specific portion of a planned arena record.
#[derive(Clone)]
enum PlannedContent {
  /// Metadata needed to validate and rebuild a node.
  Node(PlannedNode),
  /// Token marker; immutable token storage stays in the committed arena.
  Token,
}

/// Mutable node-only metadata in a transaction plan.
#[derive(Clone)]
struct PlannedNode {
  /// Planned child order.
  children: Vec<EditorElementId>,
  /// Existing or newly propagated dirty state.
  dirty:    bool,
}

impl PlannedRecord {
  /// Construct a node plan from current arena metadata.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor copies the node fields that an edit can change."
  )]
  fn for_node(node: &EditorNodeRecord) -> Result<Self, GreenError> {
    Ok(Self {
      parent:   node.parent.clone(),
      index:    node.index,
      offset:   node.offset,
      text_len: node.text_len,
      content:  PlannedContent::Node(PlannedNode {
        children: try_collect(node.children.iter().cloned())?,
        dirty:    node.dirty,
      }),
    })
  }

  /// Construct a token plan from current arena metadata.
  #[allow(
    clippy::single_call_fn,
    reason = "This constructor copies a token's position and computes its text length."
  )]
  fn for_token(token: &EditorTokenRecord) -> Self {
    Self {
      parent:   token.parent.clone(),
      index:    token.index,
      offset:   token.offset,
      text_len: token_text_len(token),
      content:  PlannedContent::Token,
    }
  }

  /// Return the planned parent.
  const fn parent(&self) -> Option<&EditorNodeId> {
    self.parent.as_ref()
  }

  /// Borrow node-only plan metadata.
  const fn node(&self) -> Option<&PlannedNode> {
    let PlannedContent::Node(ref node) = self.content else {
      return None;
    };
    Some(node)
  }

  /// Mutably borrow node-only plan metadata.
  #[allow(
    clippy::single_call_fn,
    reason = "Splicing and dirty marking use this method to change a planned node."
  )]
  const fn node_mut(&mut self) -> Option<&mut PlannedNode> {
    let PlannedContent::Node(ref mut node) = self.content else {
      return None;
    };
    Some(node)
  }

  /// Borrow a planned node's children.
  fn children(&self) -> Option<&[EditorElementId]> {
    self.node().map(|node| node.children.as_slice())
  }
}

impl SyntaxEditor {
  /// Materialize an immutable source subtree into a new editor.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::Green`] when a child offset is not representable or an allocation fails.
  #[allow(
    clippy::single_call_fn,
    reason = "This public constructor loads a syntax tree into the editor."
  )]
  pub fn new(root: &SyntaxNode) -> Result<Self, EditError> {
    let owner = Identity::try_new()?;
    let placeholder_root = EditorNodeId {
      owner: owner.clone(),
      slot:  0,
    };
    let mut editor = Self {
      owner,
      records: Vec::new(),
      root: placeholder_root,
      source_ids: HashMap::new(),
    };
    let source = SourceLocator::node(root)?;
    let root_element = editor.materialize(GreenElement::from(root.green().to_owned()), Some(source))?;
    editor.root = root_element.into_node().ok_or(EditError::InconsistentRecord {
      slot: 0
    })?;
    Ok(editor)
  }

  /// Return the original source subtree root ID.
  #[must_use]
  pub fn root_id(&self) -> EditorNodeId {
    self.root.clone()
  }

  /// Resolve an original source node to its stable editor ID.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::UnknownSourceElement`] when `source` lies outside the subtree supplied to
  /// [`SyntaxEditor::new`], or [`EditError::Green`] when an allocation fails.
  pub fn node_id(&self, source: &SyntaxNode) -> Result<EditorNodeId, EditError> {
    let locator = SourceLocator::node(source)?;
    self
      .source_ids
      .get(&locator)
      .and_then(|element| element.as_node().cloned())
      .ok_or(EditError::UnknownSourceElement)
  }

  /// Resolve an original source token to its stable editor ID.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::UnknownSourceElement`] when `source` lies outside the subtree supplied to
  /// [`SyntaxEditor::new`], or [`EditError::Green`] when an allocation fails.
  pub fn token_id(&self, source: &SyntaxToken) -> Result<EditorTokenId, EditError> {
    let index = source.index().ok_or(EditError::UnknownSourceElement)?;
    let mut locator = SourceLocator::node(source.data.containing_node())?;
    try_push(&mut locator.path, index)?;
    locator.variant = SourceVariant::Token;
    self
      .source_ids
      .get(&locator)
      .and_then(|element| element.as_token().cloned())
      .ok_or(EditError::UnknownSourceElement)
  }

  /// Import an immutable cursor subtree as a detached editor component.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::Green`] when a child offset is not representable or an allocation fails.
  /// A failed import leaves the editor unchanged.
  pub fn import(&mut self, element: SyntaxElement) -> Result<EditorElementId, EditError> {
    let green = match element {
      NodeOrToken::Node(node) => GreenElement::from(node.green().to_owned()),
      NodeOrToken::Token(token) => GreenElement::from(token.green().to_owned()),
    };
    self.materialize(green, None)
  }

  /// Import an immutable green subtree as a detached editor component.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::Green`] when a child offset is not representable or an allocation fails.
  /// A failed import leaves the editor unchanged.
  pub fn import_green(&mut self, element: GreenElement) -> Result<EditorElementId, EditError> {
    self.materialize(element, None)
  }

  /// Return an editor element's raw syntax kind.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor.
  pub fn kind(&self, element: &EditorElementId) -> Result<SyntaxKind, EditError> {
    match *element {
      NodeOrToken::Node(ref node) => Ok(self.node_record(node)?.green.kind()),
      NodeOrToken::Token(ref token) => Ok(self.token_record(token)?.green.kind()),
    }
  }

  /// Return an editor element's current parent.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor.
  pub fn parent(&self, element: &EditorElementId) -> Result<Option<EditorNodeId>, EditError> {
    match *element {
      NodeOrToken::Node(ref node) => Ok(self.node_record(node)?.parent.clone()),
      NodeOrToken::Token(ref token) => Ok(self.token_record(token)?.parent.clone()),
    }
  }

  /// Return an editor element's current index, or `None` for a component root.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor.
  pub fn index(&self, element: &EditorElementId) -> Result<Option<usize>, EditError> {
    match *element {
      NodeOrToken::Node(ref node) => Ok(self.node_record(node)?.index),
      NodeOrToken::Token(ref token) => Ok(self.token_record(token)?.index),
    }
  }

  /// Clone a node's current child IDs in source order.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor, or [`EditError::Green`]
  /// when an allocation fails.
  pub fn children(&self, node: &EditorNodeId) -> Result<Vec<EditorElementId>, EditError> {
    Ok(try_collect(self.node_record(node)?.children.iter().cloned())?)
  }

  /// Return an editor element's current UTF-8 byte length.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor.
  pub fn text_len(&self, element: &EditorElementId) -> Result<TextSize, EditError> {
    match *element {
      NodeOrToken::Node(ref node) => Ok(self.node_record(node)?.text_len),
      NodeOrToken::Token(ref token) => Ok(token_text_len(self.token_record(token)?)),
    }
  }

  /// Return an editor element's component-relative text range.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor, or a green overflow error
  /// if the stored validated range cannot be represented.
  pub fn text_range(&self, element: &EditorElementId) -> Result<TextRange, EditError> {
    let (offset, text_len) = match *element {
      NodeOrToken::Node(ref node) => {
        let record = self.node_record(node)?;
        (record.offset, record.text_len)
      }
      NodeOrToken::Token(ref token) => {
        let record = self.token_record(token)?;
        (record.offset, token_text_len(record))
      }
    };
    let end = checked_text_add(offset, text_len)?;
    Ok(TextRange::new(offset, end))
  }

  /// Borrow an editor token's exact text.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor.
  pub fn token_text(&self, token: &EditorTokenId) -> Result<&str, EditError> {
    Ok(self.token_record(token)?.green.text())
  }

  /// Detach an attached element from its parent.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an ID not owned by this editor, or propagates
  /// transactional validation failures. A rejected edit leaves the editor unchanged.
  pub fn detach(&mut self, element: &EditorElementId) -> Result<bool, EditError> {
    let Some(parent) = self.parent(element)? else {
      return Ok(false);
    };
    let index = self.index(element)?.ok_or_else(|| inconsistent_element(element))?;
    let end = index.checked_add(1).ok_or(EditError::InvalidChildRange {
      start:       index,
      end:         index,
      child_count: self.node_record(&parent)?.children.len(),
    })?;
    self.splice_children(&parent, index..end, iter::empty()).map(|_outcome| true)
  }

  /// Transactionally splice a node's original child sequence.
  ///
  /// The committed sequence is the original prefix excluding insertion IDs, followed by insertion
  /// IDs in caller order, followed by the original suffix excluding insertion IDs.
  ///
  /// # Errors
  ///
  /// Returns a typed ownership, range, duplicate, cycle, checked-length, or allocation error. Every
  /// validation and derived metadata update completes before any arena record is committed.
  pub fn splice_children(
    &mut self,
    target: &EditorNodeId,
    range: Range<usize>,
    insertions: impl IntoIterator<Item = EditorElementId>,
  ) -> Result<SpliceOutcome, EditError> {
    let target_record = self.node_record(target)?;
    let original = try_collect(target_record.children.iter().cloned())?;
    let child_count = original.len();
    if range.start > range.end || range.end > child_count {
      return Err(EditError::InvalidChildRange {
        start: range.start,
        end: range.end,
        child_count,
      });
    }
    let inserted = try_collect(insertions)?;
    for insertion in &inserted {
      self.validate_element(insertion)?;
    }
    validate_duplicates(&inserted)?;
    self.validate_cycles(target, &inserted)?;

    let mut planned = self.planned_records()?;
    let range_len = range.end.checked_sub(range.start).ok_or(EditError::InvalidChildRange {
      start: range.start,
      end: range.end,
      child_count,
    })?;
    let detached = try_collect(
      original
        .iter()
        .skip(range.start)
        .take(range_len)
        .filter(|element| !inserted.contains(element))
        .cloned(),
    )?;

    for insertion in &inserted {
      let source_parent = planned_record(&planned, insertion)?.parent().filter(|&parent| parent != target);
      if let Some(parent) = source_parent.cloned() {
        let source = planned_node_mut(&mut planned, &parent)?;
        source.retain(|child| child != insertion);
      }
    }

    let retained_prefix = original.iter().take(range.start).filter(|child| !inserted.contains(child));
    let retained_suffix = original.iter().skip(range.end).filter(|child| !inserted.contains(child));
    let final_children = try_collect(retained_prefix.chain(&inserted).chain(retained_suffix).cloned())?;
    *planned_node_mut(&mut planned, target)? = final_children;

    normalize_parent_links(&self.owner, &mut planned)?;
    recompute_lengths(&self.owner, &mut planned)?;
    recompute_offsets(&self.owner, &mut planned)?;
    mark_dirty_ancestors(&self.records, &mut planned)?;
    self.commit_planned(planned)?;

    Ok(SpliceOutcome {
      detached,
    })
  }

  /// Consume the editor and materialize one detached node component.
  ///
  /// # Errors
  ///
  /// Returns [`EditError::ForeignId`] for an invalid root, [`EditError::RootStillAttached`] for an
  /// attached node, or propagates a green reconstruction failure.
  pub fn into_syntax(self, root: &EditorNodeId) -> Result<SyntaxNode, EditError> {
    let root_record = self.node_record(root)?;
    if root_record.parent.is_some() {
      return Err(EditError::RootStillAttached);
    }
    let mut built: Vec<Option<GreenElement>> = try_collect(iter::repeat_n(None, self.records.len()))?;
    let mut stack = try_collect([(EditorElementId::Node(root.clone()), false)])?;
    while let Some((element, visited)) = stack.pop() {
      process_completion_task(&self.records, element, visited, &mut built, &mut stack)?;
    }
    let root_green = built
      .get_mut(root.slot)
      .and_then(Option::take)
      .and_then(NodeOrToken::into_node)
      .ok_or(EditError::InconsistentRecord {
        slot: root.slot
      })?;
    Ok(SyntaxNode::try_new_root(root_green)?)
  }

  /// Append a complete green component to the stable arena, or leave the arena unchanged.
  fn materialize(&mut self, root: GreenElement, source: Option<SourceLocator>) -> Result<EditorElementId, EditError> {
    let first_slot = self.records.len();
    self
      .materialize_component(root, source)
      .inspect_err(|_error| self.records.truncate(first_slot))
  }

  /// Append a green component record by record, rejecting unrepresentable child offsets.
  #[allow(
    clippy::single_call_fn,
    reason = "materialize removes the records that this function added before it failed."
  )]
  fn materialize_component(&mut self, root: GreenElement, source: Option<SourceLocator>) -> Result<EditorElementId, EditError> {
    let root_slot = self.records.len();
    let mut stack = try_collect([MaterializeTask {
      green: root,
      parent: None,
      index: None,
      offset: TextSize::default(),
      source,
    }])?;
    let mut root_id = None;
    while let Some(task) = stack.pop() {
      let slot = self.records.len();
      let (element_id, parent, element_source) = self.materialize_one(task, slot, &mut stack)?;
      match parent {
        Some(parent_id) => self.attach_materialized(&element_id, &parent_id)?,
        None => root_id = Some(element_id.clone()),
      }
      if let Some(locator) = element_source {
        self.source_ids.try_reserve(1).map_err(GreenError::from)?;
        drop(self.source_ids.insert(locator, element_id));
      }
    }
    root_id.ok_or(EditError::InconsistentRecord {
      slot: root_slot
    })
  }

  /// Materialize one task and queue its children in source order.
  fn materialize_one(
    &mut self,
    task: MaterializeTask,
    slot: usize,
    stack: &mut Vec<MaterializeTask>,
  ) -> Result<MaterializedElement, EditError> {
    let MaterializeTask {
      green,
      parent,
      index,
      offset,
      source,
    } = task;
    let element = match green {
      NodeOrToken::Node(node) => {
        let node_id = EditorNodeId {
          owner: self.owner.clone(),
          slot,
        };
        let child_tasks = materialize_child_tasks(&node, &node_id, offset, source.as_ref())?;
        let record = EditorRecord::Node(EditorNodeRecord {
          parent: parent.clone(),
          index,
          offset,
          text_len: node.text_len(),
          green: node,
          children: Vec::new(),
          dirty: false,
        });
        try_push(&mut self.records, record)?;
        try_extend(stack, child_tasks.into_iter().rev())?;
        EditorElementId::Node(node_id)
      }
      NodeOrToken::Token(token) => {
        let token_id = EditorTokenId {
          owner: self.owner.clone(),
          slot,
        };
        let record = EditorRecord::Token(EditorTokenRecord {
          parent: parent.clone(),
          index,
          offset,
          green: token,
        });
        try_push(&mut self.records, record)?;
        EditorElementId::Token(token_id)
      }
    };
    Ok((element, parent, source))
  }

  /// Append one materialized child to its already-created parent record.
  fn attach_materialized(&mut self, element: &EditorElementId, parent: &EditorNodeId) -> Result<(), EditError> {
    let Some(&mut EditorRecord::Node(ref mut parent_record)) = self.records.get_mut(parent.slot) else {
      return Err(EditError::InconsistentRecord {
        slot: parent.slot
      });
    };
    Ok(try_push(&mut parent_record.children, element.clone())?)
  }

  /// Validate and borrow a node record.
  fn node_record(&self, node: &EditorNodeId) -> Result<&EditorNodeRecord, EditError> {
    self.record(&node.owner, node.slot, EditorRecord::as_node, || NodeOrToken::Node(node.clone()))
  }

  /// Validate and borrow a token record.
  fn token_record(&self, token: &EditorTokenId) -> Result<&EditorTokenRecord, EditError> {
    self.record(&token.owner, token.slot, EditorRecord::as_token, || {
      NodeOrToken::Token(token.clone())
    })
  }

  /// Check both the owner and the variant before lending the record. Clone the ID only on failure.
  fn record<T>(
    &self,
    owner: &Identity,
    slot: usize,
    project: fn(&EditorRecord) -> Option<&T>,
    rejected: impl FnOnce() -> EditorElementId,
  ) -> Result<&T, EditError> {
    self
      .records
      .get(slot)
      .filter(|_| owner == &self.owner)
      .and_then(project)
      .ok_or_else(|| EditError::ForeignId {
        id: rejected()
      })
  }

  /// Validate an arbitrary editor element ID.
  fn validate_element(&self, element: &EditorElementId) -> Result<(), EditError> {
    match *element {
      NodeOrToken::Node(ref node) => self.node_record(node).map(|_| ()),
      NodeOrToken::Token(ref token) => self.token_record(token).map(|_| ()),
    }
  }

  /// Reject insertion of the target or one of its ancestors.
  fn validate_cycles(&self, target: &EditorNodeId, insertions: &[EditorElementId]) -> Result<(), EditError> {
    let mut ancestor = Some(target);
    while let Some(node) = ancestor {
      if insertions.iter().any(|insertion| insertion.as_node() == Some(node)) {
        return Err(EditError::Cycle);
      }
      ancestor = self.node_record(node)?.parent.as_ref();
    }
    Ok(())
  }

  /// Clone only mutable arena metadata into a pre-commit validation plan.
  fn planned_records(&self) -> Result<Vec<PlannedRecord>, GreenError> {
    let mut planned = Vec::new();
    planned.try_reserve(self.records.len())?;
    for record in &self.records {
      planned.push(match *record {
        EditorRecord::Node(ref node) => PlannedRecord::for_node(node)?,
        EditorRecord::Token(ref token) => PlannedRecord::for_token(token),
      });
    }
    Ok(planned)
  }

  /// Commit a fully validated metadata plan without further fallible work.
  fn commit_planned(&mut self, planned: Vec<PlannedRecord>) -> Result<(), EditError> {
    if planned.len() != self.records.len() {
      return Err(EditError::InconsistentRecord {
        slot: planned.len()
      });
    }
    for (slot, (record, update)) in self.records.iter_mut().zip(planned).enumerate() {
      let PlannedRecord {
        parent,
        index,
        offset,
        text_len,
        content,
      } = update;
      match (record, content) {
        (&mut EditorRecord::Node(ref mut node), PlannedContent::Node(planned_node)) => {
          node.parent = parent;
          node.index = index;
          node.offset = offset;
          node.text_len = text_len;
          node.children = planned_node.children;
          node.dirty = planned_node.dirty;
        }
        (&mut EditorRecord::Token(ref mut token), PlannedContent::Token) => {
          token.parent = parent;
          token.index = index;
          token.offset = offset;
        }
        (&mut EditorRecord::Node(_), PlannedContent::Token) | (&mut EditorRecord::Token(_), PlannedContent::Node(_)) => {
          return Err(EditError::InconsistentRecord {
            slot,
          });
        }
      }
    }
    Ok(())
  }
}

/// Report that the record behind an editor-owned element is missing or inconsistent.
const fn inconsistent_element(element: &EditorElementId) -> EditError {
  EditError::InconsistentRecord {
    slot: element_slot(element),
  }
}

/// Extend a parent's source locator to one of its children.
#[allow(
  clippy::single_call_fn,
  reason = "This function copies the parent's path and appends the child's index."
)]
fn child_locator(parent: &SourceLocator, index: usize, child: GreenElementRef<'_>) -> Result<SourceLocator, GreenError> {
  Ok(SourceLocator {
    root:    parent.root.clone(),
    path:    try_collect(parent.path.iter().copied().chain([index]))?,
    variant: match child {
      NodeOrToken::Node(_) => SourceVariant::Node,
      NodeOrToken::Token(_) => SourceVariant::Token,
    },
  })
}

/// Queue one node's children for source-order iterative arena materialization.
#[allow(
  clippy::single_call_fn,
  reason = "This function computes child offsets and reports overflow. A test calls it directly."
)]
fn materialize_child_tasks(
  green: &GreenNode,
  parent: &EditorNodeId,
  parent_offset: TextSize,
  source: Option<&SourceLocator>,
) -> Result<Vec<MaterializeTask>, EditError> {
  let children = green.children();
  let mut tasks = Vec::new();
  tasks.try_reserve(children.len()).map_err(GreenError::from)?;
  let mut offset = parent_offset;
  for (index, child) in children.enumerate() {
    tasks.push(MaterializeTask {
      green: child.to_owned(),
      parent: Some(parent.clone()),
      index: Some(index),
      offset,
      source: source.map(|locator| child_locator(locator, index, child)).transpose()?,
    });
    offset = checked_text_add(offset, child.text_len_including_trivia())?;
  }
  Ok(tasks)
}

/// Store one completed immutable element in its stable arena slot.
fn store_built(built: &mut [Option<GreenElement>], element: &EditorElementId, green: GreenElement) -> Result<(), EditError> {
  let destination = built
    .get_mut(element_slot(element))
    .ok_or_else(|| inconsistent_element(element))?;
  *destination = Some(green);
  Ok(())
}

/// Take every already-completed child for a dirty node in source order.
#[allow(
  clippy::single_call_fn,
  reason = "This function collects a node's finished children before the node is rebuilt."
)]
fn take_built_children(record: &EditorNodeRecord, built: &mut [Option<GreenElement>]) -> Result<Vec<GreenElement>, EditError> {
  let mut children = Vec::new();
  children.try_reserve(record.children.len()).map_err(GreenError::from)?;
  for child in &record.children {
    let green = built
      .get_mut(element_slot(child))
      .and_then(Option::take)
      .ok_or_else(|| inconsistent_element(child))?;
    children.push(green);
  }
  Ok(children)
}

/// Process one post-order immutable completion task.
#[allow(
  clippy::single_call_fn,
  reason = "This function handles one element in the completion loop."
)]
fn process_completion_task(
  records: &[EditorRecord],
  element: EditorElementId,
  visited: bool,
  built: &mut [Option<GreenElement>],
  stack: &mut Vec<(EditorElementId, bool)>,
) -> Result<(), EditError> {
  let record = records
    .get(element_slot(&element))
    .filter(|found| found.as_node().is_some() == element.as_node().is_some())
    .ok_or_else(|| inconsistent_element(&element))?;
  match *record {
    EditorRecord::Token(ref token) => store_built(built, &element, GreenElement::from(token.green.clone())),
    EditorRecord::Node(ref node) if !node.dirty => store_built(built, &element, GreenElement::from(node.green.clone())),
    EditorRecord::Node(ref node) if visited => {
      let children = take_built_children(node, built)?;
      let green = GreenNode::try_new(node.green.kind(), children)?;
      store_built(built, &element, GreenElement::from(green))
    }
    EditorRecord::Node(ref node) => {
      try_push(stack, (element, true))?;
      Ok(try_extend(stack, node.children.iter().rev().cloned().map(|child| (child, false)))?)
    }
  }
}

/// Return a token record's already-validated byte length.
fn token_text_len(record: &EditorTokenRecord) -> TextSize {
  record.green.text_len_including_trivia()
}

/// Return an editor element's arena slot.
const fn element_slot(element: &EditorElementId) -> usize {
  match *element {
    NodeOrToken::Node(ref node) => node.slot,
    NodeOrToken::Token(ref token) => token.slot,
  }
}

/// Construct an element ID for a planned slot and variant.
fn planned_id(owner: &Identity, slot: usize, record: &PlannedRecord) -> EditorElementId {
  match record.content {
    PlannedContent::Node(_) => EditorElementId::Node(EditorNodeId {
      owner: owner.clone(),
      slot,
    }),
    PlannedContent::Token => EditorElementId::Token(EditorTokenId {
      owner: owner.clone(),
      slot,
    }),
  }
}

/// Validate that insertion IDs are pairwise distinct.
#[allow(
  clippy::single_call_fn,
  reason = "This function checks that no ID is inserted twice."
)]
fn validate_duplicates(insertions: &[EditorElementId]) -> Result<(), EditError> {
  for (duplicate_position, insertion) in insertions.iter().enumerate() {
    if let Some(first_position) = insertions
      .iter()
      .take(duplicate_position)
      .position(|earlier| earlier == insertion)
    {
      return Err(EditError::DuplicateInsertion {
        first_position,
        duplicate_position,
      });
    }
  }
  Ok(())
}

/// Borrow the planned record for one element.
fn planned_record<'a>(planned: &'a [PlannedRecord], element: &EditorElementId) -> Result<&'a PlannedRecord, EditError> {
  planned.get(element_slot(element)).ok_or_else(|| inconsistent_element(element))
}

/// Mutably borrow a planned node's child sequence.
fn planned_node_mut<'a>(planned: &'a mut [PlannedRecord], node: &EditorNodeId) -> Result<&'a mut Vec<EditorElementId>, EditError> {
  planned
    .get_mut(node.slot)
    .and_then(PlannedRecord::node_mut)
    .map(|planned_node| &mut planned_node.children)
    .ok_or(EditError::InconsistentRecord {
      slot: node.slot
    })
}

/// Rebuild every parent and index from the planned forest's child sequences.
#[allow(
  clippy::single_call_fn,
  reason = "This function rebuilds the parent links from the planned child lists."
)]
fn normalize_parent_links(owner: &Identity, planned: &mut [PlannedRecord]) -> Result<(), EditError> {
  for record in planned.iter_mut() {
    record.parent = None;
    record.index = None;
  }
  for slot in 0..planned.len() {
    let Some(children) = planned.get(slot).and_then(PlannedRecord::children) else {
      continue;
    };
    let count = children.len();
    let parent = EditorNodeId {
      owner: owner.clone(),
      slot,
    };
    for index in 0..count {
      let child_slot = planned
        .get(slot)
        .and_then(PlannedRecord::children)
        .and_then(|sequence| sequence.get(index))
        .map(element_slot)
        .ok_or(EditError::InconsistentRecord {
          slot,
        })?;
      let child_record = planned.get_mut(child_slot).ok_or(EditError::InconsistentRecord {
        slot: child_slot
      })?;
      if child_record.parent.is_some() {
        return Err(EditError::Cycle);
      }
      child_record.parent = Some(parent.clone());
      child_record.index = Some(index);
    }
  }
  Ok(())
}

/// Recompute all node lengths bottom-up and reject cycles or overflow.
#[allow(
  clippy::single_call_fn,
  reason = "This function recomputes node lengths and rejects cycles. A test calls it with invalid plans."
)]
fn recompute_lengths(owner: &Identity, planned: &mut [PlannedRecord]) -> Result<(), EditError> {
  let roots = try_collect(
    planned
      .iter()
      .enumerate()
      .filter(|&(_, record)| record.parent().is_none() && record.children().is_some())
      .map(|(slot, record)| planned_id(owner, slot, record)),
  )?;
  let mut states = try_collect(iter::repeat_n(0_u8, planned.len()))?;
  for root in roots {
    let mut stack = try_collect([(root, false)])?;
    while let Some((element, visited)) = stack.pop() {
      process_length_task(planned, &mut states, element, visited, &mut stack)?;
    }
  }
  if planned
    .iter()
    .enumerate()
    .any(|(slot, record)| record.children().is_some() && states.get(slot).copied() != Some(2))
  {
    return Err(EditError::Cycle);
  }
  Ok(())
}

/// Sum one planned node's direct child lengths with checked text arithmetic.
#[allow(
  clippy::single_call_fn,
  reason = "This function adds up the lengths of a node's children."
)]
fn planned_children_text_len(planned: &[PlannedRecord], slot: usize) -> Result<TextSize, EditError> {
  let children = planned
    .get(slot)
    .and_then(PlannedRecord::children)
    .ok_or(EditError::InconsistentRecord {
      slot,
    })?;
  children.iter().try_fold(TextSize::default(), |text_len, child| {
    checked_text_add(text_len, planned_record(planned, child)?.text_len).map_err(EditError::from)
  })
}

/// Process one cycle-checked post-order node-length task.
#[allow(
  clippy::single_call_fn,
  reason = "This function handles one element in the length loop and detects cycles."
)]
fn process_length_task(
  planned: &mut [PlannedRecord],
  states: &mut [u8],
  element: EditorElementId,
  visited: bool,
  stack: &mut Vec<(EditorElementId, bool)>,
) -> Result<(), EditError> {
  let slot = element_slot(&element);
  let inconsistent = || EditError::InconsistentRecord {
    slot,
  };
  let state = states.get_mut(slot).ok_or_else(inconsistent)?;
  if visited {
    let text_len = planned_children_text_len(planned, slot)?;
    planned.get_mut(slot).ok_or_else(inconsistent)?.text_len = text_len;
    *state = 2;
    return Ok(());
  }

  match *state {
    1 => return Err(EditError::Cycle),
    2 => return Ok(()),
    _ => *state = 1,
  }
  let children = planned.get(slot).and_then(PlannedRecord::children).ok_or_else(inconsistent)?;
  try_push(stack, (element, true))?;
  Ok(try_extend(
    stack,
    children
      .iter()
      .rev()
      .filter(|child| child.as_node().is_some())
      .cloned()
      .map(|child| (child, false)),
  )?)
}

/// Recompute every component-relative offset top-down.
#[allow(
  clippy::single_call_fn,
  reason = "This function recomputes the offset of every element."
)]
fn recompute_offsets(owner: &Identity, planned: &mut [PlannedRecord]) -> Result<(), EditError> {
  let roots = try_collect(
    planned
      .iter()
      .enumerate()
      .filter(|&(_, record)| record.parent().is_none())
      .map(|(slot, record)| planned_id(owner, slot, record)),
  )?;
  for root in roots {
    set_planned_offset(planned, &root, TextSize::default())?;
    let mut stack = try_collect([root])?;
    while let Some(element) = stack.pop() {
      process_offset_task(planned, &element, &mut stack)?;
    }
  }
  Ok(())
}

/// Assign direct child offsets and queue child nodes for top-down traversal.
#[allow(
  clippy::single_call_fn,
  reason = "This function sets the offsets of one element's children."
)]
fn process_offset_task(
  planned: &mut [PlannedRecord],
  element: &EditorElementId,
  stack: &mut Vec<EditorElementId>,
) -> Result<(), EditError> {
  let parent = planned_record(planned, element)?;
  let parent_offset = parent.offset;
  let children = try_collect(parent.children().unwrap_or_default().iter().cloned())?;
  let mut rel_offset = TextSize::default();
  for child in &children {
    set_planned_offset(planned, child, checked_text_add(parent_offset, rel_offset)?)?;
    rel_offset = checked_text_add(rel_offset, planned_record(planned, child)?.text_len)?;
  }
  Ok(try_extend(
    stack,
    children.into_iter().rev().filter(|child| child.as_node().is_some()),
  )?)
}

/// Set a planned element's offset.
fn set_planned_offset(planned: &mut [PlannedRecord], element: &EditorElementId, new_offset: TextSize) -> Result<(), EditError> {
  let record = planned
    .get_mut(element_slot(element))
    .ok_or_else(|| inconsistent_element(element))?;
  record.offset = new_offset;
  Ok(())
}

/// Mark exactly changed parents and their current ancestors dirty.
#[allow(
  clippy::single_call_fn,
  reason = "This function marks changed nodes and their ancestors for rebuilding."
)]
fn mark_dirty_ancestors(original: &[EditorRecord], planned: &mut [PlannedRecord]) -> Result<(), EditError> {
  let changed = try_collect(
    original
      .iter()
      .zip(planned.iter())
      .enumerate()
      .filter_map(|(slot, (record, update))| (record.as_node()?.children != update.children()?).then_some(slot)),
  )?;
  for changed_slot in changed {
    let mut current = Some(changed_slot);
    while let Some(slot) = current {
      let inconsistent = || EditError::InconsistentRecord {
        slot,
      };
      let record = planned.get_mut(slot).ok_or_else(inconsistent)?;
      let parent_slot = record.parent().map(|parent| parent.slot);
      let node = record.node_mut().ok_or_else(inconsistent)?;
      node.dirty = true;
      current = parent_slot;
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  /// Native source node lookup retained on both sides of a comparison.
  type SourceNodeLookup = Result<EditorNodeId, EditError>;
  /// Ordinary source tokens have IDs while attached trivia does not.
  type SourceTokenLookup = Result<super::EditorTokenId, EditError>;
  /// Native completion result retained on both sides of a comparison.
  type CompletionResult = Result<SyntaxNode, EditError>;
  /// Native length plan result retained on both sides of a comparison.
  type LengthPlanResult = Result<(), EditError>;
  /// Native child-task count or materialization failure retained on both sides of a comparison.
  type MaterializationResult = Result<usize, EditError>;

  /// Native fixture and assertion failures for this module.
  #[derive(Debug, thiserror::Error)]
  enum TestError {
    /// Native condition assertion or fixture failure.
    #[error(transparent)]
    Condition(#[from] ConditionFailure),
    /// The syntax-tree fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// Native green assertion or fixture failure.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// Native edit assertion or fixture failure.
    #[error(transparent)]
    Edit(#[from] ResultFailure<EditError>),
    /// An impossible reservation unexpectedly succeeded.
    #[error(transparent)]
    Reservation(#[from] OptionFailure<TryReserveError>),
    /// Native element assertion or fixture failure.
    #[error(transparent)]
    Element(#[from] OptionFailure<EditorElementId>),
    /// Native node assertion or fixture failure.
    #[error(transparent)]
    Node(#[from] OptionFailure<EditorNodeId>),
    /// Native token assertion or fixture failure.
    #[error(transparent)]
    Token(#[from] OptionFailure<super::EditorTokenId>),
    /// Native source node assertion or fixture failure.
    #[error(transparent)]
    SourceNode(#[from] OptionFailure<SyntaxNode>),
    /// Native source token assertion or fixture failure.
    #[error(transparent)]
    SourceToken(#[from] OptionFailure<SyntaxToken>),
    /// Native index assertion or fixture failure.
    #[error(transparent)]
    Index(#[from] OptionFailure<usize>),
    /// Native text assertion or fixture failure.
    #[error(transparent)]
    Text(#[from] OptionFailure<String>),
    /// Native source assertion or fixture failure.
    #[error(transparent)]
    Source(#[from] ComparisonFailure<SyntaxNode, SyntaxNode>),
    /// Native node comparison assertion or fixture failure.
    #[error(transparent)]
    NodeComparison(#[from] ComparisonFailure<EditorNodeId, EditorNodeId>),
    /// Native children assertion or fixture failure.
    #[error(transparent)]
    Children(#[from] ComparisonFailure<Vec<EditorElementId>, Vec<EditorElementId>>),
    /// Native element comparison assertion or fixture failure.
    #[error(transparent)]
    ElementComparison(#[from] ComparisonFailure<EditorElementId, EditorElementId>),
    /// Native parent assertion or fixture failure.
    #[error(transparent)]
    Parent(#[from] ComparisonFailure<Option<EditorNodeId>, Option<EditorNodeId>>),
    /// Native range assertion or fixture failure.
    #[error(transparent)]
    Range(#[from] ComparisonFailure<TextRange, TextRange>),
    /// Native node lookup assertion or fixture failure.
    #[error(transparent)]
    NodeLookup(#[from] ComparisonFailure<SourceNodeLookup, SourceNodeLookup>),
    /// Source token lookup returned a different owner or failure.
    #[error(transparent)]
    TokenLookup(#[from] ComparisonFailure<SourceTokenLookup, SourceTokenLookup>),
    /// Native optional index assertion or fixture failure.
    #[error(transparent)]
    OptionalIndex(#[from] ComparisonFailure<Option<usize>, Option<usize>>),
    /// Native length assertion or fixture failure.
    #[error(transparent)]
    Length(#[from] ComparisonFailure<TextSize, TextSize>),
    /// Native text comparison assertion or fixture failure.
    #[error(transparent)]
    TextComparison(#[from] ComparisonFailure<String, String>),
    /// Native optional text assertion or fixture failure.
    #[error(transparent)]
    OptionalText(#[from] ComparisonFailure<Option<String>, Option<String>>),
    /// Native count assertion or fixture failure.
    #[error(transparent)]
    Count(#[from] ComparisonFailure<usize, usize>),
    /// Native completion assertion or fixture failure.
    #[error(transparent)]
    Completion(#[from] ComparisonFailure<CompletionResult, CompletionResult>),
    /// Native planning assertion or fixture failure.
    #[error(transparent)]
    Planning(#[from] ComparisonFailure<LengthPlanResult, LengthPlanResult>),
    /// Native materialization assertion or fixture failure.
    #[error(transparent)]
    Materialization(#[from] ComparisonFailure<MaterializationResult, MaterializationResult>),
    /// Native detached assertion or fixture failure.
    #[error(transparent)]
    Detached(#[from] PredicateFailure<Vec<EditorElementId>>),
    /// Native rejection assertion or fixture failure.
    #[error(transparent)]
    Rejection(#[from] Box<PredicateFailure<RejectionObservation>>),
    /// Complete reference-model metadata mismatch.
    #[error(transparent)]
    Model(#[from] Box<PredicateFailure<FlatModelObservation>>),
    /// Complete generated mutation outcome mismatch.
    #[error(transparent)]
    Transition(#[from] Box<PredicateFailure<EditTransition>>),
    /// Complete foreign-owner query and mutation outcomes.
    #[error(transparent)]
    Foreign(#[from] Box<PredicateFailure<ForeignObservation>>),
    /// Native green nodes assertion or fixture failure.
    #[error(transparent)]
    GreenNodes(#[from] PredicateFailure<(GreenNode, GreenNode)>),
  }

  use std::collections::HashSet;
  use std::collections::TryReserveError;
  use std::iter;
  use std::ops::Range;
  use std::vec::IntoIter;

  use proptest::collection::vec as strategy_vec;
  use proptest::strict::ensure_property;
  use proptest::test_runner::PropertyFailure;
  use strict_test_support::ComparisonFailure;
  use strict_test_support::ConditionFailure;
  use strict_test_support::OptionFailure;
  use strict_test_support::PredicateFailure;
  use strict_test_support::ResultFailure;
  use strict_test_support::ensure;
  use strict_test_support::ensure_eq;
  use strict_test_support::ensure_ne;
  use strict_test_support::ensure_ok;
  use strict_test_support::ensure_some;
  use strict_test_support::ensure_that;

  use super::EditError;
  use super::EditorElementId;
  use super::EditorNodeId;
  use super::PlannedContent;
  use super::PlannedNode;
  use super::PlannedRecord;
  use super::SyntaxEditor;
  use super::materialize_child_tasks;
  use super::recompute_lengths;
  use crate::GreenElement;
  use crate::GreenError;
  use crate::GreenNode;
  use crate::GreenNodeBuilder;
  use crate::GreenToken;
  use crate::NodeOrToken;
  use crate::SyntaxKind;
  use crate::TextRange;
  use crate::TextSize;
  use crate::checked_text_add;
  use crate::cursor::CursorError;
  use crate::cursor::SyntaxElement;
  use crate::cursor::SyntaxNode;
  use crate::cursor::SyntaxToken;
  use crate::strict::Identity;
  use crate::text_size_from_usize;

  /// Allocation or width failure while constructing the source tree.
  #[derive(Debug, thiserror::Error)]
  enum FixtureError {
    /// A source element could not be built.
    #[error(transparent)]
    Green(#[from] ResultFailure<GreenError>),
    /// A root cursor could not be allocated.
    #[error(transparent)]
    Cursor(#[from] ResultFailure<CursorError>),
  }

  /// Build a root with a checked cursor allocation.
  fn raw_root(green: GreenNode) -> Result<SyntaxNode, FixtureError> {
    ensure_ok(SyntaxNode::try_new_root(green), "the fixture cursor must allocate").map_err(FixtureError::from)
  }

  /// Build a green token fixture with the shared editor token kind.
  fn token(text: &str) -> Result<GreenToken, ResultFailure<GreenError>> {
    ensure_ok(
      GreenToken::try_with_trivia(SyntaxKind(1), text, Vec::new(), Vec::new()),
      "the editor token fixture must allocate",
    )
  }

  /// Build a green node fixture.
  fn node(kind: u16, children: impl IntoIterator<Item = GreenElement>) -> Result<GreenNode, ResultFailure<GreenError>> {
    ensure_ok(
      GreenNode::try_new(SyntaxKind(kind), children),
      "the editor node fixture must allocate",
    )
  }

  /// Build a flat token root from borrowed or owned text values.
  fn flat_root<Text>(texts: &[Text]) -> Result<SyntaxNode, FixtureError>
  where
    Text: AsRef<str>,
  {
    let mut children = Vec::with_capacity(texts.len());
    for text in texts {
      children.push(GreenElement::from(token(text.as_ref())?));
    }
    raw_root(node(0, children)?)
  }

  /// Build a root containing `left(a, b)` and `right(c)`.
  fn nested_root() -> Result<SyntaxNode, FixtureError> {
    let left = node(2, [GreenElement::from(token("a")?), GreenElement::from(token("b")?)])?;
    let right = node(3, [GreenElement::from(token("c")?)])?;
    raw_root(node(0, [GreenElement::from(left), GreenElement::from(right)])?)
  }

  /// Load a source fixture into a new editor.
  fn load(source: &SyntaxNode) -> Result<SyntaxEditor, ResultFailure<EditError>> {
    ensure_ok(SyntaxEditor::new(source), "the source fixture must load into an editor")
  }

  /// Extract a token ID from an editor element ID.
  fn token_id(element: &EditorElementId) -> Result<super::EditorTokenId, OptionFailure<super::EditorTokenId>> {
    ensure_some(element.as_token().cloned(), "the editor element must be a token ID")
  }

  /// Build one synthetic node plan for checked-arithmetic and cycle tests.
  fn planned_node(parent: Option<EditorNodeId>, children: Vec<EditorElementId>) -> PlannedRecord {
    PlannedRecord {
      parent,
      index: None,
      offset: TextSize::default(),
      text_len: TextSize::default(),
      content: PlannedContent::Node(PlannedNode {
        children,
        dirty: false,
      }),
    }
  }

  /// Build one synthetic token plan with a chosen validated length.
  fn planned_token(text_len: TextSize) -> PlannedRecord {
    PlannedRecord {
      parent: None,
      index: None,
      offset: TextSize::default(),
      text_len,
      content: PlannedContent::Token,
    }
  }

  /// Native child-order or token-text lookup retained by an element observation.
  type ObservedContent = NodeOrToken<Result<Vec<EditorElementId>, EditError>, Result<String, EditError>>;

  /// Complete typed runner failure for generated valid edit sequences.
  type ValidSequenceFailure = Box<PropertyFailure<SequenceInput, SequenceObservation, SequenceFailure>>;

  /// Complete typed runner failure for generated rejected edits.
  type InvalidSequenceFailure = Box<PropertyFailure<(Vec<String>, u8), RejectionObservation, TestError>>;

  /// Complete public metadata observed for one stable editor ID.
  #[derive(Debug, PartialEq, Eq)]
  struct ElementObservation {
    /// Exact ID queried, including editor ownership.
    id:       EditorElementId,
    /// Native kind lookup outcome.
    kind:     Result<SyntaxKind, EditError>,
    /// Native parent lookup outcome.
    parent:   Result<Option<EditorNodeId>, EditError>,
    /// Native position lookup outcome.
    index:    Result<Option<usize>, EditError>,
    /// Native byte-length lookup outcome.
    text_len: Result<TextSize, EditError>,
    /// Native range lookup outcome.
    range:    Result<TextRange, EditError>,
    /// Complete ordered child IDs or exact token text, with lookup failures intact.
    content:  ObservedContent,
  }

  /// Observe every public metadata field without projecting failures or child identities.
  fn observe(editor: &SyntaxEditor, elements: &[EditorElementId]) -> Vec<ElementObservation> {
    elements
      .iter()
      .map(|element| ElementObservation {
        id:       element.clone(),
        kind:     editor.kind(element),
        parent:   editor.parent(element),
        index:    editor.index(element),
        text_len: editor.text_len(element),
        range:    editor.text_range(element),
        content:  match *element {
          NodeOrToken::Node(ref node) => NodeOrToken::Node(editor.children(node)),
          NodeOrToken::Token(ref token) => NodeOrToken::Token(editor.token_text(token).map(str::to_owned)),
        },
      })
      .collect()
  }

  /// Native edit outcome and both complete public views around a rejected transaction.
  #[derive(Debug)]
  struct RejectionObservation {
    /// Complete operation outcome, including an unexpected successful splice.
    actual:   Result<super::SpliceOutcome, EditError>,
    /// Exact expected rejection.
    expected: EditError,
    /// Public state before the operation.
    before:   Vec<ElementObservation>,
    /// Public state after the operation.
    after:    Vec<ElementObservation>,
  }

  /// Editor fixture whose complete public view is observed around rejected transactions.
  struct RejectionFixture {
    /// Editor under test.
    editor:       SyntaxEditor,
    /// Original source node retained for locator validation.
    left_source:  SyntaxNode,
    /// Root target ID.
    root:         EditorNodeId,
    /// Left child target ID.
    left:         EditorNodeId,
    /// Root ID expressed as an insertion element.
    root_element: EditorElementId,
    /// One valid child used for duplicate attempts.
    duplicate:    EditorElementId,
    /// Stable ID set covering every affected public field.
    observed_ids: Vec<EditorElementId>,
  }

  impl RejectionFixture {
    /// Build the nested source and its complete observation set.
    #[allow(
      clippy::single_call_fn,
      reason = "This constructor builds the editor and the list of IDs that the rejection test compares."
    )]
    fn new() -> Result<Self, TestError> {
      let source = nested_root()?;
      let left_source = ensure_some(source.children().next(), "the left source node must exist")?;
      let editor = load(&source)?;
      let root = editor.root_id();
      let root_element = EditorElementId::Node(root.clone());
      let root_children = ensure_ok(editor.children(&root), "the root children must resolve")?;
      let left_element = ensure_some(root_children.first().cloned(), "the left ID must exist")?;
      let left = ensure_some(left_element.into_node(), "the editor element must be a node ID")?;
      let left_children = ensure_ok(editor.children(&left), "the left children must resolve")?;
      let duplicate = ensure_some(left_children.first().cloned(), "the duplicate insertion ID must exist")?;
      let mut observed_ids = vec![root_element.clone()];
      observed_ids.extend(root_children);
      observed_ids.extend(left_children);
      Ok(Self {
        editor,
        left_source,
        root,
        left,
        root_element,
        duplicate,
        observed_ids,
      })
    }

    /// Run one rejected operation and retain its complete before/after evidence.
    fn rejects_without_change(
      &mut self,
      expected: EditError,
      operation: impl FnOnce(&mut SyntaxEditor) -> Result<super::SpliceOutcome, EditError>,
      message: &'static str,
    ) -> Result<RejectionObservation, Box<PredicateFailure<RejectionObservation>>> {
      let before = observe(&self.editor, &self.observed_ids);
      let actual = operation(&mut self.editor);
      let after = observe(&self.editor, &self.observed_ids);
      ensure_that(
        RejectionObservation {
          actual,
          expected,
          before,
          after,
        },
        message,
        |observation| observation.actual.as_ref().err() == Some(&observation.expected) && observation.before == observation.after,
      )
      .map_err(Box::new)
    }
  }

  #[test]
  fn source_lookup_uses_complete_paths_and_imports_are_independent() -> Result<(), TestError> {
    let empty = node(4, iter::empty())?;
    let source = raw_root(node(0, [GreenElement::from(empty.clone()), GreenElement::from(empty)])?)?;
    let source_children = source.children().collect::<Vec<_>>();
    let first_source = ensure_some(source_children.first().cloned(), "the first repeated source node must exist")?;
    let second_source = ensure_some(source_children.get(1).cloned(), "the second repeated source node must exist")?;
    ensure_eq(
      first_source.clone(),
      second_source.clone(),
      "public cursor identity intentionally coincides for repeated zero-width allocations",
    )
    .map(drop)?;

    let mut editor = load(&source)?;
    let first_id = ensure_ok(editor.node_id(&first_source), "the first complete source path must resolve")?;
    let second_id = ensure_ok(editor.node_id(&second_source), "the second complete source path must resolve")?;
    ensure_ne(
      first_id.clone(),
      second_id.clone(),
      "complete child-index paths must distinguish repeated zero-width nodes",
    )
    .map(drop)?;
    let root_id = editor.root_id();
    ensure_eq(
      ensure_ok(editor.children(&root_id), "the source root children must resolve")?,
      vec![EditorElementId::Node(first_id), EditorElementId::Node(second_id)],
      "source IDs must follow source child order",
    )
    .map(drop)?;

    let imported_first = ensure_ok(
      editor.import(GreenCursorElement::from(first_source.clone())),
      "the first syntax import must succeed",
    )?;
    let imported_second = ensure_ok(
      editor.import_green(GreenElement::from(first_source.green().to_owned())),
      "the green import must succeed",
    )?;
    ensure_ne(
      imported_first.clone(),
      imported_second.clone(),
      "repeated imports must create independent stable components",
    )
    .map(drop)?;
    for imported in [&imported_first, &imported_second] {
      ensure_eq(
        ensure_ok(editor.parent(imported), "an imported parent query must resolve")?,
        None,
        "every imported component must begin detached",
      )
      .map(drop)?;
      ensure_eq(
        ensure_ok(editor.text_range(imported), "an imported range query must resolve")?,
        TextRange::empty(TextSize::from(0)),
        "every imported component root must be rebased to zero",
      )
      .map(drop)?;
    }

    let outside = flat_root(&["outside"])?;
    ensure_eq(
      editor.node_id(&outside),
      Err(EditError::UnknownSourceElement),
      "node lookup must reject a source outside the selected subtree",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// Local alias used to make raw syntax-element conversion explicit.
  type GreenCursorElement = SyntaxElement;

  #[test]
  fn detach_updates_complete_metadata_and_preserves_the_source() -> Result<(), TestError> {
    let source = flat_root(&["a", "b", "c"])?;
    let source_tokens = source
      .children_with_tokens()
      .filter_map(NodeOrToken::into_token)
      .collect::<Vec<_>>();
    let mut editor = load(&source)?;
    let root = editor.root_id();
    let children = ensure_ok(editor.children(&root), "the flat root children must resolve")?;
    let middle = ensure_some(children.get(1).cloned(), "the middle token ID must exist")?;

    ensure(
      ensure_ok(editor.detach(&middle), "the attached token must detach")?,
      "the first detach must report true",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.parent(&middle), "the detached parent query must resolve")?,
      None,
      "the detached token must become a component root",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.index(&middle), "the detached index query must resolve")?,
      None,
      "the detached token must have no parent index",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.text_range(&middle), "the detached range must resolve")?,
      TextRange::new(TextSize::from(0), TextSize::from(1)),
      "the detached token range must rebase to zero",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(
        editor.text_len(&EditorElementId::Node(root.clone())),
        "the edited root length must resolve",
      )?,
      TextSize::from(2),
      "the old parent length must shrink",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.children(&root), "the edited child order must resolve")?,
      vec![
        ensure_some(children.first().cloned(), "the first child must exist")?,
        ensure_some(children.get(2).cloned(), "the final child must exist")?,
      ],
      "the old parent must reindex its unaffected children",
    )
    .map(drop)?;
    ensure(
      !ensure_ok(editor.detach(&middle), "detaching a component root must succeed as a no-op")?,
      "a second detach must report false",
    )
    .map(drop)?;
    ensure(
      !ensure_ok(
        editor.detach(&EditorElementId::Node(root)),
        "detaching the source component root must succeed as a no-op",
      )?,
      "the source root is already detached",
    )
    .map(drop)?;
    ensure_eq(
      source.to_string(),
      "abc".to_owned(),
      "editing must never modify the immutable source",
    )
    .map(drop)?;
    ensure_eq(
      source_tokens.get(1).map(|token| token.text().to_owned()),
      Some("b".to_owned()),
      "pre-existing source cursors must remain readable",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  /// One editor, its root ID, and the original child IDs in source order.
  type FlatEditor = (SyntaxEditor, EditorNodeId, Vec<EditorElementId>);

  /// Original order and stable IDs for single-parent splice scenarios.
  fn abc_editor() -> Result<FlatEditor, TestError> {
    let source = flat_root(&["a", "b", "c"])?;
    let editor = load(&source)?;
    let root = editor.root_id();
    let original = ensure_ok(editor.children(&root), "the original child sequence must resolve")?;
    Ok((editor, root, original))
  }

  #[test]
  fn splice_reorders_within_one_parent_and_reports_the_detached_prefix() -> Result<(), TestError> {
    let (mut editor, root, original) = abc_editor()?;
    let moved = ensure_some(original.get(2).cloned(), "the c ID must exist")?;
    let outcome = ensure_ok(editor.splice_children(&root, 0..1, [moved]), "same-parent reordering must succeed")?;
    ensure_eq(
      outcome.detached().to_owned(),
      original.iter().take(1).cloned().collect::<Vec<_>>(),
      "the removed non-reinserted prefix must be reported detached",
    )
    .map(drop)?;
    let reordered = ensure_ok(editor.children(&root), "the reordered sequence must resolve")?;
    let reordered_text = reordered
      .iter()
      .map(token_id)
      .collect::<Result<Vec<_>, _>>()?
      .iter()
      .map(|token| ensure_ok(editor.token_text(token), "reordered token text must resolve"))
      .collect::<Result<Vec<_>, _>>()?
      .join("");
    ensure_eq(
      reordered_text,
      "cb".to_owned(),
      "same-parent movement must use the locked original-sequence rule",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn splice_reinserts_a_deleted_element_without_detaching_it() -> Result<(), TestError> {
    let (mut editor, root, original) = abc_editor()?;
    let reinserted = ensure_some(original.get(1).cloned(), "the b ID must exist")?;
    let outcome = ensure_ok(
      editor.splice_children(&root, 1..2, [reinserted]),
      "reinsertion from the deletion range must succeed",
    )?;
    ensure_that(
      outcome.detached().to_owned(),
      "a reinserted range element must not be reported detached",
      Vec::is_empty,
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.children(&root), "the reinserted sequence must resolve")?,
      original,
      "reinserting the sole deleted element in place must preserve exact order",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn splice_moves_across_parents_and_accepts_both_import_surfaces() -> Result<(), TestError> {
    let source = nested_root()?;
    let mut source_nodes = source.children();
    let left_source = ensure_some(source_nodes.next(), "the source left node must exist")?;
    let right_source = ensure_some(source_nodes.next(), "the source right node must exist")?;
    let mut left_tokens = left_source.children_with_tokens().filter_map(NodeOrToken::into_token);
    let _a_source = ensure_some(left_tokens.next(), "the source a token must exist")?;
    let b_source = ensure_some(left_tokens.next(), "the source b token must exist")?;

    let mut editor = load(&source)?;
    let root = editor.root_id();
    let left = ensure_ok(editor.node_id(&left_source), "the left source path must resolve")?;
    let right = ensure_ok(editor.node_id(&right_source), "the right source path must resolve")?;
    let moved = ensure_ok(editor.token_id(&b_source), "the b source path must resolve")?;
    let outcome = ensure_ok(
      editor.splice_children(&right, 1..1, [EditorElementId::Token(moved.clone())]),
      "a cross-parent move must succeed",
    )?;
    ensure_that(
      outcome.detached().to_owned(),
      "a moved insertion remains attached and must not be reported detached",
      Vec::is_empty,
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.parent(&EditorElementId::Token(moved)), "the moved parent must resolve")?,
      Some(right.clone()),
      "the moved token must adopt its target parent",
    )
    .map(drop)?;
    ensure_eq(
      ensure_ok(editor.children(&left), "the source parent children must resolve")?.len(),
      1,
      "the source parent must shrink",
    )
    .map(drop)?;

    let imported_token = ensure_ok(
      editor.import_green(GreenElement::from(token("x")?)),
      "a green token import must succeed",
    )?;
    let external = flat_root(&["y"])?;
    let external_token = ensure_some(external.first_token(), "the external syntax token must exist")?;
    let imported_syntax = ensure_ok(
      editor.import(GreenCursorElement::from(external_token)),
      "a syntax token import must succeed",
    )?;
    let _outcome = ensure_ok(
      editor.splice_children(&left, 1..1, [imported_token, imported_syntax]),
      "green and syntax imports must be insertable together",
    )?;
    let completed = ensure_ok(editor.into_syntax(&root), "the detached source root must complete")?;
    ensure_eq(
      completed.to_string(),
      "axycb".to_owned(),
      "cross-parent and imported insertions must preserve target source order",
    )
    .map(drop)?;
    ensure_eq(
      source.to_string(),
      "abc".to_owned(),
      "completion must leave the original tree unchanged",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn rejected_splices_preserve_the_complete_public_editor_view() -> Result<(), TestError> {
    let mut fixture = RejectionFixture::new()?;
    let root = fixture.root.clone();
    fixture
      .rejects_without_change(
        EditError::InvalidChildRange {
          start:       2,
          end:         1,
          child_count: 2,
        },
        |editor| {
          editor.splice_children(
            &root,
            Range {
              start: 2, end: 1
            },
            iter::empty(),
          )
        },
        "a reversed range must be rejected",
      )
      .map(drop)?;
    fixture
      .rejects_without_change(
        EditError::InvalidChildRange {
          start:       0,
          end:         3,
          child_count: 2,
        },
        |editor| editor.splice_children(&root, 0..3, iter::empty()),
        "an end beyond the child sequence must be rejected",
      )
      .map(drop)?;
    let left = fixture.left.clone();
    let duplicate = fixture.duplicate.clone();
    fixture
      .rejects_without_change(
        EditError::DuplicateInsertion {
          first_position:     0,
          duplicate_position: 1,
        },
        |editor| editor.splice_children(&left, 0..0, [duplicate.clone(), duplicate]),
        "duplicate insertion IDs must report both positions",
      )
      .map(drop)?;
    let root_element = fixture.root_element.clone();
    fixture
      .rejects_without_change(
        EditError::Cycle,
        |editor| editor.splice_children(&left, 0..0, [root_element]),
        "inserting an ancestor below its descendant must be rejected",
      )
      .map(drop)?;
    let foreign_source = flat_root(&["foreign"])?;
    let foreign_editor = load(&foreign_source)?;
    let foreign_id = ensure_some(
      ensure_ok(foreign_editor.children(&foreign_editor.root_id()), "foreign children must resolve")?
        .first()
        .cloned(),
      "the foreign token ID must exist",
    )?;
    fixture
      .rejects_without_change(
        EditError::ForeignId {
          id: foreign_id.clone()
        },
        |editor| editor.splice_children(&left, 0..0, [foreign_id]),
        "an insertion owned by another editor must be rejected with its ID",
      )
      .map(drop)?;
    let endless = fixture.duplicate.clone();
    let reservation = ensure_some(
      Vec::<EditorElementId>::new().try_reserve(usize::MAX).err(),
      "an impossible reservation must fail",
    )?;
    fixture
      .rejects_without_change(
        EditError::Green(GreenError::StorageReservationFailed(reservation)),
        |editor| editor.splice_children(&left, 0..0, iter::repeat(endless)),
        "an endless insertion list must return its reservation failure",
      )
      .map(drop)?;
    ensure_ok(
      fixture.editor.node_id(&fixture.left_source),
      "the editor must remain queryable after all rejections",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn completion_requires_a_component_root_and_reuses_unchanged_green_allocations() -> Result<(), TestError> {
    let source = nested_root()?;
    let mut source_children = source.children();
    let left_source = ensure_some(source_children.next(), "the source left node must exist")?;
    let right_source = ensure_some(source_children.next(), "the source right node must exist")?;
    let attached_editor = load(&source)?;
    let attached_left = ensure_ok(attached_editor.node_id(&left_source), "the attached left path must resolve")?;
    let non_root_completion = ensure_eq(
      attached_editor.into_syntax(&attached_left),
      Err(EditError::RootStillAttached),
      "completion must reject an attached node",
    )?;

    let mut editor = load(&source)?;
    let root = editor.root_id();
    let left = ensure_ok(editor.node_id(&left_source), "the editable left path must resolve")?;
    let replacement = ensure_ok(
      editor.import_green(GreenElement::from(token("z")?)),
      "the replacement token import must succeed",
    )?;
    let _outcome = ensure_ok(
      editor.splice_children(&left, 0..1, [replacement]),
      "the left prefix replacement must succeed",
    )?;
    let completed = ensure_ok(editor.into_syntax(&root), "the detached root must complete")?;
    ensure_eq(
      completed.to_string(),
      "zbc".to_owned(),
      "completion must materialize the committed editor state",
    )
    .map(drop)?;
    ensure_that(
      (completed.green().to_owned(), source.green().to_owned()),
      "a dirty root must receive a new green allocation",
      |pair| !pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    let completed_right = ensure_some(completed.children().nth(1), "the completed right node must exist")?;
    ensure_that(
      (completed_right.green().to_owned(), right_source.green().to_owned()),
      "an unrelated unchanged branch must retain exact green allocation identity",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(drop)?;
    ensure_eq(
      source.to_string(),
      "abc".to_owned(),
      "completion must preserve the immutable source",
    )
    .map(drop)?;

    let mut detached_editor = load(&source)?;
    let detached_left = ensure_ok(detached_editor.node_id(&left_source), "the detachable left path must resolve")?;
    ensure(
      ensure_ok(
        detached_editor.detach(&EditorElementId::Node(detached_left.clone())),
        "the attached left node must detach",
      )?,
      "detaching the left node must report true",
    )
    .map(drop)?;
    let detached = ensure_ok(
      detached_editor.into_syntax(&detached_left),
      "a detached source node must complete independently",
    )?;
    ensure_eq(
      detached.text_range(),
      TextRange::new(TextSize::from(0), TextSize::from(2)),
      "completion must rebase a detached component",
    )
    .map(drop)?;
    ensure_that(
      (detached.green().to_owned(), left_source.green().to_owned()),
      "an unchanged detached component must reuse its original green allocation",
      |pair| pair.0.ptr_eq(&pair.1),
    )
    .map(|final_check| (non_root_completion, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn trivia_moves_with_its_owner_and_never_acquires_a_child_id() -> Result<(), TestError> {
    let mut builder = GreenNodeBuilder::new();
    let leaf = SyntaxKind(1);
    let space = SyntaxKind(2);
    builder.start_node(SyntaxKind(0));
    builder.token_with_trivia(leaf, "x", [(space, " ")], [(space, "\n")]);
    builder.token(leaf, "y");
    builder.finish_node();
    let source = raw_root(builder.finish())?;
    let mut editor = load(&source)?;
    let root = editor.root_id();
    let owner = ensure_some(source.first_non_trivia_token(), "the owner occupies the first slot")?;
    let trivia = ensure_some(source.first_token(), "the source starts with trivia")?;
    let owner_id = ensure_ok(editor.token_id(&owner), "the ordinary token must have a child ID")?;
    ensure_eq(
      editor.token_id(&trivia),
      Err(EditError::UnknownSourceElement),
      "trivia has no child ID",
    )
    .map(drop)?;
    let element = EditorElementId::Token(owner_id);
    ensure_eq(
      ensure_ok(editor.text_range(&element), "the owner has a source range")?,
      TextRange::up_to(3.into()),
      "include both trivia lists",
    )
    .map(drop)?;
    let outcome = ensure_ok(
      editor.splice_children(&root, 2..2, [element.clone()]),
      "move the owner after the other leaf",
    )?;
    ensure_eq(outcome.into_detached(), Vec::new(), "the moved token stays attached").map(drop)?;
    ensure_eq(
      ensure_ok(editor.text_range(&element), "recompute the owner range")?,
      TextRange::new(1.into(), 4.into()),
      "retain the attached bytes",
    )
    .map(drop)?;
    let completed = ensure_ok(editor.into_syntax(&root), "build the edited tree")?;
    ensure_eq(completed.to_string(), "y x\n".to_owned(), "both trivia lists move with the token")
      .map(drop)
      .map_err(TestError::from)
  }

  #[test]
  fn materialization_reports_unrepresentable_child_offsets() -> Result<(), TestError> {
    let green = node(0, [GreenElement::from(token("a")?), GreenElement::from(token("b")?)])?;
    let parent = EditorNodeId {
      owner: ensure_ok(Identity::try_new(), "the editor identity must allocate")?,
      slot:  0,
    };
    ensure_eq(
      materialize_child_tasks(&green, &parent, TextSize::default(), None).map(|tasks| tasks.len()),
      Ok(2),
      "representable offsets must queue every child",
    )
    .map(drop)?;
    ensure_eq(
      materialize_child_tasks(&green, &parent, TextSize::from(u32::MAX), None).map(|tasks| tasks.len()),
      Err(EditError::Green(GreenError::TextLengthOverflow {
        accumulated: TextSize::from(u32::MAX),
        next:        TextSize::from(1),
      })),
      "an unrepresentable child offset must be reported instead of dropping the child",
    )
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn checked_length_planning_rejects_overflow_before_commit() -> Result<(), TestError> {
    let owner = ensure_ok(Identity::try_new(), "the editor identity must allocate")?;
    let first = super::EditorTokenId {
      owner: owner.clone(),
      slot:  1,
    };
    let second = super::EditorTokenId {
      owner: owner.clone(),
      slot:  2,
    };
    let mut planned = vec![
      planned_node(None, vec![EditorElementId::Token(first), EditorElementId::Token(second)]),
      planned_token(TextSize::from(u32::MAX)),
      planned_token(TextSize::from(1)),
    ];
    let overflow_plan = ensure_eq(
      recompute_lengths(&owner, &mut planned),
      Err(EditError::Green(GreenError::TextLengthOverflow {
        accumulated: TextSize::from(u32::MAX),
        next:        TextSize::from(1),
      })),
      "the production bottom-up plan must reject aggregate text overflow",
    )?;

    let first_node = EditorNodeId {
      owner: owner.clone(),
      slot:  0,
    };
    let second_node = EditorNodeId {
      owner: owner.clone(),
      slot:  1,
    };
    let mut cyclic = vec![
      planned_node(Some(second_node.clone()), vec![EditorElementId::Node(second_node)]),
      planned_node(Some(first_node.clone()), vec![EditorElementId::Node(first_node)]),
    ];
    ensure_eq(
      recompute_lengths(&owner, &mut cyclic),
      Err(EditError::Cycle),
      "the production bottom-up plan must reject a disconnected staged cycle",
    )
    .map(|final_check| (overflow_plan, final_check))
    .map(drop)
    .map_err(TestError::from)
  }

  #[test]
  fn foreign_ownership_rejects_every_lookup_without_changing_local_state() -> Result<(), TestError> {
    let source = flat_root(&["local"])?;
    let foreign_source = flat_root(&["foreign"])?;
    let mut editor = load(&source)?;
    let local_root = editor.root_id();
    let before = ensure_ok(editor.children(&local_root), "the local child sequence must resolve")?;

    let foreign_editor = load(&foreign_source)?;
    let foreign_root = foreign_editor.root_id();
    let foreign_child = ensure_some(
      ensure_ok(foreign_editor.children(&foreign_root), "the foreign child sequence must resolve")?
        .first()
        .cloned(),
      "the foreign token ID must exist",
    )?;
    let foreign_token = token_id(&foreign_child)?;
    let foreign_root_element = EditorElementId::Node(foreign_root.clone());

    let mut hashed_ids = HashSet::new();
    let first_hash_insert = hashed_ids.insert(foreign_root.clone());
    let duplicate_hash_insert = hashed_ids.insert(foreign_root.clone());
    let outside_token = ensure_some(foreign_source.first_token(), "the foreign source token must exist")?;
    let observation = ForeignObservation {
      first_hash_insert,
      duplicate_hash_insert,
      node: editor.node_id(&foreign_source),
      token: editor.token_id(&outside_token),
      kind: editor.kind(&foreign_root_element),
      parent: editor.parent(&foreign_child),
      index: editor.index(&foreign_child),
      children: editor.children(&foreign_root),
      text_len: editor.text_len(&foreign_child),
      range: editor.text_range(&foreign_child),
      text: editor.token_text(&foreign_token).map(str::to_owned),
      detached: editor.detach(&foreign_child),
      before,
      after: editor.children(&local_root),
      completion: editor.into_syntax(&foreign_root),
      foreign_root: foreign_root_element,
      foreign_child,
    };
    ensure_that(
      observation,
      "foreign IDs must preserve hash identity, reject every public lookup, and leave local state unchanged",
      |observed| {
        let foreign_root_error = EditError::ForeignId {
          id: observed.foreign_root.clone(),
        };
        let foreign_child_error = EditError::ForeignId {
          id: observed.foreign_child.clone(),
        };
        observed.first_hash_insert
          && !observed.duplicate_hash_insert
          && observed.node == Err(EditError::UnknownSourceElement)
          && observed.token == Err(EditError::UnknownSourceElement)
          && observed.kind.as_ref().err() == Some(&foreign_root_error)
          && observed.parent.as_ref().err() == Some(&foreign_child_error)
          && observed.index.as_ref().err() == Some(&foreign_child_error)
          && observed.children.as_ref().err() == Some(&foreign_root_error)
          && observed.text_len.as_ref().err() == Some(&foreign_child_error)
          && observed.range.as_ref().err() == Some(&foreign_child_error)
          && observed.text.as_ref().err() == Some(&foreign_child_error)
          && observed.detached.as_ref().err() == Some(&foreign_child_error)
          && observed.after.as_ref() == Ok(&observed.before)
          && observed.completion.as_ref().err() == Some(&foreign_root_error)
      },
    )
    .map(drop)
    .map_err(Box::new)
    .map_err(TestError::from)
  }

  /// Complete native outcomes from foreign-owner queries and mutations.
  #[derive(Debug)]
  struct ForeignObservation {
    /// Whether the first ID was newly inserted.
    first_hash_insert:     bool,
    /// Whether the cloned ID was incorrectly treated as distinct.
    duplicate_hash_insert: bool,
    /// Source node resolution.
    node:                  Result<EditorNodeId, EditError>,
    /// Source token resolution.
    token:                 Result<super::EditorTokenId, EditError>,
    /// Foreign kind lookup.
    kind:                  Result<SyntaxKind, EditError>,
    /// Foreign parent lookup.
    parent:                Result<Option<EditorNodeId>, EditError>,
    /// Foreign position lookup.
    index:                 Result<Option<usize>, EditError>,
    /// Foreign child-order lookup.
    children:              Result<Vec<EditorElementId>, EditError>,
    /// Foreign text-length lookup.
    text_len:              Result<TextSize, EditError>,
    /// Foreign range lookup.
    range:                 Result<TextRange, EditError>,
    /// Foreign token-text lookup.
    text:                  Result<String, EditError>,
    /// Rejected detachment, retaining an unexpected successful boolean.
    detached:              Result<bool, EditError>,
    /// Local child order before the queries.
    before:                Vec<EditorElementId>,
    /// Local child order after the rejected mutation.
    after:                 Result<Vec<EditorElementId>, EditError>,
    /// Rejected completion, retaining an unexpected syntax tree.
    completion:            Result<SyntaxNode, EditError>,
    /// Root ID owned by the other editor.
    foreign_root:          EditorElementId,
    /// Token ID owned by the other editor.
    foreign_child:         EditorElementId,
  }

  /// Convert a generated selector into an index below a known non-zero bound.
  fn bounded_index(selector: usize, exclusive_bound: usize) -> Result<usize, OptionFailure<usize>> {
    ensure_some(
      selector.checked_rem(exclusive_bound),
      "the generated model bound must remain non-zero",
    )
  }

  /// Insert one value at a validated reference-model boundary.
  fn reference_insert<Value: Clone>(values: &[Value], boundary: usize, insertion: Value) -> Vec<Value> {
    values
      .iter()
      .take(boundary)
      .cloned()
      .chain(iter::once(insertion))
      .chain(values.iter().skip(boundary).cloned())
      .collect()
  }

  /// Remove one value at a validated reference-model index.
  fn reference_remove<Value: Clone>(values: &[Value], removed_index: usize) -> Vec<Value> {
    values
      .iter()
      .enumerate()
      .filter(|&(index, _)| index != removed_index)
      .map(|(_, value)| value.clone())
      .collect()
  }

  /// Apply the editor's locked same-parent movement rule to a plain reference sequence.
  fn reference_move<Value: Clone>(values: &[Value], source_index: usize, boundary: usize) -> Result<Vec<Value>, OptionFailure<Value>> {
    let moved = ensure_some(values.get(source_index).cloned(), "the generated move source must exist")?;
    let mut reordered = Vec::with_capacity(values.len());
    reordered.extend(
      values
        .iter()
        .enumerate()
        .take(boundary)
        .filter(|&(index, _)| index != source_index)
        .map(|(_, value)| value.clone()),
    );
    reordered.push(moved);
    reordered.extend(
      values
        .iter()
        .enumerate()
        .skip(boundary)
        .filter(|&(index, _)| index != source_index)
        .map(|(_, value)| value.clone()),
    );
    Ok(reordered)
  }

  /// Complete actual and expected metadata for a generated flat tree.
  #[derive(Debug)]
  struct FlatModelObservation {
    /// Reference identities, retained even if the text model has a different arity.
    ids:      Vec<EditorElementId>,
    /// Reference text for each identity.
    texts:    Vec<String>,
    /// Native lookup results for the root and every attached reference identity.
    actual:   Vec<ElementObservation>,
    /// Complete expected root and child metadata.
    expected: Vec<ElementObservation>,
  }

  /// Compare every attached flat-tree field with an independent plain-text model.
  #[allow(
    clippy::single_call_fn,
    reason = "This function compares the editor with a model built from plain strings."
  )]
  fn validate_flat_model(
    editor: &SyntaxEditor,
    root: &EditorNodeId,
    expected_ids: &[EditorElementId],
    expected_texts: &[String],
  ) -> Result<FlatModelObservation, TestError> {
    let mut expected = Vec::with_capacity(expected_ids.len());
    let mut offset = TextSize::default();
    for (index, (element, text)) in expected_ids.iter().zip(expected_texts).enumerate() {
      let text_len = ensure_ok(
        text_size_from_usize(text.len()),
        "the bounded generated token text must fit TextSize",
      )?;
      let end = ensure_ok(
        checked_text_add(offset, text_len),
        "the bounded generated model offset must fit TextSize",
      )?;
      expected.push(ElementObservation {
        id:       element.clone(),
        kind:     Ok(SyntaxKind(1)),
        parent:   Ok(Some(root.clone())),
        index:    Ok(Some(index)),
        text_len: Ok(text_len),
        range:    Ok(TextRange::new(offset, end)),
        content:  NodeOrToken::Token(Ok(text.clone())),
      });
      offset = end;
    }
    let root_element = EditorElementId::Node(root.clone());
    expected.push(ElementObservation {
      id:       root_element.clone(),
      kind:     Ok(SyntaxKind(0)),
      parent:   Ok(None),
      index:    Ok(None),
      text_len: Ok(offset),
      range:    Ok(TextRange::new(TextSize::default(), offset)),
      content:  NodeOrToken::Node(Ok(expected_ids.to_vec())),
    });
    let observed_ids = expected_ids.iter().cloned().chain([root_element]).collect::<Vec<_>>();
    ensure_that(
      FlatModelObservation {
        ids: expected_ids.to_vec(),
        texts: expected_texts.to_vec(),
        actual: observe(editor, &observed_ids),
        expected,
      },
      "generated identity order, text, kinds, parents, indices, lengths, and ranges must match the plain model",
      |observation| observation.ids.len() == observation.texts.len() && observation.actual == observation.expected,
    )
    .map_err(Box::new)
    .map_err(TestError::from)
  }

  /// Native mutation outcomes retained by one successful reference-model transition.
  #[derive(Debug)]
  struct EditTransition {
    /// Explicit detachment, when the command performs one.
    detachment:        Option<Result<bool, EditError>>,
    /// Complete splice outcome, including an unexpected rejection.
    splice:            Result<super::SpliceOutcome, EditError>,
    /// Ordered components the splice must detach.
    expected_detached: Vec<EditorElementId>,
  }

  impl EditTransition {
    /// Check the complete mutation outcome without discarding successful evidence.
    fn validate(self, context: &'static str) -> Result<Self, Box<PredicateFailure<Self>>> {
      ensure_that(self, context, |transition| {
        transition.detachment.as_ref().is_none_or(|result| result == &Ok(true))
          && transition
            .splice
            .as_ref()
            .is_ok_and(|splice| splice.detached() == transition.expected_detached)
      })
      .map_err(Box::new)
    }
  }

  /// Mutable editor and independent flat-tree model advanced as one unit.
  struct FlatEditModel<'model> {
    /// Editor under test.
    editor:         &'model mut SyntaxEditor,
    /// Stable edited root ID.
    root:           &'model EditorNodeId,
    /// Expected attached element identities.
    expected_ids:   &'model mut Vec<EditorElementId>,
    /// Expected attached token text.
    expected_texts: &'model mut Vec<String>,
  }

  impl FlatEditModel<'_> {
    /// Append one newly imported token.
    fn append(&mut self, inserted_text: String) -> Result<EditTransition, TestError> {
      let insertion = ensure_ok(
        self.editor.import_green(GreenElement::from(token(&inserted_text)?)),
        "a generated append token must import",
      )?;
      let boundary = self.expected_ids.len();
      let transition = EditTransition {
        detachment:        None,
        splice:            self.editor.splice_children(self.root, boundary..boundary, [insertion.clone()]),
        expected_detached: Vec::new(),
      }
      .validate("a generated append must succeed and detach nothing")?;
      self.expected_ids.push(insertion);
      self.expected_texts.push(inserted_text);
      Ok(transition)
    }

    /// Move one attached token to a selected same-parent boundary.
    fn move_attached(&mut self, source_selector: usize, boundary_selector: usize) -> Result<EditTransition, TestError> {
      let source_index = bounded_index(source_selector, self.expected_ids.len())?;
      let boundary_bound = ensure_some(
        self.expected_ids.len().checked_add(1),
        "the bounded generated sequence must admit an insertion boundary",
      )?;
      let boundary = bounded_index(boundary_selector, boundary_bound)?;
      let moved = ensure_some(self.expected_ids.get(source_index).cloned(), "the generated moved ID must exist")?;
      let reordered_ids = reference_move(self.expected_ids, source_index, boundary)?;
      let reordered_texts = reference_move(self.expected_texts, source_index, boundary)?;
      let transition = EditTransition {
        detachment:        None,
        splice:            self.editor.splice_children(self.root, boundary..boundary, [moved]),
        expected_detached: Vec::new(),
      }
      .validate("a generated same-parent move must succeed and detach nothing")?;
      *self.expected_ids = reordered_ids;
      *self.expected_texts = reordered_texts;
      Ok(transition)
    }

    /// Replace one attached token with a newly imported token.
    fn replace(&mut self, selector: usize, inserted_text: String) -> Result<EditTransition, TestError> {
      let replaced_index = bounded_index(selector, self.expected_ids.len())?;
      let range_end = ensure_some(
        replaced_index.checked_add(1),
        "the generated replacement range must have a representable end",
      )?;
      let replaced = ensure_some(
        self.expected_ids.get(replaced_index).cloned(),
        "the generated replaced ID must exist",
      )?;
      let insertion = ensure_ok(
        self.editor.import_green(GreenElement::from(token(&inserted_text)?)),
        "a generated replacement token must import",
      )?;
      let transition = EditTransition {
        detachment:        None,
        splice:            self
          .editor
          .splice_children(self.root, replaced_index..range_end, [insertion.clone()]),
        expected_detached: vec![replaced],
      }
      .validate("a generated replacement must return exactly its old component")?;
      *self.expected_ids = reference_insert(&reference_remove(self.expected_ids, replaced_index), replaced_index, insertion);
      *self.expected_texts = reference_insert(
        &reference_remove(self.expected_texts, replaced_index),
        replaced_index,
        inserted_text,
      );
      Ok(transition)
    }

    /// Detach one token and reinsert its stable ID at another boundary.
    fn detach_and_reinsert(&mut self, source_selector: usize, boundary_selector: usize) -> Result<EditTransition, TestError> {
      let detached_index = bounded_index(source_selector, self.expected_ids.len())?;
      let detached = ensure_some(
        self.expected_ids.get(detached_index).cloned(),
        "the generated detached ID must exist",
      )?;
      let detached_text = ensure_some(
        self.expected_texts.get(detached_index).cloned(),
        "the generated detached text must exist",
      )?;
      let remaining_ids = reference_remove(self.expected_ids, detached_index);
      let remaining_texts = reference_remove(self.expected_texts, detached_index);
      let boundary_bound = ensure_some(
        remaining_ids.len().checked_add(1),
        "the bounded detached sequence must admit a reinsertion boundary",
      )?;
      let boundary = bounded_index(boundary_selector, boundary_bound)?;
      let transition = EditTransition {
        detachment:        Some(self.editor.detach(&detached)),
        splice:            self.editor.splice_children(self.root, boundary..boundary, [detached.clone()]),
        expected_detached: Vec::new(),
      }
      .validate("generated detachment must change state and reinsertion must detach nothing else")?;
      *self.expected_ids = reference_insert(&remaining_ids, boundary, detached);
      *self.expected_texts = reference_insert(&remaining_texts, boundary, detached_text);
      Ok(transition)
    }
  }

  /// Generated operation tag, source selector, boundary selector, and new token text.
  type GeneratedCommand = (u8, usize, usize, String);

  /// Apply one valid generated command through its behavior-specific model transition.
  #[allow(
    clippy::single_call_fn,
    reason = "This function runs one generated command against the editor and the model."
  )]
  fn apply_valid_command(
    editor: &mut SyntaxEditor,
    root: &EditorNodeId,
    expected_ids: &mut Vec<EditorElementId>,
    expected_texts: &mut Vec<String>,
    generated: GeneratedCommand,
  ) -> Result<EditTransition, TestError> {
    let (command, first_selector, second_selector, inserted_text) = generated;
    let mut model = FlatEditModel {
      editor,
      root,
      expected_ids,
      expected_texts,
    };
    match command {
      0 => model.append(inserted_text),
      1 => model.move_attached(first_selector, second_selector),
      2 => model.replace(first_selector, inserted_text),
      _ => model.detach_and_reinsert(first_selector, second_selector),
    }
  }

  /// Live generated editor, accepted transitions, and unexecuted commands.
  #[derive(Debug)]
  struct SequenceProgress {
    /// Immutable source retained across every edit.
    source:         SyntaxNode,
    /// Original source text before the model changes.
    original_text:  String,
    /// Editor retained even when a command or observation fails.
    editor:         SyntaxEditor,
    /// Stable edited root.
    root:           EditorNodeId,
    /// Independent identity order.
    expected_ids:   Vec<EditorElementId>,
    /// Independent text order.
    expected_texts: Vec<String>,
    /// Completed native mutation outcomes.
    transitions:    Vec<EditTransition>,
    /// Commands not yet executed when a failure occurs.
    remaining:      IntoIter<GeneratedCommand>,
  }

  impl SequenceProgress {
    /// Execute the remaining commands and return the complete final metadata check.
    fn run(&mut self) -> Result<FlatModelObservation, TestError> {
      self.expected_ids = ensure_ok(
        self.editor.children(&self.root),
        "the generated initial child sequence must resolve",
      )?;
      for command in self.remaining.by_ref() {
        self.transitions.push(apply_valid_command(
          &mut self.editor, &self.root, &mut self.expected_ids, &mut self.expected_texts, command,
        )?);
      }
      validate_flat_model(&self.editor, &self.root, &self.expected_ids, &self.expected_texts)
    }
  }

  /// Complete accepted sequence evidence, including immutable source and completion result.
  #[derive(Debug)]
  struct SequenceObservation {
    /// Original immutable syntax tree.
    source:         SyntaxNode,
    /// Expected immutable source text.
    original_text:  String,
    /// Native editor completion, including an unexpected error.
    completion:     Result<SyntaxNode, EditError>,
    /// Independent final token text.
    expected_texts: Vec<String>,
    /// Accepted mutation outcomes.
    transitions:    Vec<EditTransition>,
    /// Complete checked final metadata.
    model:          FlatModelObservation,
    /// Unexecuted commands, empty only after a complete run.
    remaining:      IntoIter<GeneratedCommand>,
  }

  /// Native fixture, partial-run, and final-comparison failures for one sequence.
  #[derive(Debug, thiserror::Error)]
  enum SequenceFailure {
    /// The initial immutable fixture could not be built.
    #[error(transparent)]
    Fixture(#[from] FixtureError),
    /// The fixture could not be loaded into an editor.
    #[error(transparent)]
    Load(#[from] ResultFailure<EditError>),
    /// A command or metadata check failed after retaining all reached state.
    #[error("generated sequence failed after {} transitions with {} commands left: {cause}", .progress.transitions.len(), .progress.remaining.len())]
    Progress {
      /// Editor, reference model, successful transitions, and native remaining iterator.
      progress: Box<SequenceProgress>,
      /// Original typed assertion or fixture failure.
      #[source]
      cause:    Box<TestError>,
    },
    /// The complete final state violated the text or completion contract.
    #[error(transparent)]
    Completion(#[from] Box<PredicateFailure<SequenceObservation>>),
  }

  /// Generated initial token text and the operation sequence to execute.
  type SequenceInput = (Vec<String>, Vec<GeneratedCommand>);

  #[test]
  fn valid_edit_sequences_match_an_independent_plain_tree_model() -> Result<(), ValidSequenceFailure> {
    let strategy = (
      strategy_vec("[a-z]{1,3}", 1..7),
      strategy_vec((0_u8..4, 0_usize..32, 0_usize..32, "[a-z]{1,3}"), 1..12),
    );
    ensure_property(
      &strategy,
      "bounded valid edit sequences match a plain ordering and metadata model",
      |(texts, commands)| -> Result<SequenceObservation, SequenceFailure> {
        let source = flat_root(&texts)?;
        let editor = load(&source)?;
        let mut progress = SequenceProgress {
          source,
          original_text: texts.concat(),
          root: editor.root_id(),
          editor,
          expected_ids: Vec::new(),
          expected_texts: texts,
          transitions: Vec::new(),
          remaining: commands.into_iter(),
        };
        let model = match progress.run() {
          Ok(model) => model,
          Err(cause) => {
            return Err(SequenceFailure::Progress {
              progress: Box::new(progress),
              cause:    Box::new(cause),
            });
          }
        };
        ensure_that(
          SequenceObservation {
            source: progress.source,
            original_text: progress.original_text,
            completion: progress.editor.into_syntax(&progress.root),
            expected_texts: progress.expected_texts,
            transitions: progress.transitions,
            model,
            remaining: progress.remaining,
          },
          "generated completion must match the model and retain the unchanged source",
          |observation| {
            observation.source.to_string() == observation.original_text
              && observation
                .completion
                .as_ref()
                .is_ok_and(|completed| completed.to_string() == observation.expected_texts.concat())
              && observation.remaining.as_slice().is_empty()
              && observation.model.texts == observation.expected_texts
              && !observation.transitions.is_empty()
          },
        )
        .map_err(Box::new)
        .map_err(SequenceFailure::from)
      },
    )
    .map(drop)
  }

  #[test]
  fn invalid_generated_edits_preserve_the_complete_editor_model() -> Result<(), InvalidSequenceFailure> {
    let strategy = (strategy_vec("[a-z]{1,3}", 1..7), 0_u8..5);
    ensure_property(
      &strategy,
      "invalid ranges, duplicates, foreign IDs, and cycles preserve complete editor state",
      |(texts, invalid_case)| -> Result<RejectionObservation, TestError> {
        let source = flat_root(&texts)?;
        let mut editor = load(&source)?;
        let root = editor.root_id();
        let children = ensure_ok(editor.children(&root), "the invalid-model child sequence must resolve")?;
        let first = ensure_some(children.first().cloned(), "the invalid-model first child must exist")?;
        let mut observed_ids = vec![EditorElementId::Node(root.clone())];
        observed_ids.extend(children.clone());
        let before = observe(&editor, &observed_ids);

        let (actual, expected) = match invalid_case {
          0 => (
            editor.splice_children(
              &root,
              Range {
                start: 1, end: 0
              },
              iter::empty(),
            ),
            EditError::InvalidChildRange {
              start:       1,
              end:         0,
              child_count: children.len(),
            },
          ),
          1 => {
            let end = ensure_some(
              children.len().checked_add(1),
              "the bounded invalid range end must remain representable",
            )?;
            (editor.splice_children(&root, 0..end, iter::empty()), EditError::InvalidChildRange {
              start: 0,
              end,
              child_count: children.len(),
            })
          }
          2 => (
            editor.splice_children(&root, 0..0, [first.clone(), first]),
            EditError::DuplicateInsertion {
              first_position:     0,
              duplicate_position: 1,
            },
          ),
          3 => {
            let foreign_source = flat_root(&["foreign"])?;
            let foreign_editor = load(&foreign_source)?;
            let foreign = ensure_some(
              ensure_ok(
                foreign_editor.children(&foreign_editor.root_id()),
                "the generated foreign sequence must resolve",
              )?
              .first()
              .cloned(),
              "the generated foreign ID must exist",
            )?;
            (editor.splice_children(&root, 0..0, [foreign.clone()]), EditError::ForeignId {
              id: foreign,
            })
          }
          _ => (
            editor.splice_children(&root, 0..0, [EditorElementId::Node(root.clone())]),
            EditError::Cycle,
          ),
        };
        let after = observe(&editor, &observed_ids);
        ensure_that(
          RejectionObservation {
            actual,
            expected,
            before,
            after,
          },
          "every generated invalid edit must return its exact error and roll back every observable field",
          |observation| observation.actual.as_ref().err() == Some(&observation.expected) && observation.before == observation.after,
        )
        .map_err(Box::new)
        .map_err(TestError::from)
      },
    )
    .map(drop)
  }
}
