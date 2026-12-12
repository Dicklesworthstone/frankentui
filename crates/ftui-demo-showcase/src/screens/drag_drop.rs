#![forbid(unsafe_code)]

//! Drag-and-Drop Demo screen (bd-1csc.5).
//!
//! Showcases the drag-and-drop framework including:
//! - Sortable list with mouse drag
//! - Keyboard drag accessibility
//! - Cross-container drag between lists
//! - Various payload types

use std::cell::{Cell, RefCell};
use std::sync::{Arc, Mutex};

use ftui_a11y::node::{A11yNodeInfo, A11yRole, A11yState};
use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_core::semantic_event::Position;
use ftui_layout::{Constraint, Flex};
use ftui_render::frame::Frame;
use ftui_runtime::Cmd;
use ftui_runtime::undo::{CommandMetadata, CommandResult, UndoableCmd};
use ftui_style::{Style, StyleFlags};
use ftui_widgets::Widget;
use ftui_widgets::block::{Alignment, Block};
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::drag::{
    DragPayload, DragPreview, DragPreviewConfig, DragState, DropPosition, DropResult, DropTarget,
};
use ftui_widgets::focus::{FocusId, FocusManager, FocusNode};
use ftui_widgets::keyboard_drag::{
    Direction, DropTargetInfo, KeyboardDragConfig, KeyboardDragKey, KeyboardDragManager,
    KeyboardDragMode,
};
use ftui_widgets::measure_cache::WidgetId;
use ftui_widgets::paragraph::Paragraph;
use ftui_widgets::rule::Rule;

use super::{HelpEntry, Screen};
use crate::theme;

const FOCUS_ID_DND_LEFT: FocusId = 0x444E_4400_0000_0001;
const FOCUS_ID_DND_RIGHT: FocusId = 0x444E_4400_0000_0002;
const A11Y_ID_DND_ITEM_BASE: u64 = 0x444E_4401_0000_0000;
const EMPTY_LEFT_TARGET_ID: WidgetId = WidgetId(u64::MAX - 1);
const EMPTY_RIGHT_TARGET_ID: WidgetId = WidgetId(u64::MAX);
const DRAG_ITEM_MIME: &str = "widget/drag-item";

/// Number of items in each demo list.
const LIST_SIZE: usize = 8;

/// Demo mode for the drag-drop screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DemoMode {
    /// Sortable list demonstration.
    #[default]
    SortableList,
    /// Cross-container drag demonstration.
    CrossContainer,
    /// Keyboard drag accessibility demonstration.
    KeyboardDrag,
}

impl DemoMode {
    fn next(self) -> Self {
        match self {
            Self::SortableList => Self::CrossContainer,
            Self::CrossContainer => Self::KeyboardDrag,
            Self::KeyboardDrag => Self::SortableList,
        }
    }

    fn prev(self) -> Self {
        match self {
            Self::SortableList => Self::KeyboardDrag,
            Self::CrossContainer => Self::SortableList,
            Self::KeyboardDrag => Self::CrossContainer,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::SortableList => "Sortable List",
            Self::CrossContainer => "Cross-Container",
            Self::KeyboardDrag => "Keyboard Drag",
        }
    }
}

/// A draggable item in the demo lists.
#[derive(Debug, Clone)]
struct DragItem {
    id: usize,
    label: String,
    color: ftui_render::cell::PackedRgba,
}

impl DragItem {
    fn new(id: usize, label: impl Into<String>, color: ftui_render::cell::PackedRgba) -> Self {
        Self {
            id,
            label: label.into(),
            color,
        }
    }
}

/// Mutable list state shared with [`AppModel::history`] undo commands.
#[derive(Debug, Clone)]
struct DragListsState {
    /// Items in the first (left) list.
    left_list: Vec<DragItem>,
    /// Items in the second (right) list.
    right_list: Vec<DragItem>,
    /// Selected item index in the focused list.
    selected_index: usize,
    /// Which list is focused (0 = left, 1 = right).
    focused_list: usize,
}

/// Origin of an active mouse drag operation.
#[derive(Debug, Clone, Copy)]
struct MouseDragOrigin {
    list: usize,
    index: usize,
    item_id: usize,
}

/// Drop target adapter wrapping a mutable demo list.
struct DragListDropTarget<'a> {
    items: &'a mut Vec<DragItem>,
    dragged: Option<DragItem>,
    inserted_at: Option<usize>,
}

impl DropTarget for DragListDropTarget<'_> {
    fn can_accept(&self, drag_type: &str) -> bool {
        drag_type == DRAG_ITEM_MIME || drag_type == "text/plain"
    }

    fn drop_position(&self, pos: Position, _payload: &DragPayload) -> DropPosition {
        let row = usize::from(pos.y);
        if row >= self.items.len() {
            DropPosition::Append
        } else {
            DropPosition::Before(row)
        }
    }

    fn on_drop(&mut self, payload: DragPayload, position: DropPosition) -> DropResult {
        if !self.can_accept(&payload.drag_type) {
            return DropResult::rejected("unsupported drag payload type");
        }
        let Some(item) = self.dragged.take() else {
            return DropResult::rejected("missing dragged item");
        };
        let idx = match position {
            DropPosition::Before(i) | DropPosition::Inside(i) | DropPosition::Replace(i) => {
                i.min(self.items.len())
            }
            DropPosition::After(i) => (i + 1).min(self.items.len()),
            DropPosition::Append => self.items.len(),
        };
        self.items.insert(idx, item);
        self.inserted_at = Some(idx);
        DropResult::Accepted
    }

    fn accepted_types(&self) -> &[&str] {
        &[DRAG_ITEM_MIME, "text/plain"]
    }
}

/// Reversible command pushed into [`AppModel::history`] when DragDropDemo mutates lists.
struct DragDropUndoCmd {
    state: Arc<Mutex<DragListsState>>,
    before: DragListsState,
    after: DragListsState,
    metadata: CommandMetadata,
}

impl UndoableCmd for DragDropUndoCmd {
    fn execute(&mut self) -> CommandResult {
        if let Ok(mut guard) = self.state.lock() {
            *guard = self.after.clone();
        }
        Ok(())
    }

    fn undo(&mut self) -> CommandResult {
        if let Ok(mut guard) = self.state.lock() {
            *guard = self.before.clone();
        }
        Ok(())
    }

    fn description(&self) -> &str {
        &self.metadata.description
    }

    fn size_bytes(&self) -> usize {
        let item_count = self.before.left_list.len()
            + self.before.right_list.len()
            + self.after.left_list.len()
            + self.after.right_list.len();
        std::mem::size_of::<Self>() + item_count * 64
    }

    fn metadata(&self) -> &CommandMetadata {
        &self.metadata
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }
}

/// Drag-and-Drop Demo screen state.
pub struct DragDropDemo {
    /// Current demo mode.
    mode: DemoMode,
    /// Shared list state mutated by direct edits and undo/redo commands.
    lists: Arc<Mutex<DragListsState>>,
    /// Pending undo commands to drain into `AppModel::history`.
    pending_undo_cmds: Vec<Box<dyn UndoableCmd>>,
    /// Keyboard drag manager for accessibility.
    keyboard_drag: KeyboardDragManager,
    /// Armed mouse press waiting for drag motion.
    mouse_press: Option<(MouseDragOrigin, Position)>,
    /// Active mouse drag state (renders [`DragPreview`] while dragging).
    mouse_drag: Option<(DragState, MouseDragOrigin)>,
    /// Current tick for animations.
    tick_count: u64,
    /// Announcements for screen readers.
    announcements: Vec<String>,
    /// Cached area for mode tabs.
    layout_tabs: Cell<Rect>,
    /// Cached area for the left list.
    layout_left: Cell<Rect>,
    /// Cached area for the right list.
    layout_right: Cell<Rect>,
    /// Focus manager keeping left/right list focus & real bounds synced for a11y.
    focus_manager: RefCell<FocusManager>,
}

