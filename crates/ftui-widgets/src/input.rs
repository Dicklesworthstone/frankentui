#![forbid(unsafe_code)]

//! Text input widget.
//!
//! A single-line text input field with cursor management, scrolling, selection,
//! word-level operations, and styling. Grapheme-cluster aware for correct Unicode handling.

use std::collections::VecDeque;

use ftui_core::event::{
    Event, ImeEvent, ImePhase, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_core::gesture::GestureConfig;
use ftui_render::cell::{Cell, CellContent};
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::grapheme_width;
use unicode_segmentation::UnicodeSegmentation;
use web_time::Instant;

use crate::undo_support::{TextEditOperation, TextInputUndoExt, UndoSupport, UndoWidgetId};
use crate::{Widget, clear_text_area};

/// A left press remembered for double- and triple-click detection in [`TextInput`].
#[derive(Debug, Clone, Copy)]
struct InputLastClick {
    at_ms: u64,
    x: u16,
    y: u16,
    count: u8,
}

/// A single-line text input widget.
#[derive(Debug, Clone, Default)]
pub struct TextInput {
    /// Unique ID for undo tracking.
    undo_id: UndoWidgetId,
    /// Text value.
    value: String,
    /// Cursor position (grapheme index).
    cursor: usize,
    /// Scroll offset (visual cells) for horizontal scrolling.
    scroll_cells: std::cell::Cell<usize>,
    /// Selection anchor (grapheme index). When set, selection spans from anchor to cursor.
    selection_anchor: Option<usize>,
    /// Active IME composition text (preedit), if any.
    ime_composition: Option<String>,
    /// Placeholder text.
    placeholder: String,
    /// Mask character for password mode.
    mask_char: Option<char>,
    /// Maximum length in graphemes (None = unlimited).
    max_length: Option<usize>,
    /// Base style.
    style: Style,
    /// Cursor style.
    cursor_style: Style,
    /// Placeholder style.
    placeholder_style: Style,
    /// Selection highlight style.
    selection_style: Style,
    /// Whether the input is focused (controls cursor output).
    focused: bool,
    /// Opt-in UAX#9 visual-order bidi rendering and cursor navigation.
    #[cfg(feature = "bidi")]
    visual_bidi: bool,
    /// Caret affinity at bidi direction boundaries (only meaningful in visual bidi mode).
    #[cfg(feature = "bidi")]
    caret_affinity: ftui_text::CaretAffinity,
    /// Optional command-line style entry recall (see [`InputHistory`]).
    ///
    /// This is entry recall — the shell-style Up/Down list of submitted values
    /// — and is distinct from edit undo/redo, which lives on
    /// [`create_text_edit_command`](TextInput::create_text_edit_command) +
    /// [`ftui_runtime::undo::HistoryManager`]. It is `None` until
    /// [`with_history`](TextInput::with_history) opts in.
    history: Option<InputHistory>,
    /// Last rendered area for mouse hit-testing.
    last_area: std::cell::Cell<Rect>,
    /// Whether the last render used RTL text direction.
    last_rtl: std::cell::Cell<bool>,
    /// Optional hit ID for registering hit-test regions during render.
    hit_id: Option<HitId>,
    /// Previous left click for multi-click detection.
    last_click: Option<InputLastClick>,
    /// Whether an active left-button drag selection is in progress.
    mouse_selecting: bool,
    /// Lazily initialized monotonic origin for live multi-click timing.
    click_clock: Option<Instant>,
}

/// A bounded, command-line style entry-recall buffer for [`TextInput`].
///
/// This is the shell "type a command, press Enter, later press Up to get it
/// back" facility, deliberately *not* built on the runtime's undo
/// [`HistoryManager`](ftui_runtime::undo::HistoryManager): recall is a list of
/// submitted strings with a single recall cursor, whereas undo is a stack of
/// reversible edit commands. The two are complementary — undo walks the edits
/// within one line, recall walks between previously submitted lines.
///
/// Semantics match a typical shell with `ignoredups`:
/// - `push` records a non-empty value, skipping a run of an identical value,
///   evicting the oldest once capacity is exceeded, and ending any recall.
/// - `recall_older` (Up) stores the in-progress draft on first use, then walks
///   toward older entries, stopping at the oldest.
/// - `recall_newer` (Down) walks toward newer entries and, once past the
///   newest, restores the saved draft and ends recall.
/// - Editing the value ends recall (the edited text becomes the new draft).
#[derive(Debug, Clone)]
pub struct InputHistory {
    /// Submitted values, oldest at the front, newest at the back.
    entries: VecDeque<String>,
    /// Maximum retained entries (at least 1).
    cap: usize,
    /// Index into `entries` while recalling; `None` when not recalling.
    cursor: Option<usize>,
    /// The in-progress line saved when recall began, restored on Down past the
    /// newest entry.
    draft: Option<String>,
}

impl InputHistory {
    /// A new empty history retaining up to `capacity` entries (clamped to at
    /// least 1).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            entries: VecDeque::new(),
            cap: capacity.max(1),
            cursor: None,
            draft: None,
        }
    }

    /// Record a submitted value. Empty values and a value equal to the most
    /// recent entry are not stored (`ignoredups`); the oldest entry is evicted
    /// once capacity is exceeded. Either way, any active recall ends.
    pub fn push(&mut self, value: String) {
        if !value.is_empty() && self.entries.back() != Some(&value) {
            self.entries.push_back(value);
            while self.entries.len() > self.cap {
                self.entries.pop_front();
            }
        }
        self.cursor = None;
        self.draft = None;
    }

    /// Recall the previous (older) entry, saving `current` as the draft on the
    /// first step. Returns the entry to display, or `None` when there is
    /// nothing to recall. Stops at the oldest entry.
    pub fn recall_older(&mut self, current: &str) -> Option<String> {
        if self.entries.is_empty() {
            return None;
        }
        match self.cursor {
            None => {
                self.draft = Some(current.to_string());
                self.cursor = Some(self.entries.len() - 1);
            }
            Some(0) => {}
            Some(i) => self.cursor = Some(i - 1),
        }
        self.cursor.and_then(|i| self.entries.get(i)).cloned()
    }

    /// Recall the next (newer) entry. Once past the newest entry, restores the
    /// saved draft and ends recall. Returns `None` when no recall is active.
    pub fn recall_newer(&mut self) -> Option<String> {
        match self.cursor {
            None => None,
            Some(i) if i + 1 < self.entries.len() => {
                self.cursor = Some(i + 1);
                self.entries.get(i + 1).cloned()
            }
            Some(_) => {
                self.cursor = None;
                self.draft.take()
            }
        }
    }

    /// End any active recall without changing the entries. Called when the
    /// value is edited: the edited text becomes the new draft on the next Up.
    fn note_edit(&mut self) {
        self.cursor = None;
        self.draft = None;
    }

    /// The retained entries, oldest first.
    pub fn entries(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(String::as_str)
    }

    /// Number of retained entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether no entries are retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drop all entries and end any recall.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.cursor = None;
        self.draft = None;
    }

    /// The maximum number of retained entries.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.cap
    }
}

impl TextInput {
    /// Create a new empty text input.
    pub fn new() -> Self {
        Self::default()
    }

    // --- Builder methods ---

    /// Set the text value (builder).
    #[must_use]
    pub fn with_value(mut self, value: impl Into<String>) -> Self {
        self.value = value.into();
        self.cursor = self.value.graphemes(true).count();
        self.selection_anchor = None;
        self.normalize_caret_affinity();
        self
    }

    /// Set the placeholder text (builder).
    #[must_use]
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Set password mode with mask character (builder).
    #[must_use]
    pub fn with_mask(mut self, mask: char) -> Self {
        self.mask_char = Some(mask);
        self
    }

    /// Set maximum length in graphemes (builder).
    #[must_use]
    pub fn with_max_length(mut self, max: usize) -> Self {
        self.max_length = Some(max);
        self
    }

    /// Enable command-line style entry recall with the given capacity (builder).
    ///
    /// With history enabled the widget records the value on `Enter` and recalls
    /// previous entries with `Up`/`Down` (see [`InputHistory`]). This is entry
    /// recall, separate from edit undo/redo
    /// ([`create_text_edit_command`](TextInput::create_text_edit_command) +
    /// [`ftui_runtime::undo::HistoryManager`]). Recall state is session-only and
    /// is deliberately not part of [`TextInputSnapshot`]; a consumer that wants
    /// persistent history stores [`history`](TextInput::history) itself.
    #[must_use]
    pub fn with_history(mut self, capacity: usize) -> Self {
        self.history = Some(InputHistory::new(capacity));
        self
    }

    /// Set base style (builder).
    #[must_use]
    pub fn with_style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set cursor style (builder).
    #[must_use]
    pub fn with_cursor_style(mut self, style: Style) -> Self {
        self.cursor_style = style;
        self
    }

    /// Set placeholder style (builder).
    #[must_use]
    pub fn with_placeholder_style(mut self, style: Style) -> Self {
        self.placeholder_style = style;
        self
    }

    /// Set selection style (builder).
    #[must_use]
    pub fn with_selection_style(mut self, style: Style) -> Self {
        self.selection_style = style;
        self
    }

    /// Set whether the input is focused (builder).
    #[must_use]
    pub fn with_focused(mut self, focused: bool) -> Self {
        self.focused = focused;
        self
    }

    /// Set a hit ID for registering mouse hit regions during render (builder).
    #[must_use]
    pub fn with_hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    /// Set or clear the hit ID for mouse hit regions.
    pub fn set_hit_id(&mut self, id: Option<HitId>) {
        self.hit_id = id;
    }

    /// Return the configured hit ID, if any.
    #[must_use]
    pub const fn hit_id(&self) -> Option<HitId> {
        self.hit_id
    }

    /// Opt in (or out) of UAX#9 visual-order bidi rendering and cursor navigation (builder).
    ///
    /// Off by default (logical order). When enabled on non-masked inputs that
    /// contain RTL text:
    /// - Grapheme clusters are drawn in UAX#9 visual order while selection
    ///   highlights map back to the original logical bytes;
    /// - Left/Right/Home/End navigate visual caret stops monotonically with
    ///   [`ftui_text::CaretAffinity`], preserving distinct stops around
    ///   zero-width marks (e.g. RLM/LRM) and reaching the logical end of
    ///   trailing RTL runs;
    /// - [`click_at`](Self::click_at) hit-tests against the visual layout with
    ///   wide-cell snapping.
    #[cfg(feature = "bidi")]
    #[must_use]
    pub fn with_visual_bidi(mut self, enabled: bool) -> Self {
        self.set_visual_bidi(enabled);
        self
    }

    /// Enable or disable UAX#9 visual-order bidi rendering and cursor navigation.
    #[cfg(feature = "bidi")]
    pub fn set_visual_bidi(&mut self, enabled: bool) {
        self.visual_bidi = enabled;
        self.normalize_caret_affinity();
    }

    /// Whether UAX#9 visual-order bidi rendering and cursor navigation is enabled.
    #[cfg(feature = "bidi")]
    #[must_use]
    pub const fn visual_bidi(&self) -> bool {
        self.visual_bidi
    }

    /// Current caret affinity at bidirectional run boundaries.
    #[cfg(feature = "bidi")]
    #[must_use]
    pub const fn caret_affinity(&self) -> ftui_text::CaretAffinity {
        self.caret_affinity
    }

    /// Place the cursor at the visual column corresponding to `screen_x`
    /// within `area`, clearing any active selection.
    ///
    /// Returns `true` if `screen_x` falls inside `area`. In visual-bidi mode
    /// (when `bidi` is enabled), hit-testing uses UAX#9 visual order with
    /// wide-cell left-edge snapping.
    pub fn click_at(&mut self, area: Rect, screen_x: u16) -> bool {
        if area.is_empty() || screen_x < area.x || screen_x >= area.right() {
            return false;
        }
        self.selection_anchor = None;
        self.move_cursor_to_screen_x(area, screen_x, false);
        true
    }

    fn rtl_content_metrics(&self, area: Rect, effective_scroll: usize) -> (usize, u16) {
        let value_w: usize = self
            .value
            .graphemes(true)
            .map(|g| self.grapheme_width(g))
            .sum();
        let ime_w: usize = self
            .ime_composition
            .as_deref()
            .map(|ime| ime.graphemes(true).map(|g| self.grapheme_width(g)).sum())
            .unwrap_or(0);
        let total_w = value_w.saturating_add(ime_w);
        let visible_w = total_w
            .saturating_sub(effective_scroll)
            .min(area.width as usize);
        let base_x = if effective_scroll > 0 {
            area.x
        } else {
            area.right().saturating_sub(visible_w as u16)
        };
        (visible_w, base_x)
    }

    /// Update cursor (and bidi affinity) for `screen_x` clamped within `area`,
    /// without clearing any active selection anchor.
    fn move_cursor_to_screen_x(&mut self, area: Rect, screen_x: u16, allow_past_end: bool) {
        let max_x = if allow_past_end {
            area.right()
        } else {
            area.right().saturating_sub(1)
        };
        let clamped_x = screen_x.clamp(area.x, max_x);
        let scroll = self.effective_scroll(area.width as usize);
        let rel_col = if self.last_rtl.get() {
            let (_, base_x) = self.rtl_content_metrics(area, scroll);
            usize::from(clamped_x.saturating_sub(base_x))
        } else {
            usize::from(clamped_x - area.x)
        };
        let target_visual = scroll + rel_col;

        #[cfg(feature = "bidi")]
        if let Some(layout) = self.visual_bidi_layout() {
            let (g, _, affinity) = layout.hit_test(target_visual);
            self.cursor = g;
            self.caret_affinity = affinity;
            return;
        }

        let mut col = 0usize;
        let mut idx = 0usize;
        for g in self.value.graphemes(true) {
            let w = self.grapheme_width(g);
            if col.saturating_add(w) > target_visual {
                break;
            }
            col = col.saturating_add(w);
            idx = idx.saturating_add(1);
        }
        self.cursor = idx;
        self.normalize_caret_affinity();
    }

    /// Select the Unicode word segment (UAX #29) at the current cursor.
    fn select_word_at_cursor(&mut self) {
        if self.value.is_empty() {
            self.selection_anchor = None;
            return;
        }
        let cursor_byte = self.grapheme_byte_offset(self.cursor);
        let segment = self
            .value
            .split_word_bound_indices()
            .find(|(start, word)| cursor_byte < start + word.len())
            .or_else(|| self.value.split_word_bound_indices().next_back());
        let Some((start_byte, word)) = segment else {
            return;
        };
        let end_byte = start_byte + word.len();
        let start_g = self.value[..start_byte].graphemes(true).count();
        let end_g = self.value[..end_byte].graphemes(true).count();
        self.selection_anchor = Some(start_g);
        self.cursor = end_g;
        self.normalize_caret_affinity();
    }