impl Default for DragDropDemo {
    fn default() -> Self {
        Self::new()
    }
}

impl DragDropDemo {
    pub fn new() -> Self {
        let colors = [
            theme::accent::PRIMARY,
            theme::accent::SECONDARY,
            theme::accent::SUCCESS,
            theme::accent::WARNING,
            theme::accent::ERROR,
            theme::accent::INFO,
            theme::accent::LINK,
            theme::fg::PRIMARY,
        ];

        let left_items: Vec<DragItem> = (0..LIST_SIZE)
            .map(|i| {
                DragItem::new(
                    i,
                    format!("Item {}", i + 1),
                    colors[i % colors.len()].into(),
                )
            })
            .collect();

        let right_items: Vec<DragItem> = (LIST_SIZE..LIST_SIZE * 2)
            .map(|i| {
                let display_idx = i - LIST_SIZE + 1;
                DragItem::new(
                    i,
                    format!("File {}", display_idx),
                    colors[i % colors.len()].into(),
                )
            })
            .collect();

        let mut focus_manager = FocusManager::new();
        focus_manager
            .graph_mut()
            .insert(FocusNode::new(FOCUS_ID_DND_LEFT, Rect::default()).with_tab_index(0));
        focus_manager
            .graph_mut()
            .insert(FocusNode::new(FOCUS_ID_DND_RIGHT, Rect::default()).with_tab_index(1));
        focus_manager.focus(FOCUS_ID_DND_LEFT);

        Self {
            mode: DemoMode::default(),
            lists: Arc::new(Mutex::new(DragListsState {
                left_list: left_items,
                right_list: right_items,
                selected_index: 0,
                focused_list: 0,
            })),
            pending_undo_cmds: Vec::new(),
            keyboard_drag: KeyboardDragManager::new(KeyboardDragConfig::default()),
            mouse_press: None,
            mouse_drag: None,
            tick_count: 0,
            announcements: Vec::new(),
            layout_tabs: Cell::new(Rect::default()),
            layout_left: Cell::new(Rect::default()),
            layout_right: Cell::new(Rect::default()),
            focus_manager: RefCell::new(focus_manager),
        }
    }

    fn lock_lists(&self) -> std::sync::MutexGuard<'_, DragListsState> {
        self.lists
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record_undo(&mut self, description: impl Into<String>, before: DragListsState) {
        let after = self.lock_lists().clone();
        self.pending_undo_cmds.push(Box::new(DragDropUndoCmd {
            state: Arc::clone(&self.lists),
            before,
            after,
            metadata: CommandMetadata::new(description),
        }));
    }

    /// Drain reversible commands produced by recent list mutations so `AppModel::history`
    /// can execute `Ctrl+Z` / `Ctrl+Y` against this screen's live lists.
    pub fn take_undo_commands(&mut self) -> Vec<Box<dyn UndoableCmd>> {
        std::mem::take(&mut self.pending_undo_cmds)
    }

    /// Refresh item colors from the active theme palette.
    pub fn apply_theme(&mut self) {
        let colors = [
            theme::accent::PRIMARY,
            theme::accent::SECONDARY,
            theme::accent::SUCCESS,
            theme::accent::WARNING,
            theme::accent::ERROR,
            theme::accent::INFO,
            theme::accent::LINK,
            theme::fg::PRIMARY,
        ];
        let mut lists = self.lock_lists();
        for item in &mut lists.left_list {
            item.color = colors[item.id % colors.len()].into();
        }
        for item in &mut lists.right_list {
            item.color = colors[item.id % colors.len()].into();
        }
    }

    /// True when `(x, y)` sits over a draggable list row.
    #[must_use]
    pub fn is_drag_handle_hit(&self, x: u16, y: u16) -> bool {
        let lists = self.lock_lists();
        let left = self.layout_left.get();
        if !left.is_empty() && left.contains(x, y) {
            return usize::from(y.saturating_sub(left.y)) < lists.left_list.len();
        }
        let right = self.layout_right.get();
        if !right.is_empty() && right.contains(x, y) {
            return usize::from(y.saturating_sub(right.y)) < lists.right_list.len();
        }
        false
    }

    // -----------------------------------------------------------------------
    // Public getters for testing
    // -----------------------------------------------------------------------

    /// Current demo mode (for testing).
    #[must_use]
    pub fn mode(&self) -> DemoMode {
        self.mode
    }

    /// Set the current demo mode (for testing).
    pub fn set_mode(&mut self, mode: DemoMode) {
        self.enter_mode(mode);
    }

    fn enter_mode(&mut self, mode: DemoMode) {
        if self.mode != mode {
            self.mouse_press = None;
            self.mouse_drag = None;
            if self.keyboard_drag.is_active() {
                let _ = self.keyboard_drag.cancel_drag();
            }
            self.mode = mode;
        }
        if self.mode == DemoMode::SortableList {
            self.lock_lists().focused_list = 0;
            self.layout_right.set(Rect::default());
        }
        self.normalize_selection();
        self.sync_focus_manager();
    }

    /// Cancel any in-flight mouse or keyboard drag (e.g. before undo/redo).
    pub fn cancel_active_drags(&mut self) {
        self.mouse_press = None;
        self.mouse_drag = None;
        if self.keyboard_drag.is_active() {
            let _ = self.keyboard_drag.cancel_drag();
        }
        self.normalize_selection();
        self.sync_focus_manager();
    }

    /// Re-synchronize selection and focus manager after external history undo/redo.
    pub fn sync_after_history_mutation(&mut self) {
        if self.mode == DemoMode::SortableList {
            self.lock_lists().focused_list = 0;
            self.layout_right.set(Rect::default());
        }
        self.normalize_selection();
        self.sync_focus_manager();
    }

    /// Whether a mouse drag operation is currently active.
    #[must_use]
    pub fn is_mouse_dragging(&self) -> bool {
        self.mouse_drag.is_some()
    }

    /// Return the current bounds registered for a list's focus node (0 = left, 1 = right).
    #[must_use]
    pub fn focus_node_bounds(&self, list_idx: usize) -> Option<Rect> {
        let id = if list_idx == 0 {
            FOCUS_ID_DND_LEFT
        } else {
            FOCUS_ID_DND_RIGHT
        };
        self.focus_manager
            .borrow()
            .graph()
            .get(id)
            .map(|node| node.bounds)
    }

    /// Return the currently focused list's a11y/focus ID.
    #[must_use]
    pub fn focused_a11y_id(&self) -> Option<u64> {
        self.focus_manager.borrow().current()
    }

    /// Get the current selected index (for testing).
    #[must_use]
    pub fn selected_index(&self) -> usize {
        self.lock_lists().selected_index
    }

    /// Get the focused list index (0 = left, 1 = right) (for testing).
    #[must_use]
    pub fn focused_list(&self) -> usize {
        self.lock_lists().focused_list
    }

    /// Get the left list length (for testing).
    #[must_use]
    pub fn left_list_len(&self) -> usize {
        self.lock_lists().left_list.len()
    }

    /// Get the right list length (for testing).
    #[must_use]
    pub fn right_list_len(&self) -> usize {
        self.lock_lists().right_list.len()
    }

    /// Get an item ID from the left list (for testing).
    #[must_use]
    pub fn left_item_id(&self, index: usize) -> Option<usize> {
        self.lock_lists().left_list.get(index).map(|item| item.id)
    }

    /// Get an item ID from the right list (for testing).
    #[must_use]
    pub fn right_item_id(&self, index: usize) -> Option<usize> {
        self.lock_lists().right_list.get(index).map(|item| item.id)
    }