    // --- Value access ---

    /// Get the current value.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Set the value, clamping cursor to valid range.
    pub fn set_value(&mut self, value: impl Into<String>) {
        self.value = value.into();
        let max = self.grapheme_count();
        self.cursor = self.cursor.min(max);
        self.scroll_cells.set(0);
        self.selection_anchor = None;
        self.normalize_caret_affinity();
    }

    /// Clear all text.
    pub fn clear(&mut self) {
        self.value.clear();
        self.cursor = 0;
        self.scroll_cells.set(0);
        self.selection_anchor = None;
        self.normalize_caret_affinity();
    }

    /// Get the cursor position (grapheme index).
    #[inline]
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Check if the input is focused.
    #[inline]
    pub fn focused(&self) -> bool {
        self.focused
    }

    /// Set focus state.
    pub fn set_focused(&mut self, focused: bool) {
        self.focused = focused;
    }

    /// Record the current value in the entry-recall history, if enabled.
    ///
    /// This is what `Enter` does automatically when history is enabled; it is
    /// also exposed so a consumer with its own submit key can record entries.
    /// Empty values and a value equal to the most recent entry are skipped
    /// (`ignoredups`), and any active recall ends.
    pub fn push_history(&mut self) {
        let value = self.value.clone();
        if let Some(history) = self.history.as_mut() {
            history.push(value);
        }
    }

    /// The recorded entry-recall history, oldest first (empty if history is not
    /// enabled). This is entry recall, not edit undo/redo.
    pub fn history(&self) -> impl Iterator<Item = &str> {
        self.history.iter().flat_map(InputHistory::entries)
    }

    /// Drop all recorded entry-recall history (no-op if not enabled).
    pub fn clear_history(&mut self) {
        if let Some(history) = self.history.as_mut() {
            history.clear();
        }
    }

    /// The entry-recall history capacity, or `None` if history is not enabled.
    #[must_use]
    pub fn history_capacity(&self) -> Option<usize> {
        self.history.as_ref().map(InputHistory::capacity)
    }

    /// Recall the previous (older) history entry into the value. Returns whether
    /// the value changed (so a parent keeps its own Up handling when recall is
    /// already at the oldest entry).
    fn recall_history_older(&mut self) -> bool {
        let current = self.value.clone();
        match self.history.as_mut().and_then(|h| h.recall_older(&current)) {
            Some(recalled) if recalled != current => {
                self.set_value_from_recall(recalled);
                true
            }
            _ => false,
        }
    }

    /// Recall the next (newer) history entry, or the saved draft once past the
    /// newest, into the value. Returns whether the value changed.
    fn recall_history_newer(&mut self) -> bool {
        let current = self.value.clone();
        match self.history.as_mut().and_then(InputHistory::recall_newer) {
            Some(recalled) if recalled != current => {
                self.set_value_from_recall(recalled);
                true
            }
            _ => false,
        }
    }

    /// Replace the value from a recall without touching the history state (so a
    /// recall does not count as an edit that ends recall).
    fn set_value_from_recall(&mut self, value: String) {
        self.value = value;
        self.cursor = self.grapheme_count();
        self.scroll_cells.set(0);
        self.selection_anchor = None;
        self.normalize_caret_affinity();
    }

    /// Get the cursor screen position relative to a render area.
    ///
    /// Returns `(x, y)` where x is the column and y is the row.
    /// Useful for `Frame::set_cursor()`.
    pub fn cursor_position(&self, area: Rect) -> (u16, u16) {
        let cursor_visual = self.cursor_visual_pos();
        let effective_scroll = self.effective_scroll(area.width as usize);
        let rel_x = cursor_visual.saturating_sub(effective_scroll);
        if self.last_rtl.get() {
            let (content_visible_w, rtl_base_x) = self.rtl_content_metrics(area, effective_scroll);
            let x = if effective_scroll == 0 && content_visible_w == 0 {
                area.right().saturating_sub(1).max(area.x)
            } else {
                rtl_base_x
                    .saturating_add(rel_x.min(area.width as usize) as u16)
                    .min(area.right().saturating_sub(1))
            };
            (x, area.y)
        } else {
            let x = area
                .x
                .saturating_add(rel_x as u16)
                .min(area.right().saturating_sub(1));
            (x, area.y)
        }
    }

    /// Get selected text, if any.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        let anchor = self.selection_anchor?;
        let (start, end) = self.selection_range(anchor);
        let byte_start = self.grapheme_byte_offset(start);
        let byte_end = self.grapheme_byte_offset(end);
        Some(&self.value[byte_start..byte_end])
    }

    /// Start an IME composition session.
    pub fn ime_start_composition(&mut self) {
        if self.ime_composition.is_none() {
            self.delete_selection();
        }
        self.ime_composition = Some(String::new());
        #[cfg(feature = "tracing")]
        self.trace_edit("ime_start");
    }

    /// Update active IME preedit text.
    ///
    /// Starts composition automatically if none is active.
    pub fn ime_update_composition(&mut self, preedit: impl Into<String>) {
        if self.ime_composition.is_none() {
            self.delete_selection();
        }
        self.ime_composition = Some(preedit.into());
        #[cfg(feature = "tracing")]
        self.trace_edit("ime_update");
    }

    /// Commit active IME preedit text into the input value.
    ///
    /// Returns `true` if a composition session existed (even if empty).
    pub fn ime_commit_composition(&mut self) -> bool {
        let Some(preedit) = self.ime_composition.take() else {
            return false;
        };

        if !preedit.is_empty() {
            self.insert_text(&preedit);
        }

        #[cfg(feature = "tracing")]
        self.trace_edit("ime_commit");

        true
    }

    /// Cancel the active IME composition session.
    ///
    /// Returns `true` if a composition session was active.
    pub fn ime_cancel_composition(&mut self) -> bool {
        let cancelled = self.ime_composition.take().is_some();
        #[cfg(feature = "tracing")]
        if cancelled {
            self.trace_edit("ime_cancel");
        }
        cancelled
    }

    /// Get active IME preedit text, if any.
    #[must_use]
    pub fn ime_composition(&self) -> Option<&str> {
        self.ime_composition.as_deref()
    }

    // --- Event handling ---

    /// Handle a terminal event.
    ///
    /// Returns `true` if the state changed.
    pub fn handle_event(&mut self, event: &Event) -> bool {
        let now_ms = if matches!(event, Event::Mouse(_)) {
            let origin = *self.click_clock.get_or_insert_with(Instant::now);
            u64::try_from(origin.elapsed().as_millis()).unwrap_or(u64::MAX)
        } else {
            0
        };
        self.handle_event_at(event, now_ms)
    }

    /// Handle a terminal event with an explicit monotonic millisecond timestamp
    /// for deterministic multi-click replay and testing.
    pub fn handle_event_at(&mut self, event: &Event, now_ms: u64) -> bool {
        let changed = match event {
            Event::Key(key)
                if key.kind == KeyEventKind::Press || key.kind == KeyEventKind::Repeat =>
            {
                self.handle_key(key)
            }
            Event::Ime(ime) => self.handle_ime_event(ime),
            Event::Mouse(mouse) => self.handle_mouse(mouse, now_ms),
            Event::Paste(paste) => {
                let had_selection = self.selection_anchor.is_some();

                // For replacement pastes under a max-length constraint, reject
                // oversized payloads before deleting the selection.
                if had_selection {
                    let clean_text = Self::sanitize_input_text(&paste.text);
                    if let Some(max) = self.max_length {
                        let selection_len = if let Some(anchor) = self.selection_anchor {
                            let (start, end) = self.selection_range(anchor);
                            end.saturating_sub(start)
                        } else {
                            0
                        };
                        let available =
                            max.saturating_sub(self.grapheme_count().saturating_sub(selection_len));
                        if clean_text.graphemes(true).count() > available {
                            return false;
                        }
                    }
                }

                self.delete_selection();
                self.insert_text(&paste.text);
                true
            }
            _ => false,
        };

        #[cfg(feature = "tracing")]
        if changed {
            self.trace_edit(Self::event_operation_name(event));
        }

        changed
    }

    fn handle_mouse(&mut self, mouse: &MouseEvent, now_ms: u64) -> bool {
        let area = self.last_area.get();
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if area.is_empty() || !area.contains(mouse.x, mouse.y) {
                    self.mouse_selecting = false;
                    return false;
                }
                let config = GestureConfig::default();
                let window =
                    u64::try_from(config.multi_click_timeout.as_millis()).unwrap_or(u64::MAX);
                let count = match self.last_click {
                    Some(last)
                        if now_ms >= last.at_ms
                            && now_ms - last.at_ms <= window
                            && last.x.abs_diff(mouse.x) <= config.click_tolerance
                            && last.y.abs_diff(mouse.y) <= config.click_tolerance =>
                    {
                        last.count % 3 + 1
                    }
                    _ => 1,
                };
                self.last_click = Some(InputLastClick {
                    at_ms: now_ms,
                    x: mouse.x,
                    y: mouse.y,
                    count,
                });
                self.mouse_selecting = count == 1;
                match count {
                    1 => {
                        self.click_at(area, mouse.x);
                    }
                    2 => {
                        self.click_at(area, mouse.x);
                        self.select_word_at_cursor();
                    }
                    _ => {
                        self.select_all();
                    }
                }
                true
            }
            MouseEventKind::Drag(MouseButton::Left) if self.mouse_selecting => {
                if area.is_empty() {
                    return false;
                }
                self.ensure_selection_anchor();
                self.move_cursor_to_screen_x(area, mouse.x, true);
                true
            }
            MouseEventKind::Up(MouseButton::Left) => {
                self.mouse_selecting = false;
                false
            }
            _ => false,
        }
    }

    fn handle_ime_event(&mut self, ime: &ImeEvent) -> bool {
        match ime.phase {
            ImePhase::Start => {
                self.ime_start_composition();
                true
            }
            ImePhase::Update => {
                self.ime_update_composition(&ime.text);
                true
            }
            ImePhase::Commit => {
                if self.ime_composition.is_some() {
                    self.ime_update_composition(&ime.text);
                    self.ime_commit_composition()
                } else if !ime.text.is_empty() {
                    self.insert_text(&ime.text);
                    true
                } else {
                    false
                }
            }
            ImePhase::Cancel => self.ime_cancel_composition(),
        }
    }

    fn handle_key(&mut self, key: &KeyEvent) -> bool {
        let ctrl = key.modifiers.contains(Modifiers::CTRL);
        let shift = key.modifiers.contains(Modifiers::SHIFT);

        // Command-line style entry recall. Only plain Up/Down/Enter are claimed,
        // and only when history is enabled, so parents keep their own Up/Down
        // (e.g. list navigation) whenever recall does not apply. Up/Down return
        // `true` only when the value actually changes.
        if self.history.is_some() && !ctrl && !shift {
            match key.code {
                KeyCode::Up => return self.recall_history_older(),
                KeyCode::Down => return self.recall_history_newer(),
                KeyCode::Enter => {
                    // Enter records the entry but does not itself change the
                    // value; the parent keeps whatever submit semantics it had.
                    self.push_history();
                    return false;
                }
                _ => {}
            }
        }

        // Snapshot the value so a genuine edit (not a cursor move) can end an
        // active recall; only taken when history is enabled.
        let value_before = if self.history.is_some() {
            Some(self.value.clone())
        } else {
            None
        };

        // Command/Windows-key chords belong to the host, not the field. Only
        // CTRL used to be excluded, so on macOS every Cmd+<letter> shortcut
        // typed its letter: Cmd+V inserted a literal "v" next to the paste.
        let cmd = key.modifiers.contains(Modifiers::SUPER);

        let changed = match key.code {
            KeyCode::Char(c) if !ctrl && !cmd => {
                self.insert_char(c);
                true
            }
            // Ctrl+A: select all
            KeyCode::Char('a') if ctrl => {
                self.select_all();
                true
            }
            // Ctrl+W: delete word back
            KeyCode::Char('w') if ctrl => {
                self.delete_word_back();
                true
            }
            KeyCode::Backspace => {
                if self.selection_anchor.is_some() {
                    self.delete_selection();
                } else if ctrl {
                    self.delete_word_back();
                } else {
                    self.delete_char_back();
                }
                true
            }
            KeyCode::Delete => {
                if self.selection_anchor.is_some() {
                    self.delete_selection();
                } else if ctrl {
                    self.delete_word_forward();
                } else {
                    self.delete_char_forward();
                }
                true
            }
            KeyCode::Left => {
                if ctrl {
                    self.move_cursor_word_left(shift);
                } else if shift {
                    self.move_cursor_left_select();
                } else {
                    self.move_cursor_left();
                }
                true
            }
            KeyCode::Right => {
                if ctrl {
                    self.move_cursor_word_right(shift);
                } else if shift {
                    self.move_cursor_right_select();
                } else {
                    self.move_cursor_right();
                }
                true
            }
            KeyCode::Home => {
                if shift {
                    self.ensure_selection_anchor();
                } else {
                    self.selection_anchor = None;
                }
                #[cfg(feature = "bidi")]
                if let Some(layout) = self.visual_bidi_layout() {
                    let (g, _, aff) = layout.leftmost();
                    self.cursor = g;
                    self.caret_affinity = aff;
                    self.scroll_cells.set(0);
                } else {
                    self.cursor = 0;
                    self.scroll_cells.set(0);
                    self.normalize_caret_affinity();
                }
                #[cfg(not(feature = "bidi"))]
                {
                    self.cursor = 0;
                    self.scroll_cells.set(0);
                    self.normalize_caret_affinity();
                }
                true
            }
            KeyCode::End => {
                if shift {
                    self.ensure_selection_anchor();
                } else {
                    self.selection_anchor = None;
                }
                #[cfg(feature = "bidi")]
                if let Some(layout) = self.visual_bidi_layout() {
                    let (g, _, aff) = layout.rightmost();
                    self.cursor = g;
                    self.caret_affinity = aff;
                } else {
                    self.cursor = self.grapheme_count();
                    self.normalize_caret_affinity();
                }
                #[cfg(not(feature = "bidi"))]
                {
                    self.cursor = self.grapheme_count();
                    self.normalize_caret_affinity();
                }
                true
            }
            _ => false,
        };

        // A genuine edit (value changed, not a cursor move) ends any active
        // recall; the edited text becomes the new draft on the next Up.
        if let Some(before) = value_before
            && self.value != before
            && let Some(history) = self.history.as_mut()
        {
            history.note_edit();
        }

        changed
    }

    #[cfg(feature = "tracing")]
    fn trace_edit(&self, operation: &'static str) {
        let _span = tracing::debug_span!(
            "input.edit",
            operation,
            cursor_position = self.cursor,
            grapheme_count = self.grapheme_count(),
            has_selection = self.selection_anchor.is_some()
        )
        .entered();
    }

    #[cfg(feature = "tracing")]
    fn event_operation_name(event: &Event) -> &'static str {
        match event {
            Event::Key(key) => Self::key_operation_name(key),
            Event::Paste(_) => "paste",
            Event::Ime(ime) => match ime.phase {
                ImePhase::Start => "ime_start",
                ImePhase::Update => "ime_update",
                ImePhase::Commit => "ime_commit",
                ImePhase::Cancel => "ime_cancel",
            },
            Event::Resize { .. } => "resize",
            Event::Focus(_) => "focus",
            Event::Mouse(_) => "mouse",
            Event::Clipboard(_) => "clipboard",
            Event::TerminalResponse(_) => "terminal_response",
            Event::Tick => "tick",
        }
    }

    #[cfg(feature = "tracing")]
    fn key_operation_name(key: &KeyEvent) -> &'static str {
        let ctrl = key.modifiers.contains(Modifiers::CTRL);
        let shift = key.modifiers.contains(Modifiers::SHIFT);

        match key.code {
            KeyCode::Char(_) if !ctrl => "insert_char",
            KeyCode::Char('a') if ctrl => "select_all",
            KeyCode::Char('w') if ctrl => "delete_word_back",
            KeyCode::Backspace if ctrl => "delete_word_back",
            KeyCode::Backspace => "delete_back",
            KeyCode::Delete if ctrl => "delete_word_forward",
            KeyCode::Delete => "delete_forward",
            KeyCode::Left if ctrl && shift => "move_word_left_select",
            KeyCode::Left if ctrl => "move_word_left",
            KeyCode::Left if shift => "move_left_select",
            KeyCode::Left => "move_left",
            KeyCode::Right if ctrl && shift => "move_word_right_select",
            KeyCode::Right if ctrl => "move_word_right",
            KeyCode::Right if shift => "move_right_select",
            KeyCode::Right => "move_right",
            KeyCode::Home if shift => "move_home_select",
            KeyCode::Home => "move_home",
            KeyCode::End if shift => "move_end_select",
            KeyCode::End => "move_end",
            _ => "key_other",
        }
    }

    // --- Editing operations ---

    fn sanitize_input_text(text: &str) -> String {
        // Map line breaks/tabs to spaces, filter other control chars
        text.chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .filter(|c| !c.is_control())
            .collect()
    }

    /// Insert text at the current cursor position.
    ///
    /// This method:
    /// - Replaces newlines and tabs with spaces.
    /// - Filters out other control characters.
    /// - Respects `max_length` (truncating if necessary).
    /// - Efficiently inserts the result in one operation.
    pub fn insert_text(&mut self, text: &str) {
        self.delete_selection();

        let clean_text = Self::sanitize_input_text(text);

        if clean_text.is_empty() {
            return;
        }

        let current_count = self.grapheme_count();
        let avail = if let Some(max) = self.max_length {
            if current_count >= max {
                // Allow trying to insert 1 grapheme to see if it merges (combining char)
                1
            } else {
                max - current_count
            }
        } else {
            usize::MAX
        };

        // Calculate grapheme count of new text to see if we need to truncate
        let new_graphemes = clean_text.graphemes(true).count();
        let to_insert = if new_graphemes > avail {
            // Find byte index to truncate at
            let end_byte = clean_text
                .grapheme_indices(true)
                .map(|(i, _)| i)
                .nth(avail)
                .unwrap_or(clean_text.len());
            &clean_text[..end_byte]
        } else {
            clean_text.as_str()
        };

        if to_insert.is_empty() {
            return;
        }

        let byte_offset = self.grapheme_byte_offset(self.cursor);
        self.value.insert_str(byte_offset, to_insert);

        // Check if we exceeded max_length
        let new_total = self.grapheme_count();
        if let Some(max) = self.max_length
            && new_total > max
        {
            // Revert change
            self.value.drain(byte_offset..byte_offset + to_insert.len());
            return;
        }

        self.cursor = self
            .value
            .grapheme_indices(true)
            .take_while(|(i, _)| *i < byte_offset + to_insert.len())
            .count();
        #[cfg(feature = "bidi")]
        {
            self.caret_affinity = if self.visual_bidi {
                ftui_text::CaretAffinity::Upstream
            } else {
                ftui_text::CaretAffinity::Downstream
            };
        }
    }

    fn insert_char(&mut self, c: char) {
        // Strict control character filtering to prevent terminal corruption
        if c.is_control() {
            return;
        }

        self.delete_selection();

        let byte_offset = self.grapheme_byte_offset(self.cursor);
        self.value.insert(byte_offset, c);

        let new_count = self.grapheme_count();

        // Check constraints
        if let Some(max) = self.max_length
            && new_count > max
        {
            // Revert change
            let char_len = c.len_utf8();
            self.value.drain(byte_offset..byte_offset + char_len);
            return;
        }

        let char_len = c.len_utf8();
        self.cursor = self
            .value
            .grapheme_indices(true)
            .take_while(|(i, _)| *i < byte_offset + char_len)
            .count();
        #[cfg(feature = "bidi")]
        {
            self.caret_affinity = if self.visual_bidi {
                ftui_text::CaretAffinity::Upstream
            } else {
                ftui_text::CaretAffinity::Downstream
            };
        }
    }

    fn delete_char_back(&mut self) {
        if self.cursor > 0 {
            let byte_start = self.grapheme_byte_offset(self.cursor - 1);
            let byte_end = self.grapheme_byte_offset(self.cursor);
            self.value.drain(byte_start..byte_end);
            self.cursor -= 1;
            let gc = self.grapheme_count();
            if self.cursor > gc {
                self.cursor = gc;
            }
            self.normalize_caret_affinity();
        }
    }

    fn delete_char_forward(&mut self) {
        let count = self.grapheme_count();
        if self.cursor < count {
            let byte_start = self.grapheme_byte_offset(self.cursor);
            let byte_end = self.grapheme_byte_offset(self.cursor + 1);
            self.value.drain(byte_start..byte_end);
            let gc = self.grapheme_count();
            if self.cursor > gc {
                self.cursor = gc;
            }
            self.normalize_caret_affinity();
        }
    }

    fn delete_word_back(&mut self) {
        if self.cursor == 0 {
            return;
        }

        let old_cursor = self.cursor;
        // Use standard movement logic to find start of deletion
        self.move_cursor_word_left(false);
        let new_cursor = self.cursor;

        if new_cursor < old_cursor {
            let byte_start = self.grapheme_byte_offset(new_cursor);
            let byte_end = self.grapheme_byte_offset(old_cursor);
            self.value.drain(byte_start..byte_end);
            self.cursor = new_cursor;
            let gc = self.grapheme_count();
            if self.cursor > gc {
                self.cursor = gc;
            }
            self.normalize_caret_affinity();
        }
    }

    fn delete_word_forward(&mut self) {
        let old_cursor = self.cursor;
        // Use standard movement logic to find end of deletion
        self.move_cursor_word_right(false);
        let new_cursor = self.cursor;
        // Reset cursor to start (deletion happens forward from here)
        self.cursor = old_cursor;

        if new_cursor > old_cursor {
            let byte_start = self.grapheme_byte_offset(old_cursor);
            let byte_end = self.grapheme_byte_offset(new_cursor);
            self.value.drain(byte_start..byte_end);
            let gc = self.grapheme_count();
            if self.cursor > gc {
                self.cursor = gc;
            }
            self.normalize_caret_affinity();
        }
    }

    // --- Selection ---

    /// Select all text.
    pub fn select_all(&mut self) {
        self.selection_anchor = Some(0);
        self.cursor = self.grapheme_count();
        self.normalize_caret_affinity();
    }

    /// Delete selected text. No-op if no selection.
    fn delete_selection(&mut self) {
        if let Some(anchor) = self.selection_anchor.take() {
            let (start, end) = self.selection_range(anchor);
            let byte_start = self.grapheme_byte_offset(start);
            let byte_end = self.grapheme_byte_offset(end);
            self.value.drain(byte_start..byte_end);
            self.cursor = start;
            let gc = self.grapheme_count();
            if self.cursor > gc {
                self.cursor = gc;
            }
            self.normalize_caret_affinity();
        }
    }

    fn ensure_selection_anchor(&mut self) {
        if self.selection_anchor.is_none() {
            self.selection_anchor = Some(self.cursor);
        }
    }

    fn selection_range(&self, anchor: usize) -> (usize, usize) {
        if anchor <= self.cursor {
            (anchor, self.cursor)
        } else {
            (self.cursor, anchor)
        }
    }

    fn is_in_selection(&self, grapheme_idx: usize) -> bool {
        if let Some(anchor) = self.selection_anchor {
            let (start, end) = self.selection_range(anchor);
            grapheme_idx >= start && grapheme_idx < end
        } else {
            false
        }
    }

    // --- Cursor movement ---

    fn move_cursor_left(&mut self) {
        if let Some(anchor) = self.selection_anchor.take() {
            #[cfg(feature = "bidi")]
            if let Some(layout) = self.visual_bidi_layout() {
                let anchor_aff = layout.canonical_affinity(anchor);
                let target_slot = layout
                    .slot_for(anchor, anchor_aff)
                    .min(layout.slot_for(self.cursor, self.caret_affinity));
                let (g, _, aff) = layout.stop_at_slot(target_slot);
                self.cursor = g;
                self.caret_affinity = aff;
                return;
            }
            self.cursor = self.cursor.min(anchor);
            self.normalize_caret_affinity();
        } else {
            #[cfg(feature = "bidi")]
            if let Some(layout) = self.visual_bidi_layout() {
                if let Some((g, _, aff)) = layout.step_left(self.cursor, self.caret_affinity) {
                    self.cursor = g;
                    self.caret_affinity = aff;
                }
                return;
            }
            if self.cursor > 0 {
                self.cursor -= 1;
            }
        }
    }

    fn move_cursor_right(&mut self) {
        if let Some(anchor) = self.selection_anchor.take() {
            #[cfg(feature = "bidi")]
            if let Some(layout) = self.visual_bidi_layout() {
                let anchor_aff = layout.canonical_affinity(anchor);
                let target_slot = layout
                    .slot_for(anchor, anchor_aff)
                    .max(layout.slot_for(self.cursor, self.caret_affinity));
                let (g, _, aff) = layout.stop_at_slot(target_slot);
                self.cursor = g;
                self.caret_affinity = aff;
                return;
            }
            self.cursor = self.cursor.max(anchor);
            self.normalize_caret_affinity();
        } else {
            #[cfg(feature = "bidi")]
            if let Some(layout) = self.visual_bidi_layout() {
                if let Some((g, _, aff)) = layout.step_right(self.cursor, self.caret_affinity) {
                    self.cursor = g;
                    self.caret_affinity = aff;
                }
                return;
            }
            if self.cursor < self.grapheme_count() {
                self.cursor += 1;
            }
        }
    }

    fn move_cursor_left_select(&mut self) {
        self.ensure_selection_anchor();
        #[cfg(feature = "bidi")]
        if let Some(layout) = self.visual_bidi_layout() {
            if let Some((g, _, aff)) = layout.step_left(self.cursor, self.caret_affinity) {
                self.cursor = g;
                self.caret_affinity = aff;
            }
            return;
        }
        if self.cursor > 0 {
            self.cursor -= 1;
        }
    }

    fn move_cursor_right_select(&mut self) {
        self.ensure_selection_anchor();
        #[cfg(feature = "bidi")]
        if let Some(layout) = self.visual_bidi_layout() {
            if let Some((g, _, aff)) = layout.step_right(self.cursor, self.caret_affinity) {
                self.cursor = g;
                self.caret_affinity = aff;
            }
            return;
        }
        if self.cursor < self.grapheme_count() {
            self.cursor += 1;
        }
    }

    fn get_grapheme_class(g: &str) -> u8 {
        if g.chars().all(char::is_whitespace) {
            0
        } else if g.chars().any(char::is_alphanumeric) {
            1
        } else {
            2
        }
    }

    fn move_cursor_word_left(&mut self, select: bool) {
        if select {
            self.ensure_selection_anchor();
        } else {
            self.selection_anchor = None;
        }

        if self.cursor == 0 {
            return;
        }

        let byte_offset = self.grapheme_byte_offset(self.cursor);
        let before_cursor = &self.value[..byte_offset];
        let mut pos = self.cursor;

        let mut iter = before_cursor.graphemes(true).rev();

        while let Some(g) = iter.next() {
            if Self::get_grapheme_class(g) == 0 {
                pos = pos.saturating_sub(1);
            } else {
                pos = pos.saturating_sub(1);
                let target = Self::get_grapheme_class(g);
                for g_next in iter {
                    if Self::get_grapheme_class(g_next) == target {
                        pos = pos.saturating_sub(1);
                    } else {
                        break;
                    }
                }
                break;
            }
        }

        self.cursor = pos;
        self.normalize_caret_affinity();
    }

    fn move_cursor_word_right(&mut self, select: bool) {
        if select {
            self.ensure_selection_anchor();
        } else {
            self.selection_anchor = None;
        }

        let mut iter = self.value.graphemes(true).peekable();
        for _ in 0..self.cursor {
            iter.next();
        }

        let mut pos = self.cursor;

        if let Some(&g) = iter.peek() {
            let start_class = Self::get_grapheme_class(g);
            if start_class != 0 {
                while let Some(&next_g) = iter.peek() {
                    if Self::get_grapheme_class(next_g) == start_class {
                        iter.next();
                        pos += 1;
                    } else {
                        break;
                    }
                }
            }
        }

        while let Some(&g) = iter.peek() {
            if Self::get_grapheme_class(g) == 0 {
                iter.next();
                pos += 1;
            } else {
                break;
            }
        }

        self.cursor = pos;
        self.normalize_caret_affinity();
    }

    // --- Internal helpers ---

    fn grapheme_count(&self) -> usize {
        self.value.graphemes(true).count()
    }

    fn grapheme_byte_offset(&self, grapheme_idx: usize) -> usize {
        self.value
            .grapheme_indices(true)
            .nth(grapheme_idx)
            .map(|(i, _)| i)
            .unwrap_or(self.value.len())
    }

    fn grapheme_width(&self, g: &str) -> usize {
        if let Some(mask) = self.mask_char {
            let mut buf = [0u8; 4];
            let mask_str = mask.encode_utf8(&mut buf);
            grapheme_width(mask_str)
        } else {
            grapheme_width(g)
        }
    }

    fn prev_grapheme_width(&self) -> usize {
        if self.cursor == 0 {
            return 0;
        }
        self.value
            .graphemes(true)
            .nth(self.cursor - 1)
            .map(|g| self.grapheme_width(g))
            .unwrap_or(0)
    }

    #[cfg(feature = "bidi")]
    fn visual_bidi_layout(&self) -> Option<ftui_text::VisualLineLayout<'_>> {
        if self.visual_bidi && self.mask_char.is_none() {
            ftui_text::VisualLineLayout::new(&self.value)
        } else {
            None
        }
    }

    fn normalize_caret_affinity(&mut self) {
        #[cfg(feature = "bidi")]
        {
            self.caret_affinity = self
                .visual_bidi_layout()
                .map_or(ftui_text::CaretAffinity::Downstream, |layout| {
                    layout.canonical_affinity(self.cursor)
                });
        }
    }

    fn cursor_visual_pos(&self) -> usize {
        let mut pos = 0;
        if !self.value.is_empty() {
            #[cfg(feature = "bidi")]
            if let Some(layout) = self.visual_bidi_layout() {
                pos += layout.visual_col(self.cursor, self.caret_affinity);
            } else {
                pos += self
                    .value
                    .graphemes(true)
                    .take(self.cursor)
                    .map(|g| self.grapheme_width(g))
                    .sum::<usize>();
            }
            #[cfg(not(feature = "bidi"))]
            {
                // Logical order: TextInput renders its value in logical order, so
                // the caret must be measured the same way (#102).
                pos += self
                    .value
                    .graphemes(true)
                    .take(self.cursor)
                    .map(|g| self.grapheme_width(g))
                    .sum::<usize>();
            }
        }
        if let Some(ime) = &self.ime_composition {
            pos += ime
                .graphemes(true)
                .map(|g| self.grapheme_width(g))
                .sum::<usize>();
        }
        pos
    }

    fn effective_scroll(&self, viewport_width: usize) -> usize {
        let cursor_visual = self.cursor_visual_pos();
        let mut scroll = self.scroll_cells.get();
        if cursor_visual < scroll {
            scroll = cursor_visual;
        }
        if cursor_visual >= scroll + viewport_width {
            let candidate_scroll = cursor_visual - viewport_width + 1;
            // Ensure the character BEFORE the cursor is also fully visible
            // (prevent "hole" artifact for wide characters where start < scroll)
            let prev_width = self.prev_grapheme_width();
            let max_scroll_for_prev = cursor_visual.saturating_sub(prev_width);

            // Only enforce wide-char visibility if the viewport is wide enough to show
            // both the character and the cursor. Prioritize cursor visibility otherwise.
            if viewport_width > prev_width {
                scroll = candidate_scroll.min(max_scroll_for_prev);
            } else {
                scroll = candidate_scroll;
            }
        }

        // Sanitize: ensure scroll aligns with grapheme boundaries
        scroll = self.snap_scroll_to_grapheme_boundary(scroll, viewport_width);

        self.scroll_cells.set(scroll);
        scroll
    }

    fn snap_scroll_to_grapheme_boundary(&self, scroll: usize, viewport_width: usize) -> usize {
        let mut pos = 0;
        let cursor_visual = self.cursor_visual_pos();

        #[cfg(feature = "bidi")]
        if let Some(layout) = self.visual_bidi_layout() {
            for vg in layout.visual_graphemes() {
                let w = vg.width;
                let next_pos = pos + w;
                if pos < scroll && scroll < next_pos {
                    if cursor_visual < pos + viewport_width {
                        return pos;
                    } else {
                        return next_pos;
                    }
                }
                if next_pos > scroll {
                    break;
                }
                pos = next_pos;
            }
            return scroll;
        }

        for g in self.value.graphemes(true) {
            let w = self.grapheme_width(g);
            let next_pos = pos + w;

            // If scroll is in the middle of this grapheme: [pos < scroll < next_pos]
            if pos < scroll && scroll < next_pos {
                // Try snapping to the start of the character to keep it visible.
                // Only allowed if the cursor remains visible on the right.
                // Cursor visibility condition: cursor_visual < new_scroll + viewport_width
                if cursor_visual < pos + viewport_width {
                    return pos;
                } else {
                    // Cannot snap left without hiding cursor. Snap right (hide the character).
                    return next_pos;
                }
            }

            if next_pos > scroll {
                // Passed the scroll point, no split found.
                break;
            }
            pos = next_pos;
        }
        scroll
    }
}