    /// Get the last item ID from the right list (for testing).
    #[must_use]
    pub fn right_last_item_id(&self) -> Option<usize> {
        self.lock_lists().right_list.last().map(|item| item.id)
    }

    // -----------------------------------------------------------------------
    // Private helpers
    // -----------------------------------------------------------------------

    fn sync_focus_manager(&self) {
        let focused_list = self.lock_lists().focused_list;
        let mut fm = self.focus_manager.borrow_mut();
        let left = self.layout_left.get();
        fm.graph_mut()
            .insert(FocusNode::new(FOCUS_ID_DND_LEFT, left).with_tab_index(0));
        let right = self.layout_right.get();
        fm.graph_mut()
            .insert(FocusNode::new(FOCUS_ID_DND_RIGHT, right).with_tab_index(1));
        let active_id = if self.mode == DemoMode::SortableList || focused_list == 0 {
            FOCUS_ID_DND_LEFT
        } else {
            FOCUS_ID_DND_RIGHT
        };
        fm.focus(active_id);
    }

    /// Move selection up.
    fn select_up(&mut self) {
        let mut lists = self.lock_lists();
        let use_left = self.mode == DemoMode::SortableList || lists.focused_list == 0;
        let len = if use_left {
            lists.left_list.len()
        } else {
            lists.right_list.len()
        };
        if len > 0 {
            lists.selected_index = (lists.selected_index + len - 1) % len;
        }
    }

    /// Move selection down.
    fn select_down(&mut self) {
        let mut lists = self.lock_lists();
        let use_left = self.mode == DemoMode::SortableList || lists.focused_list == 0;
        let len = if use_left {
            lists.left_list.len()
        } else {
            lists.right_list.len()
        };
        if len > 0 {
            lists.selected_index = (lists.selected_index + 1) % len;
        }
    }

    /// Switch focus between lists.
    fn switch_list(&mut self) {
        {
            let mut lists = self.lock_lists();
            lists.focused_list = 1 - lists.focused_list;
        }
        self.normalize_selection();
        self.sync_focus_manager();
    }

    /// Keep selected index within the focused list bounds.
    fn normalize_selection(&mut self) {
        let mut lists = self.lock_lists();
        let use_left = self.mode == DemoMode::SortableList || lists.focused_list == 0;
        let len = if use_left {
            lists.left_list.len()
        } else {
            lists.right_list.len()
        };
        if len == 0 {
            lists.selected_index = 0;
        } else if lists.selected_index >= len {
            lists.selected_index = len - 1;
        }
    }

    /// Move the selected item up in the list (reorder).
    fn move_item_up(&mut self) {
        let before = self.lock_lists().clone();
        let new_pos = {
            let mut lists = self.lock_lists();
            let idx = lists.selected_index;
            let use_left = self.mode == DemoMode::SortableList || lists.focused_list == 0;
            let items = if use_left {
                &mut lists.left_list
            } else {
                &mut lists.right_list
            };
            let len = items.len();
            if len == 0 {
                lists.selected_index = 0;
                return;
            }
            if idx == 0 {
                return;
            }
            if idx >= len {
                lists.selected_index = len - 1;
                return;
            }
            items.swap(idx, idx - 1);
            lists.selected_index = idx - 1;
            lists.selected_index + 1
        };
        self.record_undo("Reorder item up", before);
        self.announcements
            .push(format!("Moved item to position {new_pos}"));
    }

    /// Move the selected item down in the list (reorder).
    fn move_item_down(&mut self) {
        let before = self.lock_lists().clone();
        let new_pos = {
            let mut lists = self.lock_lists();
            let idx = lists.selected_index;
            let use_left = self.mode == DemoMode::SortableList || lists.focused_list == 0;
            let items = if use_left {
                &mut lists.left_list
            } else {
                &mut lists.right_list
            };
            let len = items.len();
            if idx >= len.saturating_sub(1) {
                return;
            }
            items.swap(idx, idx + 1);
            lists.selected_index = idx + 1;
            lists.selected_index + 1
        };
        self.record_undo("Reorder item down", before);
        self.announcements
            .push(format!("Moved item to position {new_pos}"));
    }

    /// Transfer selected item to the other list.
    fn transfer_item(&mut self) {
        let before = self.lock_lists().clone();
        let transferred = {
            let mut lists = self.lock_lists();
            let idx = lists.selected_index;
            let from_len = if lists.focused_list == 0 {
                lists.left_list.len()
            } else {
                lists.right_list.len()
            };

            if from_len == 0 || idx >= from_len {
                false
            } else {
                let item = if lists.focused_list == 0 {
                    lists.left_list.remove(idx)
                } else {
                    lists.right_list.remove(idx)
                };

                if lists.focused_list == 0 {
                    lists.right_list.push(item);
                } else {
                    lists.left_list.push(item);
                }

                let new_from_len = if lists.focused_list == 0 {
                    lists.left_list.len()
                } else {
                    lists.right_list.len()
                };

                if new_from_len == 0 {
                    lists.selected_index = 0;
                } else if lists.selected_index >= new_from_len {
                    lists.selected_index = new_from_len - 1;
                }
                true
            }
        };
        if transferred {
            self.record_undo("Transfer item", before);
            self.announcements
                .push("Item transferred to other list".to_string());
        }
    }

    /// Apply a completed keyboard drag drop by mutating the underlying lists.
    fn apply_keyboard_drop(
        &mut self,
        source_item_id: usize,
        target_id: WidgetId,
        target_index: usize,
        label: &str,
    ) {
        let before = self.lock_lists().clone();
        let mut mutated = false;
        {
            let mut lists = self.lock_lists();
            let left_slots = lists.left_list.len().max(1);
            let (dst_list, dst_raw_idx) = if target_id == EMPTY_LEFT_TARGET_ID {
                (0usize, 0usize)
            } else if target_id == EMPTY_RIGHT_TARGET_ID {
                (1usize, 0usize)
            } else if target_index < left_slots {
                (0usize, target_index)
            } else {
                (1usize, target_index - left_slots)
            };

            let src = lists
                .left_list
                .iter()
                .position(|it| it.id == source_item_id)
                .map(|idx| (0usize, idx))
                .or_else(|| {
                    lists
                        .right_list
                        .iter()
                        .position(|it| it.id == source_item_id)
                        .map(|idx| (1usize, idx))
                });

            if let Some((src_list, src_idx)) = src {
                let item = if src_list == 0 {
                    lists.left_list.remove(src_idx)
                } else {
                    lists.right_list.remove(src_idx)
                };
                let target_vec = if dst_list == 0 {
                    &mut lists.left_list
                } else {
                    &mut lists.right_list
                };
                let insert_idx = dst_raw_idx.min(target_vec.len());
                target_vec.insert(insert_idx, item);
                lists.focused_list = dst_list;
                lists.selected_index = insert_idx;
                mutated = src_list != dst_list || src_idx != insert_idx;
            }
        }
        if mutated {
            self.record_undo(format!("Drop {label}"), before);
            self.sync_focus_manager();
        }
        self.announcements
            .push(format!("Dropped {label} at target {target_index}"));
    }

    /// Apply a completed mouse drop using the [`DropTarget`] protocol.
    fn apply_mouse_drop(
        &mut self,
        drag_state: DragState,
        origin: MouseDragOrigin,
        target_list: usize,
        rel_y: u16,
    ) {
        let before = self.lock_lists().clone();
        let mut accepted = false;
        let label = drag_state
            .payload
            .display_text
            .clone()
            .unwrap_or_else(|| "item".to_string());
        {
            let mut lists = self.lock_lists();
            let src_idx = if origin.list == 0 {
                lists
                    .left_list
                    .iter()
                    .position(|it| it.id == origin.item_id)
            } else {
                lists
                    .right_list
                    .iter()
                    .position(|it| it.id == origin.item_id)
            };
            if let Some(src_idx) = src_idx {
                let item = if origin.list == 0 {
                    lists.left_list.remove(src_idx)
                } else {
                    lists.right_list.remove(src_idx)
                };
                let target_vec = if target_list == 0 {
                    &mut lists.left_list
                } else {
                    &mut lists.right_list
                };
                let mut target = DragListDropTarget {
                    items: target_vec,
                    dragged: Some(item),
                    inserted_at: None,
                };
                if target.can_accept(&drag_state.payload.drag_type) {
                    let drop_pos =
                        target.drop_position(Position::new(0, rel_y), &drag_state.payload);
                    if target.on_drop(drag_state.payload, drop_pos).is_accepted()
                        && let Some(idx) = target.inserted_at
                    {
                        lists.focused_list = target_list;
                        lists.selected_index = idx;
                        accepted = origin.list != target_list || src_idx != idx;
                    }
                } else if let Some(item) = target.dragged.take() {
                    if origin.list == 0 {
                        let insert_at = src_idx.min(lists.left_list.len());
                        lists.left_list.insert(insert_at, item);
                    } else {
                        let insert_at = src_idx.min(lists.right_list.len());
                        lists.right_list.insert(insert_at, item);
                    }
                }
            }
        }
        if accepted {
            self.record_undo(format!("Drag {label}"), before);
            self.sync_focus_manager();
            self.announcements.push(format!(
                "Dragged {label} to {}",
                if target_list == 0 {
                    "left list"
                } else {
                    "right list"
                }
            ));
        }
    }

    /// Handle keyboard drag events.
    fn handle_keyboard_drag(&mut self, event: &Event) -> bool {
        if let Event::Key(KeyEvent {
            code,
            kind: KeyEventKind::Press,
            modifiers,
            ..
        }) = event
        {
            // When idle, only intercept Activate (Space/Enter) to start dragging;
            // arrow/list-navigation keys fall through so the user can move between items/lists.
            if !self.keyboard_drag.is_active() {
                if !matches!(
                    (code, modifiers.contains(Modifiers::SHIFT)),
                    (KeyCode::Char(' '), false) | (KeyCode::Enter, false)
                ) {
                    return false;
                }
                self.normalize_selection();
                let picked = {
                    let lists = self.lock_lists();
                    let items = if lists.focused_list == 0 {
                        &lists.left_list
                    } else {
                        &lists.right_list
                    };
                    items
                        .get(lists.selected_index)
                        .map(|item| (item.label.clone(), item.id))
                };
                let Some((item_label, item_id)) = picked else {
                    self.lock_lists().selected_index = 0;
                    self.announcements
                        .push("No items available to drag".to_string());
                    return true;
                };
                let payload = DragPayload::new(DRAG_ITEM_MIME, item_label.as_bytes().to_vec())
                    .with_display_text(&item_label);
                let source_id = WidgetId(item_id as u64);
                if self.keyboard_drag.start_drag(source_id, payload) {
                    self.announcements.push(format!(
                        "Started dragging {}. Use arrows to navigate, Enter to drop.",
                        item_label
                    ));
                }
                for ann in self.keyboard_drag.drain_announcements() {
                    self.announcements.push(ann.text);
                }
                return true;
            }

            // Map keys to active keyboard drag actions (include vim j/k/h/l so
            // they navigate targets instead of falling through and mutating
            // underlying list selection behind an active drag).
            let key = match (code, modifiers.contains(Modifiers::SHIFT)) {
                (KeyCode::Char(' '), false) | (KeyCode::Enter, false) => {
                    Some(KeyboardDragKey::Activate)
                }
                (KeyCode::Escape, _) => Some(KeyboardDragKey::Cancel),
                (KeyCode::Up | KeyCode::Char('k'), _) => {
                    Some(KeyboardDragKey::Navigate(Direction::Up))
                }
                (KeyCode::Down | KeyCode::Char('j'), _) => {
                    Some(KeyboardDragKey::Navigate(Direction::Down))
                }
                (KeyCode::Left | KeyCode::Char('h'), _) => {
                    Some(KeyboardDragKey::Navigate(Direction::Left))
                }
                (KeyCode::Right | KeyCode::Char('l'), _) => {
                    Some(KeyboardDragKey::Navigate(Direction::Right))
                }
                _ => None,
            };

            if let Some(key) = key {
                let targets = self.build_drop_targets();
                match key {
                    KeyboardDragKey::Navigate(dir @ (Direction::Left | Direction::Right)) => {
                        let (left_slots, right_slots, focused_list, selected_index) = {
                            let lists = self.lock_lists();
                            (
                                lists.left_list.len().max(1),
                                lists.right_list.len().max(1),
                                lists.focused_list,
                                lists.selected_index,
                            )
                        };
                        let (cur_list, cur_row) = match self
                            .keyboard_drag
                            .state()
                            .and_then(|s| s.selected_target_index)
                        {
                            Some(idx) if idx < left_slots => (0usize, idx),
                            Some(idx) => (1usize, idx - left_slots),
                            None => (focused_list, selected_index),
                        };
                        let target_list = match dir {
                            Direction::Left => 0usize,
                            Direction::Right => 1usize,
                            _ => cur_list,
                        };
                        let target_idx = if target_list == 0 {
                            cur_row.min(left_slots.saturating_sub(1))
                        } else {
                            left_slots + cur_row.min(right_slots.saturating_sub(1))
                        };
                        if self.keyboard_drag.select_target(target_idx, &targets)
                            && let Some(target) = targets.get(target_idx)
                        {
                            self.announcements.push(format!("Target: {}", target.name));
                        }
                    }
                    KeyboardDragKey::Navigate(dir) => {
                        if let Some(target) = self.keyboard_drag.navigate_targets(dir, &targets) {
                            self.announcements.push(format!("Target: {}", target.name));
                        }
                    }
                    KeyboardDragKey::Activate => {
                        if let Some(result) = self.keyboard_drag.drop_on_target(&targets) {
                            let label = result
                                .payload
                                .display_text
                                .as_deref()
                                .unwrap_or("item")
                                .to_string();
                            self.apply_keyboard_drop(
                                result.source_id.0 as usize,
                                result.target_id,
                                result.target_index,
                                &label,
                            );
                        }
                    }
                    KeyboardDragKey::Cancel => {
                        let _ = self.keyboard_drag.cancel_drag();
                        self.announcements.push("Drag cancelled".to_string());
                    }
                }

                for ann in self.keyboard_drag.drain_announcements() {
                    self.announcements.push(ann.text);
                }

                return true;
            }
        }
        false
    }