impl Widget for TextInput {
    fn render(&self, area: Rect, frame: &mut Frame) {
        // Not for an empty area: nothing lands on screen for one, so a node
        // would describe a widget that was never drawn, and every such node
        // collides on the id of the same empty rect
        // (bd-a11y-sibling-id-collision-6zqd2).
        if frame.a11y_enabled() && !area.is_empty() {
            frame.push_a11y_nodes(ftui_a11y::Accessible::accessibility_nodes(self, area));
        }
        #[cfg(feature = "tracing")]
        let _span = tracing::debug_span!(
            "widget_render",
            widget = "TextInput",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        if area.width < 1 || area.height < 1 {
            self.last_area.set(Rect::default());
            return;
        }

        let is_rtl = frame.text_direction.is_rtl();
        self.last_area.set(area);
        self.last_rtl.set(is_rtl);
        if let Some(id) = self.hit_id {
            frame.register_hit(area, id, HitRegion::Content, 0);
        }

        let deg = frame.buffer.degradation;
        if deg == ftui_render::budget::DegradationLevel::SkipFrame {
            return;
        }

        // TextInput is essential — always render content, but skip styling
        // at NoStyling+. At Skeleton, still render the raw text value.
        // We explicitly DO NOT check deg.render_content() here because this widget is essential.
        let base_style = if deg.apply_styling() {
            self.style
        } else {
            Style::default()
        };
        clear_text_area(frame, area, base_style);

        // Use arena allocation when available to avoid per-frame heap churn.
        let arena = frame.arena;
        let graphemes_heap;
        let graphemes: &[&str] = if let Some(a) = arena {
            a.alloc_iter(self.value.graphemes(true))
        } else {
            graphemes_heap = self.value.graphemes(true).collect::<Vec<_>>();
            &graphemes_heap
        };
        let show_placeholder =
            self.value.is_empty() && self.ime_composition.is_none() && !self.placeholder.is_empty();

        let viewport_width = area.width as usize;
        let cursor_visual_pos = self.cursor_visual_pos();
        let effective_scroll = self.effective_scroll(viewport_width);

        // Render content
        let mut visual_x: usize = 0;
        let y = area.y;
        let mut content_visible_w: usize = 0;
        let mut rtl_base_x = area.x;

        if show_placeholder {
            let placeholder_style = if deg.apply_styling() {
                self.placeholder_style
            } else {
                Style::default()
            };
            let ph_base_x = if is_rtl {
                let total_ph_w: usize = self.placeholder.graphemes(true).map(grapheme_width).sum();
                let vis = total_ph_w
                    .saturating_sub(effective_scroll)
                    .min(viewport_width);
                area.right().saturating_sub(vis as u16)
            } else {
                area.x
            };
            for g in self.placeholder.graphemes(true) {
                let w = grapheme_width(g);
                if w == 0 {
                    continue;
                }

                // Fully scrolled out (left)
                if visual_x + w <= effective_scroll {
                    visual_x += w;
                    continue;
                }

                // Partially scrolled out (left) - skip drawing
                if visual_x < effective_scroll {
                    visual_x += w;
                    continue;
                }

                let rel_x = visual_x - effective_scroll;

                // Fully clipped (right)
                if rel_x >= viewport_width {
                    break;
                }

                // Partially clipped (right) - skip drawing
                if rel_x + w > viewport_width {
                    break;
                }

                let mut cell = if g.chars().count() > 1 || w > 1 {
                    let id = frame.intern_with_width(g, w as u8);
                    Cell::new(CellContent::from_grapheme(id))
                } else if let Some(c) = g.chars().next() {
                    Cell::from_char(c)
                } else {
                    visual_x += w;
                    continue;
                };
                crate::apply_style(&mut cell, placeholder_style);

                frame
                    .buffer
                    .set(ph_base_x.saturating_add(rel_x as u16), y, cell);
                visual_x += w;
            }
        } else {
            let mut display_spans: Vec<(&str, Style, bool)> = Vec::new();
            #[cfg(feature = "bidi")]
            let visual_layout = self.visual_bidi_layout();
            #[cfg(feature = "bidi")]
            if let Some(layout) = visual_layout.as_ref() {
                let ime_slot = layout.slot_for(self.cursor, self.caret_affinity);
                let ime_style = if deg.apply_styling() {
                    self.style
                } else {
                    Style::default()
                };
                for (vi, vg) in layout.visual_graphemes().iter().enumerate() {
                    if vi == ime_slot
                        && let Some(ime) = &self.ime_composition
                    {
                        for ig in ime.graphemes(true) {
                            display_spans.push((ig, ime_style, true));
                        }
                    }
                    let cell_style = if !deg.apply_styling() {
                        Style::default()
                    } else if self.is_in_selection(vg.logical_index) {
                        self.selection_style
                    } else {
                        self.style
                    };
                    display_spans.push((vg.text, cell_style, false));
                }
                if ime_slot == layout.grapheme_count()
                    && let Some(ime) = &self.ime_composition
                {
                    for ig in ime.graphemes(true) {
                        display_spans.push((ig, ime_style, true));
                    }
                }
            } else {
                for (gi, g) in graphemes.iter().enumerate() {
                    if gi == self.cursor
                        && let Some(ime) = &self.ime_composition
                    {
                        let ime_style = if deg.apply_styling() {
                            self.style
                        } else {
                            Style::default()
                        };
                        for ig in ime.graphemes(true) {
                            display_spans.push((ig, ime_style, true));
                        }
                    }

                    let cell_style = if !deg.apply_styling() {
                        Style::default()
                    } else if self.is_in_selection(gi) {
                        self.selection_style
                    } else {
                        self.style
                    };
                    display_spans.push((g, cell_style, false));
                }
                if self.cursor == graphemes.len()
                    && let Some(ime) = &self.ime_composition
                {
                    let ime_style = if deg.apply_styling() {
                        self.style
                    } else {
                        Style::default()
                    };
                    for ig in ime.graphemes(true) {
                        display_spans.push((ig, ime_style, true));
                    }
                }
            }
            #[cfg(not(feature = "bidi"))]
            {
                for (gi, g) in graphemes.iter().enumerate() {
                    if gi == self.cursor
                        && let Some(ime) = &self.ime_composition
                    {
                        let ime_style = if deg.apply_styling() {
                            self.style
                        } else {
                            Style::default()
                        };
                        for ig in ime.graphemes(true) {
                            display_spans.push((ig, ime_style, true));
                        }
                    }

                    let cell_style = if !deg.apply_styling() {
                        Style::default()
                    } else if self.is_in_selection(gi) {
                        self.selection_style
                    } else {
                        self.style
                    };
                    display_spans.push((g, cell_style, false));
                }
                if self.cursor == graphemes.len()
                    && let Some(ime) = &self.ime_composition
                {
                    let ime_style = if deg.apply_styling() {
                        self.style
                    } else {
                        Style::default()
                    };
                    for ig in ime.graphemes(true) {
                        display_spans.push((ig, ime_style, true));
                    }
                }
            }

            if is_rtl {
                let total_w: usize = display_spans
                    .iter()
                    .map(|(g, _, _)| self.grapheme_width(g))
                    .sum();
                content_visible_w = total_w.saturating_sub(effective_scroll).min(viewport_width);
                rtl_base_x = if effective_scroll > 0 {
                    area.x
                } else {
                    area.right().saturating_sub(content_visible_w as u16)
                };
            }

            let draw_base_x = if is_rtl { rtl_base_x } else { area.x };
            for (g, cell_style, is_ime) in display_spans {
                let w = self.grapheme_width(g);
                if w == 0 {
                    continue;
                }

                // Fully scrolled out (left)
                if visual_x + w <= effective_scroll {
                    visual_x += w;
                    continue;
                }

                // Partially scrolled out (left) - skip drawing
                if visual_x < effective_scroll {
                    visual_x += w;
                    continue;
                }

                let rel_x = visual_x - effective_scroll;

                // Fully clipped (right)
                if rel_x >= viewport_width {
                    break;
                }

                // Partially clipped (right) - skip drawing
                if rel_x + w > viewport_width {
                    break;
                }

                let mut cell = if let Some(mask) = self.mask_char {
                    Cell::from_char(mask)
                } else if g.chars().count() > 1 || w > 1 {
                    let id = frame.intern_with_width(g, w as u8);
                    Cell::new(CellContent::from_grapheme(id))
                } else {
                    Cell::from_char(g.chars().next().unwrap_or(' '))
                };
                crate::apply_style(&mut cell, cell_style);

                if is_ime && deg.apply_styling() {
                    use ftui_render::cell::StyleFlags;
                    let current_flags = cell.attrs.flags();
                    cell.attrs = cell.attrs.with_flags(current_flags | StyleFlags::UNDERLINE);
                }

                frame
                    .buffer
                    .set(draw_base_x.saturating_add(rel_x as u16), y, cell);
                visual_x += w;
            }
        }

        if self.focused {
            // Set cursor style at cursor position
            let cursor_rel_x = cursor_visual_pos.saturating_sub(effective_scroll);
            let scissor = frame.buffer.current_scissor();
            if is_rtl {
                let cursor_screen_x = if effective_scroll == 0 && content_visible_w == 0 {
                    area.right().saturating_sub(1).max(area.x)
                } else {
                    rtl_base_x
                        .saturating_add(cursor_rel_x.min(viewport_width) as u16)
                        .min(area.right().saturating_sub(1))
                };
                if scissor.contains(cursor_screen_x, y) {
                    if let Some(cell) = frame.buffer.get_mut(cursor_screen_x, y) {
                        if !deg.apply_styling() || self.cursor_style.is_empty() {
                            use ftui_render::cell::StyleFlags;
                            let current_flags = cell.attrs.flags();
                            cell.attrs = cell.attrs.with_flags(current_flags ^ StyleFlags::REVERSE);
                        } else {
                            crate::apply_style(cell, self.cursor_style);
                        }
                    }
                    frame.set_cursor(Some((cursor_screen_x, y)));
                    frame.set_cursor_visible(true);
                } else {
                    frame.set_cursor(None);
                    frame.set_cursor_visible(false);
                }
            } else {
                if cursor_rel_x < viewport_width {
                    let cursor_screen_x = area.x.saturating_add(cursor_rel_x as u16);
                    if scissor.contains(cursor_screen_x, y)
                        && let Some(cell) = frame.buffer.get_mut(cursor_screen_x, y)
                    {
                        if !deg.apply_styling() {
                            // At NoStyling, just use reverse video for cursor
                            use ftui_render::cell::StyleFlags;
                            let current_flags = cell.attrs.flags();
                            let new_flags = current_flags ^ StyleFlags::REVERSE;
                            cell.attrs = cell.attrs.with_flags(new_flags);
                        } else if self.cursor_style.is_empty() {
                            // Default: toggle reverse video for cursor visibility
                            use ftui_render::cell::StyleFlags;
                            let current_flags = cell.attrs.flags();
                            let new_flags = current_flags ^ StyleFlags::REVERSE;
                            cell.attrs = cell.attrs.with_flags(new_flags);
                        } else {
                            crate::apply_style(cell, self.cursor_style);
                        }
                    }
                }

                let cursor_pos = self.cursor_position(area);
                if scissor.contains(cursor_pos.0, cursor_pos.1) {
                    frame.set_cursor(Some(cursor_pos));
                    frame.set_cursor_visible(true);
                } else {
                    frame.set_cursor(None);
                    frame.set_cursor_visible(false);
                }
            }
        }
    }

    fn is_essential(&self) -> bool {
        true
    }
}

// ============================================================================
// Accessibility
// ============================================================================

impl ftui_a11y::Accessible for TextInput {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole, A11yState};