    /// Build drop targets from both lists (including empty-list container slots).
    fn build_drop_targets(&self) -> Vec<DropTargetInfo> {
        fn fallback_area(x: u16, y: u16, width: u16, rows: usize) -> Rect {
            Rect::new(x, y, width, rows.max(1).min(u16::MAX as usize) as u16)
        }

        let lists = self.lock_lists();
        let mut targets = Vec::new();
        let left_area = {
            let rect = self.layout_left.get();
            if rect.is_empty() {
                fallback_area(0, 0, 30, lists.left_list.len())
            } else {
                rect
            }
        };
        let right_area = {
            let rect = self.layout_right.get();
            if rect.is_empty() {
                fallback_area(40, 0, 30, lists.right_list.len())
            } else {
                rect
            }
        };

        // Left list items (or empty container slot) as targets
        if lists.left_list.is_empty() {
            targets.push(DropTargetInfo::new(
                EMPTY_LEFT_TARGET_ID,
                "Left: (empty list)".to_string(),
                Rect::new(left_area.x, left_area.y, left_area.width.max(1), 1),
            ));
        } else {
            for (i, item) in lists.left_list.iter().enumerate() {
                targets.push(DropTargetInfo::new(
                    WidgetId(item.id as u64),
                    format!("Left: {}", item.label),
                    Rect::new(
                        left_area.x,
                        left_area.y.saturating_add(i as u16),
                        left_area.width.max(1),
                        1,
                    ),
                ));
            }
        }

        // Right list items (or empty container slot) as targets
        if lists.right_list.is_empty() {
            targets.push(DropTargetInfo::new(
                EMPTY_RIGHT_TARGET_ID,
                "Right: (empty list)".to_string(),
                Rect::new(right_area.x, right_area.y, right_area.width.max(1), 1),
            ));
        } else {
            for (i, item) in lists.right_list.iter().enumerate() {
                targets.push(DropTargetInfo::new(
                    WidgetId(item.id as u64),
                    format!("Right: {}", item.label),
                    Rect::new(
                        right_area.x,
                        right_area.y.saturating_add(i as u16),
                        right_area.width.max(1),
                        1,
                    ),
                ));
            }
        }

        targets
    }
}

impl Screen for DragDropDemo {
    type Message = Event;

    fn update(&mut self, event: &Event) -> Cmd<Self::Message> {
        if let Event::Focus(focused) = event {
            self.focus_manager.borrow_mut().apply_host_focus(*focused);
            return Cmd::None;
        }
        if let Event::Mouse(me) = event {
            self.handle_mouse(me.kind, me.x, me.y);
            return Cmd::None;
        }

        // In keyboard drag mode, handle drag events first
        if self.mode == DemoMode::KeyboardDrag && self.handle_keyboard_drag(event) {
            return Cmd::None;
        }

        if let Event::Key(KeyEvent {
            code,
            kind: KeyEventKind::Press,
            modifiers,
            ..
        }) = event
        {
            match (code, modifiers.contains(Modifiers::SHIFT)) {
                // Mode navigation
                (KeyCode::Tab, false) => self.enter_mode(self.mode.next()),
                (KeyCode::Tab, true) | (KeyCode::BackTab, _) => self.enter_mode(self.mode.prev()),

                // List navigation
                (KeyCode::Up | KeyCode::Char('k'), _) => self.select_up(),
                (KeyCode::Down | KeyCode::Char('j'), _) => self.select_down(),
                (KeyCode::Left | KeyCode::Char('h'), _)
                    if matches!(self.mode, DemoMode::CrossContainer | DemoMode::KeyboardDrag) =>
                {
                    self.switch_list();
                }
                (KeyCode::Right | KeyCode::Char('l'), _)
                    if matches!(self.mode, DemoMode::CrossContainer | DemoMode::KeyboardDrag) =>
                {
                    self.switch_list();
                }

                // Reorder within list (sortable mode)
                (KeyCode::Char('K'), true) | (KeyCode::Char('u'), _)
                    if self.mode == DemoMode::SortableList =>
                {
                    self.move_item_up();
                }
                (KeyCode::Char('J'), true) | (KeyCode::Char('d'), _)
                    if self.mode == DemoMode::SortableList =>
                {
                    self.move_item_down();
                }

                // Transfer between lists (cross-container mode)
                (KeyCode::Enter, false) if self.mode == DemoMode::CrossContainer => {
                    self.transfer_item();
                }

                _ => {}
            }
            self.normalize_selection();
        }

        Cmd::None
    }

    fn tick(&mut self, tick_count: u64) {
        self.tick_count = tick_count;
        self.keyboard_drag.tick();

        // Clear old announcements
        if self.announcements.len() > 3 {
            self.announcements.remove(0);
        }
    }

    fn view(&self, frame: &mut Frame, area: Rect) {
        if area.height < 4 || area.width < 12 {
            self.layout_tabs.set(Rect::default());
            self.layout_left.set(Rect::default());
            self.layout_right.set(Rect::default());
            self.sync_focus_manager();
            Paragraph::new("Drag & Drop needs a little more space.")
                .style(theme::muted())
                .render(area, frame);
            return;
        }

        // Layout: mode tabs + content + optional instructions row.
        let show_instructions = area.height >= 7;
        let rows = if show_instructions {
            let instruction_height = if area.height >= 11 { 3 } else { 2 };
            Flex::vertical()
                .constraints([
                    Constraint::Fixed(1),
                    Constraint::Min(3),
                    Constraint::Fixed(instruction_height),
                ])
                .split(area)
        } else {
            Flex::vertical()
                .constraints([Constraint::Fixed(1), Constraint::Min(1)])
                .split(area)
        };

        self.layout_tabs.set(rows[0]);
        self.render_mode_tabs(frame, rows[0]);

        match self.mode {
            DemoMode::SortableList => self.render_sortable_list(frame, rows[1]),
            DemoMode::CrossContainer => self.render_cross_container(frame, rows[1]),
            DemoMode::KeyboardDrag => self.render_keyboard_drag(frame, rows[1]),
        }

        if show_instructions {
            self.render_instructions(frame, rows[2]);
        }

        if let Some((ref drag_state, _)) = self.mouse_drag {
            let preview = DragPreview::with_config(
                drag_state,
                DragPreviewConfig::default().with_border().with_size(22, 3),
            );
            preview.render(area, frame);
        }

        self.sync_focus_manager();
        self.focus_manager.borrow().sync_to_frame(frame);
    }

    fn keybindings(&self) -> Vec<HelpEntry> {
        let mut bindings = vec![
            HelpEntry {
                key: "Tab",
                action: "Next mode",
            },
            HelpEntry {
                key: "j/k",
                action: "Navigate list",
            },
        ];

        bindings.push(HelpEntry {
            key: "Click",
            action: "Select item",
        });
        bindings.push(HelpEntry {
            key: "Scroll",
            action: "Navigate list",
        });

        match self.mode {
            DemoMode::SortableList => {
                bindings.push(HelpEntry {
                    key: "u/d",
                    action: "Move item up/down",
                });
            }
            DemoMode::CrossContainer => {
                bindings.push(HelpEntry {
                    key: "h/l",
                    action: "Switch list",
                });
                bindings.push(HelpEntry {
                    key: "Enter",
                    action: "Transfer item",
                });
            }
            DemoMode::KeyboardDrag => {
                bindings.push(HelpEntry {
                    key: "Space",
                    action: "Pick up/Drop",
                });
                bindings.push(HelpEntry {
                    key: "Esc",
                    action: "Cancel drag",
                });
            }
        }

        bindings
    }

    fn title(&self) -> &'static str {
        "Drag & Drop"
    }

    fn tab_label(&self) -> &'static str {
        "DnD"
    }
}

impl DragDropDemo {
    fn render_mode_tabs(&self, frame: &mut Frame, area: Rect) {
        let modes = [
            DemoMode::SortableList,
            DemoMode::CrossContainer,
            DemoMode::KeyboardDrag,
        ];

        let mut text = String::new();
        for (i, mode) in modes.iter().enumerate() {
            if i > 0 {
                text.push_str(" | ");
            }
            if *mode == self.mode {
                text.push_str(&format!("[{}]", mode.label()));
            } else {
                text.push_str(&format!(" {} ", mode.label()));
            }
        }

        let style = Style::new()
            .fg(theme::screen_accent::DASHBOARD)
            .attrs(StyleFlags::BOLD);
        Paragraph::new(text).style(style).render(area, frame);
    }