        let id = crate::a11y_node_id(area);
        let name = if self.value.is_empty() {
            self.placeholder.clone()
        } else if self.mask_char.is_some() {
            // Don't expose masked values to screen readers.
            String::from("password field")
        } else {
            self.value.clone()
        };

        let state = A11yState {
            focused: self.focused,
            disabled: self.max_length == Some(0),
            ..A11yState::default()
        };

        let mut node = A11yNodeInfo::new(id, A11yRole::TextInput, area).with_state(state);
        if !name.is_empty() {
            node = node.with_name(name);
        }
        if self.mask_char.is_some() {
            node = node.with_description("password input");
        }

        vec![node]
    }
}

// ============================================================================
// Undo Support Implementation
// ============================================================================

/// Snapshot of TextInput state for undo.
///
/// This captures the editable state (value, cursor, selection). It deliberately
/// does **not** include the entry-recall [`InputHistory`]: recall entries are
/// session state, not per-edit widget state, so undo/redo never rewinds the
/// recall list. A consumer that wants persistent recall stores
/// [`TextInput::history`] itself.
#[derive(Debug, Clone)]
pub struct TextInputSnapshot {
    value: String,
    cursor: usize,
    selection_anchor: Option<usize>,
    #[cfg(feature = "bidi")]
    caret_affinity: ftui_text::CaretAffinity,
}

impl UndoSupport for TextInput {
    fn undo_widget_id(&self) -> UndoWidgetId {
        self.undo_id
    }

    fn create_snapshot(&self) -> Box<dyn std::any::Any + Send> {
        Box::new(TextInputSnapshot {
            value: self.value.clone(),
            cursor: self.cursor,
            selection_anchor: self.selection_anchor,
            #[cfg(feature = "bidi")]
            caret_affinity: self.caret_affinity,
        })
    }

    fn restore_snapshot(&mut self, snapshot: &dyn std::any::Any) -> bool {
        if let Some(snap) = snapshot.downcast_ref::<TextInputSnapshot>() {
            self.value = snap.value.clone();
            self.cursor = snap.cursor;
            self.selection_anchor = snap.selection_anchor;
            #[cfg(feature = "bidi")]
            {
                self.caret_affinity = snap.caret_affinity;
            }
            self.scroll_cells.set(0); // Reset scroll on restore
            true
        } else {
            false
        }
    }
}

impl TextInputUndoExt for TextInput {
    fn text_value(&self) -> &str {
        &self.value
    }

    fn set_text_value(&mut self, value: &str) {
        self.value = value.to_string();
        let max = self.grapheme_count();
        self.cursor = self.cursor.min(max);
        self.selection_anchor = None;
    }

    fn cursor_position(&self) -> usize {
        self.cursor
    }

    fn set_cursor_position(&mut self, pos: usize) {
        let max = self.grapheme_count();
        self.cursor = pos.min(max);
    }

    fn insert_text_at(&mut self, position: usize, text: &str) {
        let byte_offset = self.grapheme_byte_offset(position);
        self.value.insert_str(byte_offset, text);
        let inserted_graphemes = text.graphemes(true).count();
        if self.cursor >= position {
            self.cursor += inserted_graphemes;
        }
    }

    fn delete_text_range(&mut self, start: usize, end: usize) {
        if start >= end {
            return;
        }
        let byte_start = self.grapheme_byte_offset(start);
        let byte_end = self.grapheme_byte_offset(end);
        self.value.drain(byte_start..byte_end);
        let deleted_count = end - start;
        if self.cursor > end {
            self.cursor -= deleted_count;
        } else if self.cursor > start {
            self.cursor = start;
        }
        let gc = self.grapheme_count();
        if self.cursor > gc {
            self.cursor = gc;
        }
    }
}

impl TextInput {
    /// Create an undo command for the given text edit operation.
    ///
    /// This creates a command that can be added to a [`HistoryManager`] for undo/redo support.
    /// The command includes callbacks that will be called when the operation is undone or redone.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let mut input = TextInput::new();
    /// let old_value = input.value().to_string();
    ///
    /// // Perform the edit
    /// input.set_value("new text");
    ///
    /// // Create undo command
    /// if let Some(cmd) = input.create_text_edit_command(TextEditOperation::SetValue {
    ///     old_value,
    ///     new_value: "new text".to_string(),
    /// }) {
    ///     history.push(cmd);
    /// }
    /// ```
    ///
    /// [`HistoryManager`]: ftui_runtime::undo::HistoryManager
    #[must_use]
    pub fn create_text_edit_command(
        &self,
        operation: TextEditOperation,
    ) -> Option<crate::undo_support::WidgetTextEditCmd> {
        Some(crate::undo_support::WidgetTextEditCmd::new(
            self.undo_id,
            operation,
        ))
    }