    fn render_sortable_list(&self, frame: &mut Frame, area: Rect) {
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Sortable List")
            .title_alignment(Alignment::Center)
            .style(theme::content_border());
        let inner = block.inner(area);
        block.render(area, frame);

        self.layout_left.set(inner);
        self.layout_right.set(Rect::default());

        if inner.is_empty() {
            return;
        }

        // Only show the left list in sortable mode
        let lists = self.lock_lists();
        self.render_list(
            &lists.left_list,
            lists.selected_index,
            inner,
            frame,
            true,
            FOCUS_ID_DND_LEFT,
            "Sortable List",
            None,
        );
    }

    fn render_cross_container(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            self.layout_left.set(Rect::default());
            self.layout_right.set(Rect::default());
            return;
        }

        let stacked = area.width < 56 || area.height < 10;
        let (left_area, right_area) = if stacked {
            let rows = Flex::vertical()
                .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
                .split(area);
            (rows[0], rows[1])
        } else {
            let cols = Flex::horizontal()
                .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
                .split(area);
            (cols[0], cols[1])
        };

        let lists = self.lock_lists();

        // Left panel
        let left_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Source List")
            .style(if lists.focused_list == 0 {
                Style::new().fg(theme::accent::PRIMARY)
            } else {
                theme::content_border()
            });
        let left_inner = left_block.inner(left_area);
        left_block.render(left_area, frame);

        // Right panel
        let right_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Target List")
            .style(if lists.focused_list == 1 {
                Style::new().fg(theme::accent::PRIMARY)
            } else {
                theme::content_border()
            });
        let right_inner = right_block.inner(right_area);
        right_block.render(right_area, frame);

        self.layout_left.set(left_inner);
        self.layout_right.set(right_inner);
        self.render_list(
            &lists.left_list,
            lists.selected_index,
            left_inner,
            frame,
            lists.focused_list == 0,
            FOCUS_ID_DND_LEFT,
            "Source List",
            None,
        );
        self.render_list(
            &lists.right_list,
            lists.selected_index,
            right_inner,
            frame,
            lists.focused_list == 1,
            FOCUS_ID_DND_RIGHT,
            "Target List",
            None,
        );
    }

    fn render_keyboard_drag(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            self.layout_left.set(Rect::default());
            self.layout_right.set(Rect::default());
            return;
        }

        let (lists_area, status_area) = if area.height >= 6 {
            let rows = Flex::vertical()
                .constraints([Constraint::Min(3), Constraint::Fixed(3)])
                .split(area);
            (rows[0], Some(rows[1]))
        } else {
            (area, None)
        };

        let stacked = lists_area.width < 56 || lists_area.height < 8;
        let (left_area, right_area) = if stacked {
            let rows = Flex::vertical()
                .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
                .split(lists_area);
            (rows[0], rows[1])
        } else {
            let cols = Flex::horizontal()
                .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
                .split(lists_area);
            (cols[0], cols[1])
        };

        let lists = self.lock_lists();

        // Left panel
        let left_highlight = self.keyboard_drag.is_active() && lists.focused_list == 0;
        let left_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("List A")
            .style(if left_highlight {
                Style::new().fg(theme::accent::SUCCESS)
            } else if lists.focused_list == 0 {
                Style::new().fg(theme::accent::PRIMARY)
            } else {
                theme::content_border()
            });
        let left_inner = left_block.inner(left_area);
        left_block.render(left_area, frame);

        // Right panel
        let right_highlight = self.keyboard_drag.is_active() && lists.focused_list == 1;
        let right_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("List B")
            .style(if right_highlight {
                Style::new().fg(theme::accent::SUCCESS)
            } else if lists.focused_list == 1 {
                Style::new().fg(theme::accent::PRIMARY)
            } else {
                theme::content_border()
            });
        let right_inner = right_block.inner(right_area);
        right_block.render(right_area, frame);

        let left_slots = lists.left_list.len().max(1);
        let selected_kb_target = self
            .keyboard_drag
            .state()
            .and_then(|s| s.selected_target_index);
        let left_kb_target = selected_kb_target.filter(|&idx| idx < left_slots);
        let right_kb_target = selected_kb_target
            .filter(|&idx| idx >= left_slots)
            .map(|idx| idx - left_slots);

        self.layout_left.set(left_inner);
        self.layout_right.set(right_inner);
        self.render_list(
            &lists.left_list,
            lists.selected_index,
            left_inner,
            frame,
            lists.focused_list == 0,
            FOCUS_ID_DND_LEFT,
            "List A",
            left_kb_target,
        );
        self.render_list(
            &lists.right_list,
            lists.selected_index,
            right_inner,
            frame,
            lists.focused_list == 1,
            FOCUS_ID_DND_RIGHT,
            "List B",
            right_kb_target,
        );
        drop(lists);

        // Drag status and announcements
        if let Some(status_area) = status_area {
            self.render_drag_status(frame, status_area);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_list(
        &self,
        items: &[DragItem],
        selected_index: usize,
        area: Rect,
        frame: &mut Frame,
        is_focused: bool,
        list_a11y_id: u64,
        list_name: &str,
        kb_drop_target_row: Option<usize>,
    ) {
        if area.is_empty() {
            return;
        }

        // Keep focus on the List container only when empty; otherwise delegate
        // active-descendant focus to the selected ListItem via `finish_a11y()`.
        let list_state = A11yState {
            focused: is_focused && items.is_empty(),
            ..Default::default()
        };
        let list_node = A11yNodeInfo::new(list_a11y_id, A11yRole::List, area)
            .with_name(list_name)
            .with_state(list_state);
        let mut child_nodes = Vec::with_capacity(items.len());

        if items.is_empty() {
            let is_target = kb_drop_target_row == Some(0);
            let label = if is_target {
                "» [drop here]"
            } else {
                "  (empty)"
            };
            let style = if is_target {
                Style::new()
                    .fg(theme::accent::SUCCESS)
                    .attrs(StyleFlags::BOLD)
                    .bg(theme::alpha::SURFACE)
            } else {
                theme::muted()
            };
            Paragraph::new(label)
                .style(style)
                .render(Rect::new(area.x, area.y, area.width, 1), frame);
        }

        for (i, item) in items.iter().enumerate() {
            if i as u16 >= area.height {
                break;
            }

            let is_selected = is_focused && i == selected_index;
            let is_kb_target = kb_drop_target_row == Some(i);
            let is_kb_dragging = self.keyboard_drag.is_active()
                && self
                    .keyboard_drag
                    .state()
                    .map(|s| s.source_id == WidgetId(item.id as u64))
                    .unwrap_or(false);
            let is_mouse_dragging = self
                .mouse_drag
                .as_ref()
                .is_some_and(|(_, origin)| origin.item_id == item.id);
            let is_dragging = is_kb_dragging || is_mouse_dragging;

            let row_area = Rect::new(area.x, area.y + i as u16, area.width, 1);

            let item_a11y_id = A11Y_ID_DND_ITEM_BASE + item.id as u64;
            let item_state = A11yState {
                selected: is_selected,
                focused: is_selected,
                ..Default::default()
            };
            child_nodes.push(
                A11yNodeInfo::new(item_a11y_id, A11yRole::ListItem, row_area)
                    .with_name(item.label.clone())
                    .with_state(item_state),
            );

            let prefix = if is_kb_target {
                "» "
            } else if is_dragging {
                "  "
            } else if is_selected {
                "> "
            } else {
                "  "
            };

            let text = format!("{}{}", prefix, item.label);
            let style = if is_kb_target {
                Style::new()
                    .fg(theme::accent::SUCCESS)
                    .attrs(StyleFlags::BOLD)
                    .bg(theme::alpha::SURFACE)
            } else if is_dragging {
                Style::new()
                    .fg(theme::fg::MUTED)
                    .attrs(StyleFlags::DIM | StyleFlags::ITALIC)
            } else if is_selected {
                Style::new()
                    .fg(item.color)
                    .attrs(StyleFlags::BOLD)
                    .bg(theme::alpha::SURFACE)
            } else {
                Style::new().fg(item.color)
            };

            Paragraph::new(text).style(style).render(row_area, frame);
        }

        frame.with_a11y_scope(list_node, |frame| {
            for child in child_nodes {
                frame.push_a11y(child);
            }
        });
    }

    fn render_drag_status(&self, frame: &mut Frame, area: Rect) {
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Drag Status")
            .style(theme::content_border());
        let inner = block.inner(area);
        block.render(area, frame);

        if inner.is_empty() {
            return;
        }

        let status = if self.keyboard_drag.is_active() {
            let mode = match self.keyboard_drag.mode() {
                KeyboardDragMode::Holding => "Holding item",
                KeyboardDragMode::Navigating => "Navigating targets",
                KeyboardDragMode::Inactive => "Inactive",
            };
            format!("Mode: {} | Press Enter to drop, Esc to cancel", mode)
        } else {
            "Press Space/Enter on an item to start dragging".to_string()
        };

        let style = if self.keyboard_drag.is_active() {
            Style::new().fg(theme::accent::SUCCESS)
        } else {
            Style::new().fg(theme::fg::MUTED)
        };

        Paragraph::new(status).style(style).render(inner, frame);
    }

    fn render_instructions(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }
        Rule::new()
            .title("Instructions")
            .title_alignment(Alignment::Left)
            .style(theme::muted())
            .render(Rect::new(area.x, area.y, area.width, 1), frame);

        let instructions = match self.mode {
            DemoMode::SortableList => {
                "Use j/k to navigate, u/d to reorder items within the list.\n\
                 This simulates a sortable list where items can be moved up/down."
            }
            DemoMode::CrossContainer => {
                "Use h/l to switch between lists, j/k to navigate, Enter to transfer.\n\
                 This demonstrates dragging items between different containers."
            }
            DemoMode::KeyboardDrag => {
                "Press Space/Enter to pick up an item, arrows to navigate targets, Enter to drop.\n\
                 Escape cancels the drag. Fully keyboard-accessible drag-and-drop!"
            }
        };

        let text_area = Rect::new(
            area.x,
            area.y + 1,
            area.width,
            area.height.saturating_sub(1),
        );
        if text_area.is_empty() {
            return;
        }
        Paragraph::new(instructions)
            .style(Style::new().fg(theme::fg::SECONDARY))
            .render(text_area, frame);
    }
}