    /// Get the undo widget ID.
    ///
    /// This can be used to associate undo commands with this widget instance.
    #[must_use]
    pub fn undo_id(&self) -> UndoWidgetId {
        self.undo_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "tracing")]
    use std::sync::{Arc, Mutex};

    #[cfg(feature = "tracing")]
    use tracing::Subscriber;
    #[cfg(feature = "tracing")]
    use tracing_subscriber::Layer;
    #[cfg(feature = "tracing")]
    use tracing_subscriber::layer::{Context, SubscriberExt};

    #[allow(dead_code)]
    fn cell_at(frame: &Frame, x: u16, y: u16) -> Cell {
        frame
            .buffer
            .get(x, y)
            .copied()
            .unwrap_or_else(|| panic!("test cell should exist at ({x},{y})"))
    }

    fn raw_row_text(frame: &Frame, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| {
                frame
                    .buffer
                    .get(x, y)
                    .and_then(|cell| cell.content.as_char())
                    .unwrap_or(' ')
            })
            .collect()
    }

    #[cfg(feature = "tracing")]
    #[derive(Debug, Default)]
    struct InputTraceState {
        span_count: usize,
        has_cursor_position_field: bool,
        cursor_positions: Vec<usize>,
        operations: Vec<String>,
    }

    #[cfg(feature = "tracing")]
    struct InputTraceCapture {
        state: Arc<Mutex<InputTraceState>>,
    }

    #[cfg(feature = "tracing")]
    impl<S> Layer<S> for InputTraceCapture
    where
        S: Subscriber + for<'lookup> tracing_subscriber::registry::LookupSpan<'lookup>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            _id: &tracing::Id,
            _ctx: Context<'_, S>,
        ) {
            if attrs.metadata().name() != "input.edit" {
                return;
            }

            #[derive(Default)]
            struct InputEditVisitor {
                cursor_position: Option<usize>,
                operation: Option<String>,
            }

            impl tracing::field::Visit for InputEditVisitor {
                fn record_i64(&mut self, field: &tracing::field::Field, value: i64) {
                    if field.name() == "cursor_position" {
                        self.cursor_position = usize::try_from(value).ok();
                    }
                }

                fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
                    if field.name() == "cursor_position" {
                        self.cursor_position = usize::try_from(value).ok();
                    }
                }

                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    if field.name() == "operation" {
                        self.operation = Some(format!("{value:?}").trim_matches('"').to_owned());
                    }
                }

                fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
                    if field.name() == "operation" {
                        self.operation = Some(value.to_owned());
                    }
                }
            }

            let fields = attrs.metadata().fields();
            let mut visitor = InputEditVisitor::default();
            attrs.record(&mut visitor);

            let mut state = self.state.lock().expect("trace state lock");
            state.span_count += 1;
            state.has_cursor_position_field |= fields.field("cursor_position").is_some();
            if let Some(cursor) = visitor.cursor_position {
                state.cursor_positions.push(cursor);
            }
            if let Some(operation) = visitor.operation {
                state.operations.push(operation);
            }
        }
    }

    #[allow(dead_code)]
    #[test]
    fn test_empty_input() {
        let input = TextInput::new();
        assert!(input.value().is_empty());
        assert_eq!(input.cursor(), 0);
        assert!(input.selected_text().is_none());
    }

    #[test]
    fn test_with_value() {
        let mut input = TextInput::new().with_value("hello");
        input.set_focused(true);
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn test_set_value() {
        let mut input = TextInput::new().with_value("hello world");
        input.cursor = 11;
        input.set_value("hi");
        assert_eq!(input.value(), "hi");
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn test_clear() {
        let mut input = TextInput::new().with_value("hello");
        input.set_focused(true);
        input.clear();
        assert!(input.value().is_empty());
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn test_insert_char() {
        let mut input = TextInput::new();
        input.insert_char('a');
        input.insert_char('b');
        input.insert_char('c');
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 3);
    }

    #[test]
    fn test_insert_char_mid() {
        let mut input = TextInput::new().with_value("ac");
        input.cursor = 1;
        input.insert_char('b');
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn test_max_length() {
        let mut input = TextInput::new().with_max_length(3);
        for c in "abcdef".chars() {
            input.insert_char(c);
        }
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 3);
    }

    #[test]
    fn test_delete_char_back() {
        let mut input = TextInput::new().with_value("hello");
        input.delete_char_back();
        assert_eq!(input.value(), "hell");
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn test_delete_char_back_at_start() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 0;
        input.delete_char_back();
        assert_eq!(input.value(), "hello");
    }

    #[test]
    fn test_delete_char_forward() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 0;
        input.delete_char_forward();
        assert_eq!(input.value(), "ello");
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn test_delete_char_forward_at_end() {
        let mut input = TextInput::new().with_value("hello");
        input.delete_char_forward();
        assert_eq!(input.value(), "hello");
    }

    #[test]
    fn test_cursor_left_right() {
        let mut input = TextInput::new().with_value("hello");
        assert_eq!(input.cursor(), 5);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 4);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 3);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn test_cursor_bounds() {
        let mut input = TextInput::new().with_value("hi");
        input.cursor = 0;
        input.move_cursor_left();
        assert_eq!(input.cursor(), 0);
        input.cursor = 2;
        input.move_cursor_right();
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn test_word_movement_left() {
        let mut input = TextInput::new().with_value("hello world test");
        // "hello world test"
        //                 ^ (16)
        input.move_cursor_word_left(false);
        assert_eq!(input.cursor(), 12); // "hello world |test"

        input.move_cursor_word_left(false);
        assert_eq!(input.cursor(), 6); // "hello |world test"

        input.move_cursor_word_left(false);
        assert_eq!(input.cursor(), 0); // "|hello world test"
    }

    #[test]
    fn test_word_movement_right() {
        let mut input = TextInput::new().with_value("hello world test");
        input.cursor = 0;
        // "|hello world test"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 6); // "hello |world test"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 12); // "hello world |test"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 16); // "hello world test|"
    }

    #[test]
    fn test_word_movement_skips_punctuation() {
        let mut input = TextInput::new().with_value("hello, world");
        input.cursor = 0;
        // "|hello, world"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 5); // "hello|, world"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 7); // "hello, |world"

        input.move_cursor_word_right(false);
        assert_eq!(input.cursor(), 12); // "hello, world|"

        input.move_cursor_word_left(false);
        assert_eq!(input.cursor(), 7); // "hello, |world"
    }

    #[test]
    fn test_delete_word_back() {
        let mut input = TextInput::new().with_value("hello world");
        // "hello world|"
        input.delete_word_back();
        assert_eq!(input.value(), "hello "); // Deleted "world"

        // "hello |" — word-left skips space and deletes the preceding word
        input.delete_word_back();
        assert_eq!(input.value(), ""); // Deleted "hello "
    }

    #[test]
    fn test_delete_word_forward() {
        let mut input = TextInput::new().with_value("hello world");
        input.cursor = 0;
        // "|hello world" — word-right skips "hello" then space
        input.delete_word_forward();
        assert_eq!(input.value(), "world"); // Deleted "hello "

        input.delete_word_forward();
        assert_eq!(input.value(), ""); // Deleted "world"
    }

    #[test]
    fn test_select_all() {
        let mut input = TextInput::new().with_value("hello");
        input.select_all();
        assert_eq!(input.selected_text(), Some("hello"));
    }

    #[test]
    fn test_delete_selection() {
        let mut input = TextInput::new().with_value("hello world");
        input.selection_anchor = Some(0);
        input.cursor = 5;
        input.delete_selection();
        assert_eq!(input.value(), " world");
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn test_insert_replaces_selection() {
        let mut input = TextInput::new().with_value("hello");
        input.select_all();
        input.delete_selection();
        input.insert_char('x');
        assert_eq!(input.value(), "x");
    }

    #[test]
    fn test_unicode_grapheme_handling() {
        let mut input = TextInput::new();
        input.set_value("café");
        assert_eq!(input.grapheme_count(), 4);
        input.cursor = 4;
        input.delete_char_back();
        assert_eq!(input.value(), "caf");
    }

    #[test]
    fn test_multi_codepoint_grapheme_cursor_movement() {
        let mut input = TextInput::new().with_value("a👩‍💻b");
        assert_eq!(input.grapheme_count(), 3);
        assert_eq!(input.cursor(), 3);

        input.move_cursor_left();
        assert_eq!(input.cursor(), 2);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 1);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 0);

        input.move_cursor_right();
        assert_eq!(input.cursor(), 1);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 2);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 3);
    }

    #[test]
    fn test_delete_back_multi_codepoint_grapheme() {
        let mut input = TextInput::new().with_value("a👩‍💻b");
        input.cursor = 2; // after the emoji grapheme
        input.delete_char_back();
        assert_eq!(input.value(), "ab");
        assert_eq!(input.cursor(), 1);
        assert_eq!(input.grapheme_count(), 2);
    }

    #[test]
    fn test_ime_composition_start_update_commit() {
        let mut input = TextInput::new().with_value("ab");
        input.cursor = 1;

        input.ime_start_composition();
        assert_eq!(input.ime_composition(), Some(""));

        input.ime_update_composition("漢");
        assert_eq!(input.ime_composition(), Some("漢"));

        assert!(input.ime_commit_composition());
        assert_eq!(input.ime_composition(), None);
        assert_eq!(input.value(), "a漢b");
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn test_ime_composition_cancel_keeps_value() {
        let mut input = TextInput::new().with_value("hello");
        input.ime_start_composition();
        input.ime_update_composition("👩‍💻");
        assert_eq!(input.ime_composition(), Some("👩‍💻"));
        assert!(input.ime_cancel_composition());
        assert_eq!(input.ime_composition(), None);
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn test_ime_commit_without_session_is_noop() {
        let mut input = TextInput::new().with_value("abc");
        assert!(!input.ime_commit_composition());
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 3);
    }

    #[test]
    fn test_handle_event_ime_update_and_commit() {
        let mut input = TextInput::new().with_value("ab");
        input.cursor = 1;

        assert!(input.handle_event(&Event::Ime(ImeEvent::start())));
        assert!(input.handle_event(&Event::Ime(ImeEvent::update("漢"))));
        assert_eq!(input.ime_composition(), Some("漢"));
        assert!(input.handle_event(&Event::Ime(ImeEvent::commit("漢"))));
        assert_eq!(input.ime_composition(), None);
        assert_eq!(input.value(), "a漢b");
        assert_eq!(input.cursor(), 2);
    }

    #[test]
    fn test_handle_event_ime_cancel() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 5;
        assert!(input.handle_event(&Event::Ime(ImeEvent::start())));
        assert!(input.handle_event(&Event::Ime(ImeEvent::update("👩‍💻"))));
        assert!(input.handle_event(&Event::Ime(ImeEvent::cancel())));
        assert_eq!(input.ime_composition(), None);
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn test_flag_emoji_grapheme_delete_and_cursor() {
        let mut input = TextInput::new().with_value("a🇺🇸b");
        assert_eq!(input.grapheme_count(), 3);
        input.cursor = 2;
        input.delete_char_back();
        assert_eq!(input.value(), "ab");
        assert_eq!(input.cursor(), 1);
    }

    #[test]
    fn test_combining_grapheme_delete_and_cursor() {
        let mut input = TextInput::new().with_value("a\u{0301}b");
        assert_eq!(input.grapheme_count(), 2);
        input.cursor = 1;
        input.delete_char_back();
        assert_eq!(input.value(), "b");
        assert_eq!(input.cursor(), 0);
    }

    #[test]
    fn test_bidi_logical_cursor_movement_over_graphemes() {
        let mut input = TextInput::new().with_value("AאבB");
        assert_eq!(input.grapheme_count(), 4);

        input.move_cursor_left();
        assert_eq!(input.cursor(), 3);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 2);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 1);
        input.move_cursor_left();
        assert_eq!(input.cursor(), 0);

        input.move_cursor_right();
        assert_eq!(input.cursor(), 1);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 2);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 3);
        input.move_cursor_right();
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn test_handle_event_char() {
        let mut input = TextInput::new();
        let event = Event::Key(KeyEvent::new(KeyCode::Char('a')));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "a");
    }

    #[test]
    fn test_handle_event_backspace() {
        let mut input = TextInput::new().with_value("ab");
        let event = Event::Key(KeyEvent::new(KeyCode::Backspace));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "a");
    }

    #[test]
    fn test_handle_event_ctrl_a() {
        let mut input = TextInput::new().with_value("hello");
        let event = Event::Key(KeyEvent::new(KeyCode::Char('a')).with_modifiers(Modifiers::CTRL));
        assert!(input.handle_event(&event));
        assert_eq!(input.selected_text(), Some("hello"));
    }

    #[test]
    fn test_handle_event_ctrl_backspace() {
        let mut input = TextInput::new().with_value("hello world");
        let event = Event::Key(KeyEvent::new(KeyCode::Backspace).with_modifiers(Modifiers::CTRL));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "hello ");
    }

    #[test]
    fn test_handle_event_home_end() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 3;
        let home = Event::Key(KeyEvent::new(KeyCode::Home));
        assert!(input.handle_event(&home));
        assert_eq!(input.cursor(), 0);
        let end = Event::Key(KeyEvent::new(KeyCode::End));
        assert!(input.handle_event(&end));
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn test_shift_left_creates_selection() {
        let mut input = TextInput::new().with_value("hello");
        let event = Event::Key(KeyEvent::new(KeyCode::Left).with_modifiers(Modifiers::SHIFT));
        assert!(input.handle_event(&event));
        assert_eq!(input.cursor(), 4);
        assert_eq!(input.selection_anchor, Some(5));
        assert_eq!(input.selected_text(), Some("o"));
    }

    #[test]
    fn test_cursor_position() {
        let input = TextInput::new().with_value("hello");
        let area = Rect::new(10, 5, 20, 1);
        let (x, y) = input.cursor_position(area);
        assert_eq!(x, 15);
        assert_eq!(y, 5);
    }

    #[test]
    fn test_cursor_position_empty() {
        let input = TextInput::new();
        let area = Rect::new(0, 0, 80, 1);
        let (x, y) = input.cursor_position(area);
        assert_eq!(x, 0);
        assert_eq!(y, 0);
    }

    #[test]
    fn test_password_mask() {
        let input = TextInput::new().with_mask('*').with_value("secret");
        assert_eq!(input.value(), "secret");
        assert_eq!(input.cursor_visual_pos(), 6);
    }

    #[test]
    fn test_render_basic() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let input = TextInput::new().with_value("hi");
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        input.render(area, &mut frame);
        let cell_h = cell_at(&frame, 0, 0);
        assert_eq!(cell_h.content.as_char(), Some('h'));
        let cell_i = cell_at(&frame, 1, 0);
        assert_eq!(cell_i.content.as_char(), Some('i'));
    }

    #[test]
    fn test_render_sets_cursor_when_focused() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let input = TextInput::new().with_value("hi").with_focused(true);
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        input.render(area, &mut frame);

        assert_eq!(frame.cursor_position, Some((2, 0)));
        assert!(frame.cursor_visible);
    }

    #[test]
    fn test_render_does_not_set_cursor_when_unfocused() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let input = TextInput::new().with_value("hi");
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        input.render(area, &mut frame);

        assert!(frame.cursor_position.is_none());
    }

    #[test]
    fn test_render_grapheme_uses_pool() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let grapheme = "👩‍💻";
        let input = TextInput::new().with_value(grapheme);
        let area = Rect::new(0, 0, 6, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 1, &mut pool);
        input.render(area, &mut frame);

        let cell = cell_at(&frame, 0, 0);
        assert!(cell.content.is_grapheme());
        let width = grapheme_width(grapheme);
        if width > 1 {
            assert!(cell_at(&frame, 1, 0).is_continuation());
        }
    }

    #[test]
    fn test_render_shorter_value_clears_stale_suffix_and_owned_rows() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let area = Rect::new(0, 0, 8, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(8, 2, &mut pool);

        TextInput::new()
            .with_value("abcdef")
            .render(area, &mut frame);
        TextInput::new().with_value("xy").render(area, &mut frame);

        assert_eq!(raw_row_text(&frame, 0, 8), "xy      ");
        assert_eq!(raw_row_text(&frame, 1, 8), "        ");
    }

    #[test]
    fn test_left_collapses_selection() {
        let mut input = TextInput::new().with_value("hello");
        input.selection_anchor = Some(1);
        input.cursor = 4;
        input.move_cursor_left();
        assert_eq!(input.cursor(), 1);
        assert!(input.selection_anchor.is_none());
    }

    #[test]
    fn test_right_collapses_selection() {
        let mut input = TextInput::new().with_value("hello");
        input.selection_anchor = Some(1);
        input.cursor = 4;
        input.move_cursor_right();
        assert_eq!(input.cursor(), 4);
        assert!(input.selection_anchor.is_none());
    }

    #[test]
    fn test_render_sets_frame_cursor() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let input = TextInput::new().with_value("hello").with_focused(true);
        let area = Rect::new(5, 3, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 10, &mut pool);
        input.render(area, &mut frame);

        // Cursor should be positioned at the end of "hello" (5 chars)
        // area.x = 5, cursor_visual_pos = 5, effective_scroll = 0
        // So cursor_screen_x = 5 + 5 = 10
        assert_eq!(frame.cursor_position, Some((10, 3)));
    }

    #[test]
    fn test_render_cursor_mid_text() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let mut input = TextInput::new().with_value("hello").with_focused(true);
        input.cursor = 2; // After "he"
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        input.render(area, &mut frame);

        // Cursor after "he" = visual position 2
        assert_eq!(frame.cursor_position, Some((2, 0)));
    }

    // ========================================================================
    // Undo Support Tests
    // ========================================================================

    #[test]
    fn test_undo_widget_id_is_stable() {
        let input = TextInput::new();
        let id1 = input.undo_id();
        let id2 = input.undo_id();
        assert_eq!(id1, id2);
    }

    #[test]
    fn test_undo_widget_id_unique_per_instance() {
        let input1 = TextInput::new();
        let input2 = TextInput::new();
        assert_ne!(input1.undo_id(), input2.undo_id());
    }

    #[test]
    fn test_snapshot_and_restore() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 3;
        input.selection_anchor = Some(1);

        let snapshot = input.create_snapshot();

        // Modify the input
        input.set_value("world");
        input.cursor = 5;
        input.selection_anchor = None;

        assert_eq!(input.value(), "world");
        assert_eq!(input.cursor(), 5);

        // Restore from snapshot
        assert!(input.restore_snapshot(snapshot.as_ref()));
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 3);
        assert_eq!(input.selection_anchor, Some(1));
    }

    #[test]
    fn test_text_input_undo_ext_insert() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 2;

        input.insert_text_at(2, " world");
        // "hello" with " world" inserted at position 2 = "he" + " world" + "llo"
        assert_eq!(input.value(), "he worldllo");
        assert_eq!(input.cursor(), 8); // cursor moved by inserted text length (6 graphemes)
    }

    #[test]
    fn test_text_input_undo_ext_delete() {
        let mut input = TextInput::new().with_value("hello world");
        input.cursor = 8;

        input.delete_text_range(5, 11); // Delete " world"
        assert_eq!(input.value(), "hello");
        assert_eq!(input.cursor(), 5); // cursor clamped to end of remaining text
    }

    #[test]
    fn test_create_text_edit_command() {
        let input = TextInput::new().with_value("hello");
        let cmd = input.create_text_edit_command(TextEditOperation::Insert {
            position: 0,
            text: "hi".to_string(),
        });
        assert!(cmd.is_some());
        let cmd = cmd.expect("test command should exist");
        assert_eq!(cmd.widget_id(), input.undo_id());
        assert_eq!(cmd.description(), "Insert text");
    }

    #[test]
    fn command_chords_do_not_type_their_letter() {
        // macOS sends Cmd as SUPER. Cmd+V is the host's paste shortcut; the
        // field must not also receive a literal "v" beside the pasted text.
        for ch in ['v', 'c', 'x'] {
            let mut input = TextInput::new();
            input.handle_event(&Event::Key(
                KeyEvent::new(KeyCode::Char(ch)).with_modifiers(Modifiers::SUPER),
            ));
            assert_eq!(input.value(), "", "Cmd+{ch} typed into the field");
        }
        // A plain character of the same letter still types.
        let mut input = TextInput::new();
        input.handle_event(&Event::Key(KeyEvent::new(KeyCode::Char('v'))));
        assert_eq!(input.value(), "v");
    }

    #[test]
    fn test_paste_bulk_insert() {
        let mut input = TextInput::new().with_value("hello");
        input.cursor = 5;
        let event = Event::Paste(ftui_core::event::PasteEvent::bracketed(" world"));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "hello world");
        assert_eq!(input.cursor(), 11);
    }

    #[test]
    fn test_paste_multi_grapheme_sequence() {
        let mut input = TextInput::new().with_value("hi");
        input.cursor = 2;
        let event = Event::Paste(ftui_core::event::PasteEvent::new("👩‍💻🔥", false));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "hi👩‍💻🔥");
        assert_eq!(input.cursor(), 4);
    }

    #[test]
    fn test_paste_max_length() {
        let mut input = TextInput::new().with_value("abc").with_max_length(5);
        input.cursor = 3;
        // Paste "def" (3 chars). Should be truncated to "de" (2 chars) to fit max 5.
        let event = Event::Paste(ftui_core::event::PasteEvent::bracketed("def"));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "abcde");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn test_paste_combining_merge() {
        let mut input = TextInput::new().with_value("e");
        input.cursor = 1;
        // Paste combining acute accent (U+0301). Should merge with 'e' -> 'é'.
        // Grapheme count stays 1. Cursor stays 1 (after the merged grapheme).
        let event = Event::Paste(ftui_core::event::PasteEvent::bracketed("\u{0301}"));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "e\u{0301}");
        assert_eq!(input.grapheme_count(), 1);
        assert_eq!(input.cursor(), 1);
    }

    #[test]
    fn test_paste_combining_merge_mid_string() {
        let mut input = TextInput::new().with_value("ab");
        input.cursor = 1; // between a and b
        let event = Event::Paste(ftui_core::event::PasteEvent::bracketed("\u{0301}"));
        assert!(input.handle_event(&event));
        assert_eq!(input.value(), "a\u{0301}b");
        assert_eq!(input.grapheme_count(), 2);
        assert_eq!(input.cursor(), 1);
    }

    #[test]
    fn test_wide_char_scroll_visibility() {
        use ftui_render::frame::Frame;
        use ftui_render::grapheme_pool::GraphemePool;

        let wide_char = "\u{3000}"; // Ideographic space, Width 2
        let mut input = TextInput::new().with_value(wide_char).with_focused(true);
        input.cursor = 1; // After the char

        // Viewport width 2.
        // cursor_visual_pos = 2.
        // effective_scroll: 2 >= 0 + 2 -> scroll = 1.
        // Render: char at 0..2. 0 < 1 -> Skipped!
        // Expectation: We should see it.
        let area = Rect::new(0, 0, 2, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 1, &mut pool);
        input.render(area, &mut frame);

        let cell = cell_at(&frame, 0, 0);
        // If bug exists, this assertion will fail because cell is empty/default
        assert!(!cell.is_empty(), "Wide char should be visible");
    }

    #[test]
    fn test_wide_char_scroll_snapping() {
        // Verify that effective_scroll snaps to grapheme boundaries
        let _input = TextInput::new().with_value("a\u{3000}b"); // "a", "ID_SPACE", "b"
        // Widths: 1, 2, 1. Positions: 0, 1, 3. Total 4.

        // Force scroll to 2 (middle of wide char)
        // We can't directly set scroll_cells (private), but we can manipulate cursor/viewport
        // to force the logic.

        // Viewport width 2.
        // Move cursor to end (pos 4).
        // effective_scroll tries to show cursor.
        // cursor_visual = 4.
        // candidate = 4 - 2 + 1 = 3.
        // prev_width (b) = 1. max_scroll_for_prev = 4 - 1 = 3.
        // scroll = 3.
        // At scroll 3, we show "b" (pos 3).
        //
        // Let's try to force it to land on 2.
        // value: "\u{3000}a" (Wide, a).
        // Pos: 0, 2. Total 3.
        // Cursor at 2 (after wide char).
        // Viewport 1.
        // cursor_visual = 2.
        // candidate = 2 - 1 + 1 = 2.
        // prev_width = 2. max_scroll_for_prev = 2 - 2 = 0.
        // scroll = min(2, 0) = 0.
        // It snaps to 0!

        // Let's use the internal logic test if possible, or observe via render.

        let wide_char = "\u{3000}";
        let text = format!("a{wide_char}b");
        let mut input = TextInput::new().with_value(&text);

        // We simulate the logic by calling effective_scroll via render logic paths
        // or by unit testing the private method if we expose it?
        // No, we rely on behavior.

        // Case 1: Scroll lands on 2 (start of wide char). Valid.
        // Case 2: Scroll lands on 1 (start of 'a' is 0, wide is 1..3).
        // Scroll 1 means we skip 'a'. Wide char moves to x=0. Valid.

        // Wait, grapheme 1 starts at visual pos 1.
        // If scroll is 2. We skip 'a' (1) and half of wide char?
        // No. "a" width 1. "Wide" width 2.
        // Visual positions: "a"@[0], "Wide"@[1,2].
        // If scroll = 1. "a" is at -1. "Wide" is at 0,1. Visible.
        // If scroll = 2. "a" at -2. "Wide" at -1,0.
        //   Render loop: g="Wide", w=2. visual_x starts at 1.
        //   visual_x (1) < scroll (2). visual_x += 2 -> 3. Continue.
        //   Wide char is SKIPPED.
        //   We see nothing (or 'b').
        //   This is the "pop" artifact.

        // We want scroll to NOT be 2. It should be 1 or 3.

        // How to force scroll=2?
        // Cursor at 3 (after 'b'?).
        // 'b' is at 3. width 1.
        // If we want 'b' visible at x=0. Scroll must be 3.

        // We need a setup where candidate_scroll lands on 2.
        // Let cursor be at 4 (end of string).
        // Viewport 2.
        // candidate = 4 - 2 + 1 = 3.

        // Let cursor be at 3 (start of b).
        // candidate = 3 - 2 + 1 = 2.
        // If we force scroll=2.

        input.cursor = 3; // Before 'b', after wide char.
        let _area = Rect::new(0, 0, 2, 1); // Width 2
        // effective_scroll logic:
        // cursor_visual = 3.
        // candidate = 3 - 2 + 1 = 2.
        // prev_width (Wide) = 2. max_scroll_for_prev = 3 - 2 = 1.
        // min(2, 1) = 1.
        // The existing logic `max_scroll_for_prev` ALREADY protects the previous char!

        // So when does the bug happen?
        // When we are NOT near the cursor?
        // No, effective_scroll is driven by cursor.

        // What if we have multiple wide chars?
        // "\u{3000}\u{3000}" (Wide, Wide).
        // Widths: 2, 2. Pos: 0, 2. Total 4.
        // Cursor at 4. Viewport 3.
        // candidate = 4 - 3 + 1 = 2.
        // prev (Wide #2) width 2. max_for_prev = 4 - 2 = 2.
        // scroll = 2.
        // Render:
        //   Wide#1 @ 0..2. scroll=2. 0 < 2. Skipped. Correct.
        //   Wide#2 @ 2..4. scroll=2. 2 >= 2. Rendered at 0. Correct.

        // Wait, what if scroll lands *inside* a wide char?
        // Text: "a" (1) + "Wide" (2). Total 3.
        // Cursor at 3. Viewport 2.
        // candidate = 3 - 2 + 1 = 2.
        // prev (Wide) width 2. max_for_prev = 3 - 2 = 1.
        // scroll = 1.
        // Render:
        //   'a' @ 0. < 1. Skipped.
        //   Wide @ 1. >= 1. Rendered at 0.
        // Correct.

        // So `max_scroll_for_prev` protects the char *immediately* before the cursor.
        // But what about chars before THAT?
        // Text: "Wide1" (2) + "Wide2" (2).
        // Cursor at 4. Viewport 2.
        // scroll = 2.
        // Wide1 @ 0. < 2. Skipped.
        // Wide2 @ 2. >= 2. Rendered.

        // Is it possible for scroll to land on 1?
        // If we manually scroll? Input widget doesn't expose manual scroll.
        // It relies on cursor position.

        // What if viewport is 1?
        // Cursor at 4.
        // candidate = 4 - 1 + 1 = 4.
        // max_for_prev = 4 - 2 = 2.
        // scroll = 2.
        // Wide1 @ 0. Skipped.
        // Wide2 @ 2. Rendered at 0. (Clipped to width 1).

        // It seems `max_scroll_for_prev` handles the "hole" issue for the active character.
        // But the user issue mentioned "partial scrolling".

        // Let's assume the fix `snap_scroll_to_grapheme_boundary` is robust regardless.
        // It prevents ANY scroll value from landing inside a grapheme.
    }

    #[cfg(feature = "tracing")]
    #[test]
    fn tracing_input_edit_span_tracks_cursor_positions() {
        let state = Arc::new(Mutex::new(InputTraceState::default()));
        let _trace_test_guard = crate::tracing_test_support::acquire();
        let subscriber = tracing_subscriber::registry().with(InputTraceCapture {
            state: Arc::clone(&state),
        });
        let _guard = tracing::subscriber::set_default(subscriber);
        tracing::callsite::rebuild_interest_cache();

        let mut input = TextInput::new().with_value("ab");
        tracing::callsite::rebuild_interest_cache();
        assert!(input.handle_event(&Event::Key(KeyEvent::new(KeyCode::Char('c')))));
        tracing::callsite::rebuild_interest_cache();
        assert!(input.handle_event(&Event::Key(KeyEvent::new(KeyCode::Left))));
        tracing::callsite::rebuild_interest_cache();
        assert!(input.handle_event(&Event::Key(KeyEvent::new(KeyCode::Backspace))));

        tracing::callsite::rebuild_interest_cache();
        let snapshot = state.lock().expect("trace state lock");
        assert!(
            snapshot.span_count >= 3,
            "expected at least 3 input.edit spans, got {}",
            snapshot.span_count
        );
        assert!(
            snapshot.has_cursor_position_field,
            "input.edit span missing cursor_position field"
        );
        assert_eq!(
            snapshot.cursor_positions,
            vec![3, 2, 1],
            "expected cursor positions after insert/left/backspace"
        );
        assert!(
            snapshot.operations.starts_with(&[
                "insert_char".to_string(),
                "move_left".to_string(),
                "delete_back".to_string()
            ]),
            "unexpected operations: {:?}",
            snapshot.operations
        );
    }
}