impl DragDropDemo {
    fn handle_mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        let tabs = self.layout_tabs.get();
        let left = self.layout_left.get();
        let right = self.layout_right.get();

        match kind {
            MouseEventKind::Down(MouseButton::Left) => {
                self.mouse_press = None;
                self.mouse_drag = None;
                if tabs.contains(x, y) {
                    // Click on mode tabs — match rendered "[Label]" / " Label " segments + " | " separators.
                    let rel_x = x.saturating_sub(tabs.x);
                    let tab0_end = DemoMode::SortableList.label().len() as u16 + 2;
                    let tab1_start = tab0_end + 3;
                    let tab1_end = tab1_start + DemoMode::CrossContainer.label().len() as u16 + 2;
                    let tab2_start = tab1_end + 3;
                    let tab2_end = tab2_start + DemoMode::KeyboardDrag.label().len() as u16 + 2;
                    if rel_x < tab0_end {
                        self.enter_mode(DemoMode::SortableList);
                    } else if rel_x >= tab1_start && rel_x < tab1_end {
                        self.enter_mode(DemoMode::CrossContainer);
                    } else if rel_x >= tab2_start && rel_x < tab2_end {
                        self.enter_mode(DemoMode::KeyboardDrag);
                    }
                } else if left.contains(x, y) {
                    // Click in left list — select item and arm mouse drag
                    let row = y.saturating_sub(left.y) as usize;
                    let clicked_id = {
                        let mut lists = self.lock_lists();
                        if self.mode == DemoMode::CrossContainer
                            || self.mode == DemoMode::KeyboardDrag
                        {
                            lists.focused_list = 0;
                        }
                        if let Some(item_id) = lists.left_list.get(row).map(|item| item.id) {
                            lists.selected_index = row;
                            Some(item_id)
                        } else {
                            None
                        }
                    };
                    if let Some(item_id) = clicked_id {
                        self.mouse_press = Some((
                            MouseDragOrigin {
                                list: 0,
                                index: row,
                                item_id,
                            },
                            Position::new(x, y),
                        ));
                    }
                } else if right.contains(x, y) {
                    // Click in right list — select item and arm mouse drag
                    let row = y.saturating_sub(right.y) as usize;
                    let clicked_id = {
                        let mut lists = self.lock_lists();
                        if self.mode == DemoMode::CrossContainer
                            || self.mode == DemoMode::KeyboardDrag
                        {
                            lists.focused_list = 1;
                        }
                        if let Some(item_id) = lists.right_list.get(row).map(|item| item.id) {
                            lists.selected_index = row;
                            Some(item_id)
                        } else {
                            None
                        }
                    };
                    if let Some(item_id) = clicked_id {
                        self.mouse_press = Some((
                            MouseDragOrigin {
                                list: 1,
                                index: row,
                                item_id,
                            },
                            Position::new(x, y),
                        ));
                    }
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => {
                let pos = Position::new(x, y);
                if let Some((ref mut drag_state, _)) = self.mouse_drag {
                    drag_state.update_position(pos);
                } else if let Some((origin, start_pos)) = self.mouse_press {
                    let label = {
                        let lists = self.lock_lists();
                        let src = if origin.list == 0 {
                            &lists.left_list
                        } else {
                            &lists.right_list
                        };
                        src.iter()
                            .find(|it| it.id == origin.item_id)
                            .map(|it| it.label.clone())
                    };
                    if let Some(label) = label {
                        let payload = DragPayload::new(DRAG_ITEM_MIME, label.as_bytes().to_vec())
                            .with_display_text(label);
                        let mut drag_state =
                            DragState::new(WidgetId(origin.item_id as u64), payload, start_pos);
                        drag_state.update_position(pos);
                        self.mouse_drag = Some((drag_state, origin));
                    }
                }
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.mouse_press = None;
                if let Some((drag_state, origin)) = self.mouse_drag.take() {
                    if !left.is_empty() && left.contains(x, y) {
                        let rel_y = y.saturating_sub(left.y);
                        self.apply_mouse_drop(drag_state, origin, 0, rel_y);
                    } else if !right.is_empty() && right.contains(x, y) {
                        let rel_y = y.saturating_sub(right.y);
                        self.apply_mouse_drop(drag_state, origin, 1, rel_y);
                    }
                }
            }
            MouseEventKind::ScrollUp if left.contains(x, y) || right.contains(x, y) => {
                self.select_up();
            }
            MouseEventKind::ScrollDown if left.contains(x, y) || right.contains(x, y) => {
                self.select_down();
            }
            MouseEventKind::Down(MouseButton::Right) => {
                // Right-click in sortable mode: move selected item up
                if self.mode == DemoMode::SortableList && left.contains(x, y) {
                    self.move_item_up();
                }
                // Right-click in cross-container mode: transfer
                if self.mode == DemoMode::CrossContainer
                    && (left.contains(x, y) || right.contains(x, y))
                {
                    self.transfer_item();
                }
            }
            _ => {}
        }
        self.normalize_selection();
        self.sync_focus_manager();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::grapheme_pool::GraphemePool;

    fn press(code: KeyCode) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })
    }

    #[test]
    fn demo_initial_state() {
        let demo = DragDropDemo::new();
        assert_eq!(demo.mode, DemoMode::SortableList);
        assert_eq!(demo.selected_index(), 0);
        assert_eq!(demo.focused_list(), 0);
        assert_eq!(demo.left_list_len(), LIST_SIZE);
        assert_eq!(demo.right_list_len(), LIST_SIZE);
    }

    #[test]
    fn demo_mode_navigation() {
        assert_eq!(DemoMode::SortableList.next(), DemoMode::CrossContainer);
        assert_eq!(DemoMode::CrossContainer.next(), DemoMode::KeyboardDrag);
        assert_eq!(DemoMode::KeyboardDrag.next(), DemoMode::SortableList);

        assert_eq!(DemoMode::SortableList.prev(), DemoMode::KeyboardDrag);
        assert_eq!(DemoMode::KeyboardDrag.prev(), DemoMode::CrossContainer);
        assert_eq!(DemoMode::CrossContainer.prev(), DemoMode::SortableList);
    }

    #[test]
    fn demo_select_navigation() {
        let mut demo = DragDropDemo::new();
        assert_eq!(demo.selected_index(), 0);

        demo.select_down();
        assert_eq!(demo.selected_index(), 1);

        demo.select_down();
        assert_eq!(demo.selected_index(), 2);

        demo.select_up();
        assert_eq!(demo.selected_index(), 1);

        demo.select_up();
        assert_eq!(demo.selected_index(), 0);

        // Wrap around
        demo.select_up();
        assert_eq!(demo.selected_index(), LIST_SIZE - 1);
    }

    #[test]
    fn demo_switch_list() {
        let mut demo = DragDropDemo::new();
        assert_eq!(demo.focused_list(), 0);

        demo.switch_list();
        assert_eq!(demo.focused_list(), 1);

        demo.switch_list();
        assert_eq!(demo.focused_list(), 0);
    }

    #[test]
    fn demo_move_item() {
        let mut demo = DragDropDemo::new();
        let first_item_id = demo.left_item_id(0).unwrap();
        let second_item_id = demo.left_item_id(1).unwrap();

        demo.select_down(); // Select second item
        demo.move_item_up();

        // Items should be swapped
        assert_eq!(demo.left_item_id(0).unwrap(), second_item_id);
        assert_eq!(demo.left_item_id(1).unwrap(), first_item_id);
        assert_eq!(demo.selected_index(), 0);
    }

    #[test]
    fn demo_transfer_item() {
        let mut demo = DragDropDemo::new();
        demo.mode = DemoMode::CrossContainer;
        let left_len = demo.left_list_len();
        let right_len = demo.right_list_len();
        let item_id = demo.left_item_id(0).unwrap();

        demo.transfer_item();

        assert_eq!(demo.left_list_len(), left_len - 1);
        assert_eq!(demo.right_list_len(), right_len + 1);
        assert_eq!(demo.right_last_item_id().unwrap(), item_id);
    }

    #[test]
    fn demo_renders_all_modes() {
        let mut demo = DragDropDemo::new();
        let mut pool = GraphemePool::new();

        for mode in [
            DemoMode::SortableList,
            DemoMode::CrossContainer,
            DemoMode::KeyboardDrag,
        ] {
            demo.mode = mode;
            let mut frame = Frame::new(80, 24, &mut pool);
            demo.view(&mut frame, Rect::new(0, 0, 80, 24));
            // No panic = success
        }
    }

    #[test]
    fn demo_handles_small_terminal() {
        let demo = DragDropDemo::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        demo.view(&mut frame, Rect::new(0, 0, 10, 3));
        // Should show compact fallback message without panic.
    }

    #[test]
    fn demo_build_drop_targets() {
        let demo = DragDropDemo::new();
        let targets = demo.build_drop_targets();
        assert_eq!(targets.len(), LIST_SIZE * 2);
    }

    #[test]
    fn click_left_list_selects_item() {
        let mut demo = DragDropDemo::new();
        demo.layout_left.set(Rect::new(0, 2, 30, 10));
        demo.handle_mouse(MouseEventKind::Down(MouseButton::Left), 10, 5);
        assert_eq!(demo.selected_index(), 3);
    }

    #[test]
    fn click_right_list_in_cross_container_switches_focus() {
        let mut demo = DragDropDemo::new();
        demo.mode = DemoMode::CrossContainer;
        demo.layout_right.set(Rect::new(40, 2, 30, 10));
        assert_eq!(demo.focused_list(), 0);
        demo.handle_mouse(MouseEventKind::Down(MouseButton::Left), 50, 4);
        assert_eq!(demo.focused_list(), 1);
        assert_eq!(demo.selected_index(), 2);
    }

    #[test]
    fn scroll_navigates_list() {
        let mut demo = DragDropDemo::new();
        demo.layout_left.set(Rect::new(0, 0, 30, 10));
        assert_eq!(demo.selected_index(), 0);
        demo.handle_mouse(MouseEventKind::ScrollDown, 10, 5);
        assert_eq!(demo.selected_index(), 1);
        demo.handle_mouse(MouseEventKind::ScrollUp, 10, 5);
        assert_eq!(demo.selected_index(), 0);
    }

    #[test]
    fn right_click_sortable_moves_up() {
        let mut demo = DragDropDemo::new();
        demo.mode = DemoMode::SortableList;
        demo.layout_left.set(Rect::new(0, 0, 30, 10));
        demo.lock_lists().selected_index = 2;
        let original_id = demo.left_item_id(2).unwrap();
        demo.handle_mouse(MouseEventKind::Down(MouseButton::Right), 10, 5);
        assert_eq!(demo.left_item_id(1).unwrap(), original_id);
        assert_eq!(demo.selected_index(), 1);
    }

    #[test]
    fn mouse_move_ignored() {
        let mut demo = DragDropDemo::new();
        demo.layout_left.set(Rect::new(0, 0, 30, 10));
        demo.handle_mouse(MouseEventKind::Moved, 10, 5);
        assert_eq!(demo.selected_index(), 0);
    }

    #[test]
    fn keyboard_drag_start_on_empty_focused_list_is_safe() {
        let mut demo = DragDropDemo::new();
        demo.mode = DemoMode::KeyboardDrag;
        {
            let mut lists = demo.lock_lists();
            lists.left_list.clear();
            lists.focused_list = 0;
            lists.selected_index = 5;
        }

        let _ = demo.update(&press(KeyCode::Char(' ')));

        assert_eq!(demo.selected_index(), 0);
        assert!(
            demo.announcements
                .iter()
                .any(|ann| ann.contains("No items available to drag"))
        );
    }

    #[test]
    fn transfer_item_from_single_item_list_resets_selection() {
        let mut demo = DragDropDemo::new();
        demo.mode = DemoMode::CrossContainer;
        {
            let mut lists = demo.lock_lists();
            lists.left_list = vec![DragItem::new(99, "Only", theme::accent::PRIMARY.into())];
            lists.right_list.clear();
            lists.focused_list = 0;
            lists.selected_index = 0;
        }

        demo.transfer_item();

        assert_eq!(demo.left_list_len(), 0);
        assert_eq!(demo.selected_index(), 0);
    }

    #[test]
    fn keyboard_targets_follow_rendered_list_layouts() {
        let demo = DragDropDemo::new();
        demo.layout_left.set(Rect::new(2, 4, 24, 8));
        demo.layout_right.set(Rect::new(2, 13, 24, 8));

        let targets = demo.build_drop_targets();
        let left_first = &targets[0];
        let right_first = &targets[demo.left_list_len()];

        assert_eq!(left_first.bounds.x, 2);
        assert_eq!(left_first.bounds.y, 4);
        assert_eq!(left_first.bounds.width, 24);
        assert_eq!(right_first.bounds.x, 2);
        assert_eq!(right_first.bounds.y, 13);
        assert_eq!(right_first.bounds.width, 24);
    }
}