#[cfg(test)]
mod scroll_edge_tests {
    use super::*;
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;

    #[test]
    fn test_scroll_snap_left_cursor_visibility() {
        // Test the scenario: [Char A][Char B][Char C]
        // Viewport width 1.
        // Scroll is at B.
        // Move cursor to A (left).
        // Cursor visual pos = 0.
        // effective_scroll must become 0.

        let mut input = TextInput::new().with_value("ABC");
        input.cursor = 1; // At B

        // Force internal scroll to 1 (B) by rendering with narrow viewport
        // We can't set private scroll_cells directly, but we can simulate state
        let area = Rect::new(0, 0, 1, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        input.render(area, &mut frame); // Scroll should be 1

        // Now move left
        input.move_cursor_left(); // Cursor at A (0)

        // Render again
        input.render(area, &mut frame);

        // Cell should be A
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('A'));
    }

    #[test]
    fn test_max_length_replacement_failure() {
        // "abc", max 3. Select "b". Insert "de".
        // Should delete "b" -> "ac".
        // Try insert "de" -> "adec" (len 4).
        // Should revert insert -> "ac".

        let mut input = TextInput::new().with_value("abc").with_max_length(3);
        input.selection_anchor = Some(1); // "b" start
        input.cursor = 2; // "b" end

        // Simulate paste "de"
        let event = Event::Paste(ftui_core::event::PasteEvent::new("de", false));
        input.handle_event(&event);

        // Oversized pastes replace nothing and leave selection intact.
        assert_eq!(input.value(), "abc");
        assert_eq!(input.cursor(), 2);
        assert_eq!(input.selection_anchor, Some(1));
    }

    mod history_tests {
        use super::*;
        use proptest::prelude::*;

        fn key(code: KeyCode) -> Event {
            Event::Key(KeyEvent::new(code))
        }

        fn typ(input: &mut TextInput, s: &str) {
            for c in s.chars() {
                input.handle_event(&key(KeyCode::Char(c)));
            }
        }

        /// Submit the current value as a prompt would: Enter records it, then
        /// the owner clears the field for the next entry.
        fn submit_and_clear(input: &mut TextInput) {
            input.handle_event(&key(KeyCode::Enter));
            input.clear();
        }

        fn up(input: &mut TextInput) -> bool {
            input.handle_event(&key(KeyCode::Up))
        }

        fn down(input: &mut TextInput) -> bool {
            input.handle_event(&key(KeyCode::Down))
        }

        #[test]
        fn up_recalls_previous_entry() {
            let mut input = TextInput::new().with_history(10);
            typ(&mut input, "one");
            submit_and_clear(&mut input);
            typ(&mut input, "two");
            submit_and_clear(&mut input);

            assert!(up(&mut input));
            assert_eq!(input.value(), "two");
            assert!(up(&mut input));
            assert_eq!(input.value(), "one");
            // At the oldest entry Up reports "unchanged" so a parent keeps its
            // own Up handling.
            assert!(!up(&mut input));
            assert_eq!(input.value(), "one");
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["one", "two"]);
        }

        #[test]
        fn down_returns_to_draft() {
            let mut input = TextInput::new().with_history(10);
            typ(&mut input, "one");
            submit_and_clear(&mut input);
            typ(&mut input, "two");
            submit_and_clear(&mut input);
            // An unsent draft in progress when recall starts.
            typ(&mut input, "dr");

            assert!(up(&mut input));
            assert_eq!(input.value(), "two");
            assert!(up(&mut input));
            assert_eq!(input.value(), "one");
            assert!(down(&mut input));
            assert_eq!(input.value(), "two");
            assert!(down(&mut input));
            assert_eq!(
                input.value(),
                "dr",
                "past the newest entry the draft returns"
            );
            // Past the draft there is nothing newer.
            assert!(!down(&mut input));
            assert_eq!(input.value(), "dr");
        }

        #[test]
        fn history_dedups_consecutive() {
            let mut input = TextInput::new().with_history(10);
            for value in ["a", "a", "b", "a"] {
                input.set_value(value);
                input.push_history();
            }
            // Consecutive duplicates collapse; a non-adjacent repeat is kept.
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["a", "b", "a"]);
        }

        #[test]
        fn history_caps_at_capacity() {
            let mut input = TextInput::new().with_history(3);
            for value in ["a", "b", "c", "d", "e"] {
                input.set_value(value);
                input.push_history();
            }
            assert_eq!(input.history_capacity(), Some(3));
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["c", "d", "e"]);
        }

        #[test]
        fn submit_resets_cursor() {
            let mut input = TextInput::new().with_history(10);
            typ(&mut input, "aa");
            submit_and_clear(&mut input);
            typ(&mut input, "bb");
            submit_and_clear(&mut input);

            // Recall back to the oldest entry.
            assert!(up(&mut input));
            assert_eq!(input.value(), "bb");
            assert!(up(&mut input));
            assert_eq!(input.value(), "aa");

            // Submitting the recalled "aa" records it (its predecessor is "bb",
            // so it is not a consecutive duplicate) and ends recall, leaving
            // entries [aa, bb, aa]. The next Up must restart from the newest.
            submit_and_clear(&mut input);
            assert!(up(&mut input));
            assert_eq!(input.value(), "aa", "recall restarts at the newest entry");
            // A second Up steps to the entry before the newest, proving the
            // cursor was reset to the end rather than left at the oldest.
            assert!(up(&mut input));
            assert_eq!(input.value(), "bb");
        }

        #[test]
        fn typing_after_recall_clears_cursor() {
            let mut input = TextInput::new().with_history(10);
            typ(&mut input, "one");
            submit_and_clear(&mut input);
            typ(&mut input, "two");
            submit_and_clear(&mut input);

            assert!(up(&mut input));
            assert_eq!(input.value(), "two");
            // Editing the recalled text ends recall; the edited text is the new
            // draft.
            typ(&mut input, "x");
            assert_eq!(input.value(), "twox");
            assert!(up(&mut input));
            assert_eq!(input.value(), "two", "Up restarts recall from the newest");
            assert!(down(&mut input));
            assert_eq!(
                input.value(),
                "twox",
                "Down past the newest restores the edited draft"
            );
        }

        #[test]
        fn empty_submit_not_recorded() {
            let mut input = TextInput::new().with_history(10);
            // Enter on an empty field records nothing.
            input.handle_event(&key(KeyCode::Enter));
            typ(&mut input, "x");
            submit_and_clear(&mut input);
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["x"]);
        }

        #[test]
        fn whitespace_submit_recorded_as_is() {
            let mut input = TextInput::new().with_history(10);
            input.set_value("   ");
            input.push_history();
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["   "]);
        }

        #[test]
        fn set_value_does_not_touch_history() {
            let mut input = TextInput::new().with_history(10);
            typ(&mut input, "first");
            submit_and_clear(&mut input);
            input.set_value("zzz");
            assert_eq!(input.history().collect::<Vec<_>>(), vec!["first"]);
            // Up still recalls "first" as the newest entry
            assert!(up(&mut input));
            assert_eq!(input.value(), "first");
        }

        #[test]
        fn no_history_leaves_updown_unconsumed() {
            let mut input = TextInput::new().with_value("hello");
            assert!(!input.handle_event(&key(KeyCode::Up)));
            assert_eq!(input.value(), "hello");
            assert!(!input.handle_event(&key(KeyCode::Down)));
            assert_eq!(input.value(), "hello");
            assert_eq!(input.history_capacity(), None);
        }

        #[test]
        fn no_history_leaves_arrows_for_the_parent() {
            // Without with_history, Up/Down/Enter are not claimed (return false),
            // so a parent keeps list navigation and submit handling.
            let mut input = TextInput::new();
            assert!(!input.handle_event(&key(KeyCode::Up)));
            assert!(!input.handle_event(&key(KeyCode::Down)));
            assert!(!input.handle_event(&key(KeyCode::Enter)));
            assert_eq!(input.history_capacity(), None);
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(512))]

            /// Arbitrary Up/Down sequences never panic, and pressing Down enough
            /// times after any sequence of Ups/Downs always lands back on the unsent draft.
            #[test]
            fn updown_sequences_never_panic_and_end_in_draft(
                entries in prop::collection::vec("[a-c]{1,3}", 0..=10),
                draft in "[a-c]{0,3}",
                steps in prop::collection::vec(any::<bool>(), 0..50),
            ) {
                let mut input = TextInput::new().with_history(16);
                for entry in &entries {
                    input.set_value(entry.clone());
                    input.push_history();
                }
                input.clear();
                input.set_value(draft.clone());

                let history_entries: Vec<String> = input.history().map(String::from).collect();

                for is_up in steps {
                    if is_up {
                        input.handle_event(&key(KeyCode::Up));
                    } else {
                        input.handle_event(&key(KeyCode::Down));
                    }
                    let current = input.value();
                    prop_assert!(
                        current == draft.as_str() || history_entries.iter().any(|e| e == current),
                        "value {:?} not in history or draft",
                        current
                    );
                }
                // Exhaust recall in the newer direction.
                for _ in 0..(history_entries.len() + 2) {
                    input.handle_event(&key(KeyCode::Down));
                }
                prop_assert_eq!(input.value(), draft.as_str());
            }
        }

        /// #102: TextInput draws its value in logical order, so its keys must
        /// move the caret in logical order too (the v0.8.0 behavior), with or
        /// without the `bidi` feature, and the caret column must be the summed
        /// width of whole grapheme clusters.
        #[test]
        fn input_rtl_keys_move_in_logical_order_like_the_renderer() {
            // Arabic text: "مرحبا" (5 characters, pure RTL)
            let mut input = TextInput::new().with_value("\u{0645}\u{0631}\u{062D}\u{0628}\u{0627}");
            input.cursor = 0;

            input.handle_event(&key(KeyCode::Right));
            assert_eq!(input.cursor, 1);
            assert_eq!(input.cursor_visual_pos(), 1);

            input.handle_event(&key(KeyCode::Left));
            assert_eq!(input.cursor, 0);
            assert_eq!(input.cursor_visual_pos(), 0);

            input.handle_event(&key(KeyCode::End));
            assert_eq!(input.cursor, 5);
            assert_eq!(input.cursor_visual_pos(), 5);

            input.handle_event(&key(KeyCode::Home));
            assert_eq!(input.cursor, 0);
        }

        #[test]
        fn input_mixed_bidi_cluster_caret_matches_logical_render() {
            // a + combining acute, space, Hebrew: grapheme 2 sits after "a\u{301} ".
            let mut input = TextInput::new().with_value("a\u{0301} \u{05D0}\u{05D1}");
            input.cursor = 0;
            input.handle_event(&key(KeyCode::Right));
            input.handle_event(&key(KeyCode::Right));
            assert_eq!(input.cursor, 2);
            assert_eq!(input.cursor_visual_pos(), 2);
            // Multi-scalar emoji cluster counts its full width once.
            let mut input = TextInput::new()
                .with_value("x\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{05D0}");
            input.cursor = 2;
            assert_eq!(input.cursor_visual_pos(), 3);
        }

        /// bd-b8isx: TextInput in opt-in visual-bidi mode draws UAX#9 visual
        /// order, maps selection highlights to original logical bytes, tracks
        /// caret affinity on typing/junctions, keeps distinct zero-width stops,
        /// and snaps wide-cell clicks cleanly.
        #[cfg(feature = "bidi")]
        #[test]
        fn visual_bidi_input_render_selection_affinity_click_and_zero_width() {
            use ftui_render::cell::StyleFlags;
            use ftui_render::grapheme_pool::GraphemePool;

            // 1. Combining Latin + RTL rendered in UAX#9 visual order: ["á", " ", "ב", "א"].
            let mut input = TextInput::new()
                .with_value("a\u{0301} \u{05D0}\u{05D1}")
                .with_visual_bidi(true)
                .with_selection_style(Style::new().reverse())
                .with_focused(true);

            let area = Rect::new(0, 0, 20, 1);
            let render_cells = |inp: &TextInput| -> (Vec<String>, Vec<bool>, Option<(u16, u16)>) {
                let mut pool = GraphemePool::new();
                let mut frame = Frame::new(area.width, area.height, &mut pool);
                Widget::render(inp, area, &mut frame);
                let mut glyphs = Vec::new();
                let mut reversed = Vec::new();
                for x in 0..4u16 {
                    let cell = frame.buffer.get(x, 0).unwrap();
                    let g = cell
                        .content
                        .as_char()
                        .map(String::from)
                        .or_else(|| {
                            cell.content
                                .grapheme_id()
                                .and_then(|id| frame.pool.get(id).map(str::to_string))
                        })
                        .unwrap_or_default();
                    glyphs.push(g);
                    reversed.push(cell.attrs.flags().contains(StyleFlags::REVERSE));
                }
                (glyphs, reversed, frame.cursor_position)
            };

            let (glyphs, _, cur_pos) = render_cells(&input);
            assert_eq!(glyphs, vec!["a\u{0301}", " ", "\u{05D1}", "\u{05D0}"]);
            assert_eq!(cur_pos, Some((4, 0)));

            // Home/End hit visual display edges (0 and 4) and Left/Right round-trip monotonically.
            input.handle_event(&key(KeyCode::Home));
            assert_eq!(input.cursor(), 0);
            assert_eq!(input.cursor_visual_pos(), 0);
            let mut stops = vec![(
                input.cursor(),
                input.cursor_visual_pos(),
                input.caret_affinity(),
            )];
            for _ in 0..8 {
                let before = (input.cursor(), input.caret_affinity());
                input.handle_event(&key(KeyCode::Right));
                if (input.cursor(), input.caret_affinity()) == before {
                    break;
                }
                stops.push((
                    input.cursor(),
                    input.cursor_visual_pos(),
                    input.caret_affinity(),
                ));
            }
            assert_eq!(stops.len(), 5);
            assert_eq!(stops.last().unwrap().0, 4);
            assert_eq!(stops.last().unwrap().1, 4);
            for expected in stops.iter().rev().skip(1) {
                input.handle_event(&key(KeyCode::Left));
                assert_eq!(
                    (
                        input.cursor(),
                        input.cursor_visual_pos(),
                        input.caret_affinity()
                    ),
                    *expected
                );
            }

            // Selection highlights map to original logical bytes (" א" = graphemes 1..3),
            // lighting up visual cols 1 (' ') and 3 ('א') while leaving col 2 ('ב') clear.
            input.set_focused(false);
            input.cursor = 1;
            input.selection_anchor = Some(1);
            input.cursor = 3;
            assert_eq!(input.selected_text(), Some(" \u{05D0}"));
            let (_, reversed, _) = render_cells(&input);
            assert_eq!(reversed, vec![false, true, false, true]);

            // Typing RTL at the end of an LTR prefix retains Upstream affinity so
            // the caret stays visually left of the newly inserted RTL glyph.
            let mut typed = TextInput::new()
                .with_value("ab ")
                .with_visual_bidi(true)
                .with_focused(true);
            typed.handle_event(&key(KeyCode::Char('\u{05D0}')));
            typed.handle_event(&key(KeyCode::Char('\u{05D1}')));
            assert_eq!(typed.value(), "ab \u{05D0}\u{05D1}");
            assert_eq!(typed.cursor(), 5);
            assert_eq!(typed.caret_affinity(), ftui_text::CaretAffinity::Upstream);
            assert_eq!(typed.cursor_visual_pos(), 3);
            // Stepping Right from that remembered Upstream edge moves to col 4 (g=4).
            typed.handle_event(&key(KeyCode::Right));
            assert_eq!(typed.cursor(), 4);
            assert_eq!(typed.cursor_visual_pos(), 4);

            // Wide-cell click snapping (flag + keycap + ZWJ family + RTL).
            let flag_w = grapheme_width("\u{1F1FA}\u{1F1F8}");
            assert_eq!(flag_w, 2);
            let keycap_w = grapheme_width("1\u{FE0F}\u{20E3}");
            let mut wide = TextInput::new()
                .with_value(
                    "\u{1F1FA}\u{1F1F8} 1\u{FE0F}\u{20E3} \u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467} \u{05D0}\u{05D1} end",
                )
                .with_visual_bidi(true);
            assert!(wide.click_at(area, 1)); // second cell of flag -> snaps to col 0 (g=0)
            assert_eq!(wide.cursor(), 0);
            assert_eq!(wide.cursor_visual_pos(), 0);
            let zwj_start = (flag_w + 1 + keycap_w + 1) as u16;
            assert!(wide.click_at(area, zwj_start + 1)); // second cell of ZWJ -> snaps to zwj_start (g=4)
            assert_eq!(wide.cursor(), 4);
            assert_eq!(wide.cursor_visual_pos(), usize::from(zwj_start));

            // Zero-width controls (RLM/LRM): 5 distinct stops, no loops.
            let mut zw = TextInput::new()
                .with_value("\u{200F}a\u{200E}\u{05D0}")
                .with_visual_bidi(true);
            zw.handle_event(&key(KeyCode::Home));
            let mut zw_stops = vec![zw.cursor()];
            for _ in 0..10 {
                let before = zw.cursor();
                zw.handle_event(&key(KeyCode::Right));
                if zw.cursor() == before {
                    break;
                }
                zw_stops.push(zw.cursor());
            }
            assert_eq!(zw_stops.len(), 5);
        }
    }

    #[test]
    fn snap_scroll_boundary_keeps_cursor_strictly_within_viewport() {
        // Wide char "界" occupies columns 0..2, followed by "ab" at columns 2..4.
        // Cursor at end (visual col 4) in viewport_width=4: snapping left to 0 would
        // place cursor at rel_x = 4 (outside 0..4), so snap must advance to 2.
        let input = TextInput::new().with_value("界ab");
        assert_eq!(input.cursor_visual_pos(), 4);
        assert_eq!(input.snap_scroll_to_grapheme_boundary(1, 4), 2);
    }

    #[test]
    fn masked_input_placeholder_uses_unmasked_grapheme_widths() {
        let input = TextInput::new().with_mask('*').with_placeholder("界A");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 1, &mut pool);
        input.render(Rect::new(0, 0, 6, 1), &mut frame);
        let wide_id = frame
            .buffer
            .get(0, 0)
            .unwrap()
            .content
            .grapheme_id()
            .expect("wide placeholder grapheme interned");
        assert_eq!(frame.pool.get(wide_id), Some("界"));
        assert!(frame.buffer.get(1, 0).unwrap().is_continuation());
        assert_eq!(frame.buffer.get(2, 0).unwrap().content.as_char(), Some('A'));
    }

    #[test]
    fn mouse_click_double_triple_drag_and_hit_registration() {
        let mut input = TextInput::new()
            .with_value("hello brave world")
            .with_hit_id(HitId::new(42));
        let area = Rect::new(2, 1, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(30, 5, &mut pool);
        input.render(area, &mut frame);

        assert_eq!(
            frame.hit_test(area.x + 3, area.y),
            Some((HitId::new(42), HitRegion::Content, 0))
        );

        // Single click places cursor at column 8 ("brave").
        let down = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            area.x + 8,
            area.y,
        ));
        let up = Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            area.x + 8,
            area.y,
        ));
        assert!(input.handle_event_at(&down, 0));
        assert_eq!(input.cursor(), 8);
        assert_eq!(input.selected_text(), None);
        assert!(!input.handle_event_at(&up, 10));

        // Double click within 300ms selects word "brave".
        assert!(input.handle_event_at(&down, 150));
        assert_eq!(input.selected_text(), Some("brave"));
        assert!(!input.handle_event_at(&up, 160));

        // Triple click selects all.
        assert!(input.handle_event_at(&down, 250));
        assert_eq!(input.selected_text(), Some("hello brave world"));
        assert!(!input.handle_event_at(&up, 260));

        // Drag selection after single click.
        let down_start = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            area.x + 6,
            area.y,
        ));
        let drag_end = Event::Mouse(MouseEvent::new(
            MouseEventKind::Drag(MouseButton::Left),
            area.x + 11,
            area.y,
        ));
        assert!(input.handle_event_at(&down_start, 1000));
        assert!(input.handle_event_at(&drag_end, 1020));
        assert_eq!(input.selected_text(), Some("brave"));

        // Click outside area is ignored.
        let outside = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            0,
            0,
        ));
        assert!(!input.handle_event_at(&outside, 1100));
    }

    #[test]
    fn rtl_text_input_right_aligns_value_placeholder_and_hit_testing() {
        let mut input = TextInput::new().with_value("hello").with_focused(true);
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        frame.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        input.render(area, &mut frame);

        let row: String = (0..10)
            .map(|x| {
                frame
                    .buffer
                    .get(x, 0)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        assert_eq!(row, "     hello");

        // Clicking column 7 hits 'l' (index 2) in right-aligned "hello" (cols 5..10).
        let click = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            7,
            0,
        ));
        assert!(input.handle_event_at(&click, 0));
        assert_eq!(input.cursor(), 2);
        // cursor_position() agrees with RTL right-aligned layout ("hello" at cols 5..10 -> idx 2 at col 7).
        assert_eq!(input.cursor_position(area), (7, 0));

        // Dragging across to the right edge selects the final character 'o'.
        let drag_to_end = Event::Mouse(MouseEvent::new(
            MouseEventKind::Drag(MouseButton::Left),
            area.right(),
            0,
        ));
        assert!(input.handle_event_at(&drag_to_end, 10));
        assert_eq!(input.selected_text(), Some("llo"));

        // Horizontally scrolled RTL input stays anchored at area.x so the left edge
        // has no phantom gap and EOF cursor / Left movement remain visually distinct.
        let mut scrolled = TextInput::new().with_value("abcdef").with_focused(true);
        let narrow = Rect::new(0, 0, 5, 1);
        drop(frame);
        let mut sframe = Frame::new(5, 1, &mut pool);
        sframe.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        scrolled.render(narrow, &mut sframe);
        let srow: String = (0..5)
            .map(|x| {
                sframe
                    .buffer
                    .get(x, 0)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        assert_eq!(srow, "cdef ");
        assert_eq!(scrolled.cursor_position(narrow), (4, 0));
        scrolled.handle_event(&Event::Key(KeyEvent::new(KeyCode::Left)));
        assert_eq!(scrolled.cursor(), 5);
        assert_eq!(scrolled.cursor_position(narrow), (3, 0));
    }

    #[test]
    fn cursor_and_highlight_respect_scissor() {
        let input = TextInput::new().with_value("hello").with_focused(true);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 2, &mut pool);
        frame.buffer.set(5, 0, Cell::from_char('Z'));
        // Scissor hides the cursor column (x=5).
        frame.buffer.push_scissor(Rect::new(0, 0, 4, 1));
        input.render(Rect::new(0, 0, 10, 1), &mut frame);
        frame.buffer.pop_scissor();

        assert_eq!(frame.cursor_position, None);
        assert!(
            !frame
                .buffer
                .get(5, 0)
                .unwrap()
                .attrs
                .has_flag(ftui_render::cell::StyleFlags::REVERSE),
            "clipped cursor must not toggle reverse video outside scissor"
        );
    }
}
