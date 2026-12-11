//! Help widget for displaying keybinding lists.
//!
//! Renders a styled list of key/description pairs for showing available
//! keyboard shortcuts in a TUI application.
//!
//! # Example
//!
//! ```
//! use ftui_widgets::help::{Help, HelpEntry};
//!
//! let help = Help::new()
//!     .entry("q", "quit")
//!     .entry("^s", "save")
//!     .entry("?", "toggle help");
//!
//! assert_eq!(help.entries().len(), 3);
//! ```

use crate::hint_ranker::{HintContext, HintRanker, RankingEvidence};
use crate::{StatefulWidget, Widget, clear_text_area, draw_text_span};
use ftui_core::geometry::Rect;
use ftui_core::keybinding::{ContextId, KeyMap};
use ftui_render::budget::DegradationLevel;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, GraphemeId, PackedRgba};
use ftui_render::frame::{Frame, TextDirection};
use ftui_render::grapheme_pool::GraphemePool;
use ftui_style::Style;
use ftui_style::StyleFlags;
use ftui_text::wrap::display_width;
use std::hash::{Hash, Hasher};

/// Category for organizing help entries into logical groups.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub enum HelpCategory {
    /// General/uncategorized keybinding.
    #[default]
    General,
    /// Navigation keys (arrows, page up/down, home/end, etc.).
    Navigation,
    /// Editing actions (cut, copy, paste, undo, redo, etc.).
    Editing,
    /// File operations (save, open, close, new, etc.).
    File,
    /// View/display controls (zoom, scroll, toggle panels, etc.).
    View,
    /// Application-level shortcuts (quit, settings, help, etc.).
    Global,
    /// Custom category with a user-defined label.
    Custom(String),
}

impl HelpCategory {
    /// Return a display label for this category.
    #[must_use]
    pub fn label(&self) -> &str {
        match self {
            Self::General => "General",
            Self::Navigation => "Navigation",
            Self::Editing => "Editing",
            Self::File => "File",
            Self::View => "View",
            Self::Global => "Global",
            Self::Custom(s) => s,
        }
    }
}

/// A single keybinding entry in the help view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelpEntry {
    /// The key or key combination (e.g. "^C", "↑/k").
    pub key: String,
    /// Description of what the key does.
    pub desc: String,
    /// Whether this entry is enabled (disabled entries are hidden).
    pub enabled: bool,
    /// Category for grouping related entries.
    pub category: HelpCategory,
}

impl HelpEntry {
    /// Create a new enabled help entry.
    #[must_use]
    pub fn new(key: impl Into<String>, desc: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            desc: desc.into(),
            enabled: true,
            category: HelpCategory::default(),
        }
    }

    /// Set whether this entry is enabled.
    #[must_use]
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Set the category for this entry.
    #[must_use]
    pub fn with_category(mut self, category: HelpCategory) -> Self {
        self.category = category;
        self
    }
}

/// Display mode for the help widget.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HelpMode {
    /// Short inline mode: entries separated by a bullet on one line.
    #[default]
    Short,
    /// Full mode: entries stacked vertically with aligned columns.
    Full,
}

/// Help widget that renders keybinding entries.
///
/// In [`HelpMode::Short`] mode, entries are shown inline separated by a bullet
/// character, truncated with an ellipsis if they exceed the available width.
///
/// In [`HelpMode::Full`] mode, entries are rendered in a vertical list with
/// keys and descriptions in aligned columns.
#[derive(Debug, Clone)]
pub struct Help {
    entries: Vec<HelpEntry>,
    mode: HelpMode,
    /// Separator between entries in short mode.
    separator: String,
    /// Ellipsis shown when truncated.
    ellipsis: String,
    /// Style for key text.
    key_style: Style,
    /// Style for description text.
    desc_style: Style,
    /// Style for separator/ellipsis.
    separator_style: Style,
    /// Hint ids assigned by [`Help::register_with_ranker`], parallel to
    /// `entries`; empty until a ranker has been attached.
    hint_ids: Vec<usize>,
    /// Optional localized accessibility group label (default: `"Keyboard shortcuts"`).
    a11y_label: Option<String>,
}

/// Cached render state for [`Help`], enabling incremental layout reuse and
/// dirty-rect updates for keybinding hint panels.
///
/// # Invariants
/// - Layout is reused only when entry count and slot widths remain compatible.
/// - Dirty rects always cover the full prior slot width for changed entries.
/// - Layout rebuilds on any change that could cause reflow.
///
/// # Failure Modes
/// - If a changed entry exceeds its cached slot width, we rebuild the layout.
/// - If enabled entry count changes, we rebuild the layout.
#[derive(Debug, Default)]
pub struct HelpRenderState {
    cache: Option<HelpCache>,
    enabled_indices: Vec<usize>,
    dirty_indices: Vec<usize>,
    dirty_rects: Vec<Rect>,
    stats: HelpCacheStats,
}

/// Cache hit/miss statistics for [`HelpRenderState`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HelpCacheStats {
    pub hits: u64,
    pub misses: u64,
    pub dirty_updates: u64,
    pub layout_rebuilds: u64,
}

impl HelpRenderState {
    /// Return cache statistics.
    #[must_use]
    pub fn stats(&self) -> HelpCacheStats {
        self.stats
    }

    /// Clear recorded dirty rects.
    pub fn clear_dirty_rects(&mut self) {
        self.dirty_rects.clear();
    }

    /// Take dirty rects for logging/inspection.
    #[must_use]
    pub fn take_dirty_rects(&mut self) -> Vec<Rect> {
        std::mem::take(&mut self.dirty_rects)
    }

    /// Read dirty rects without clearing.
    #[must_use]
    pub fn dirty_rects(&self) -> &[Rect] {
        &self.dirty_rects
    }

    /// Reset cache stats (useful for perf logging).
    pub fn reset_stats(&mut self) {
        self.stats = HelpCacheStats::default();
    }
}

#[derive(Debug)]
struct HelpCache {
    buffer: Buffer,
    layout: HelpLayout,
    key: LayoutKey,
    entry_hashes: Vec<u64>,
    enabled_count: usize,
    /// Snapshot of interned graphemes referenced by `buffer` so cache hits
    /// invalidate cleanly if `GraphemePool::gc()` or `clear()` swept a slot.
    graphemes: Vec<(GraphemeId, String)>,
}

fn snapshot_buffer_graphemes(buffer: &Buffer, pool: &GraphemePool) -> Vec<(GraphemeId, String)> {
    let mut graphemes: Vec<(GraphemeId, String)> = Vec::new();
    for cell in buffer.cells() {
        if let Some(id) = cell.content.grapheme_id()
            && !graphemes.iter().any(|(existing, _)| *existing == id)
            && let Some(text) = pool.get(id)
        {
            graphemes.push((id, text.to_owned()));
        }
    }
    graphemes
}

impl HelpCache {
    fn graphemes_live(&self, pool: &GraphemePool) -> bool {
        self.graphemes
            .iter()
            .all(|(id, text)| pool.get(*id) == Some(text.as_str()))
    }
}

#[derive(Debug, Clone)]
struct HelpLayout {
    mode: HelpMode,
    width: u16,
    rtl: bool,
    entries: Vec<EntrySlot>,
    ellipsis: Option<EllipsisSlot>,
    max_key_width: usize,
    separator_width: usize,
}

#[derive(Debug, Clone)]
struct EntrySlot {
    x: u16,
    y: u16,
    width: u16,
    key_width: usize,
}

#[derive(Debug, Clone)]
struct EllipsisSlot {
    x: u16,
    prefix_space: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct StyleKey {
    fg: Option<PackedRgba>,
    bg: Option<PackedRgba>,
    attrs: Option<StyleFlags>,
}

impl From<Style> for StyleKey {
    fn from(style: Style) -> Self {
        Self {
            fg: style.fg,
            bg: style.bg,
            attrs: style.attrs,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct LayoutKey {
    mode: HelpMode,
    width: u16,
    height: u16,
    separator_hash: u64,
    ellipsis_hash: u64,
    key_style: StyleKey,
    desc_style: StyleKey,
    separator_style: StyleKey,
    degradation: DegradationLevel,
    text_direction: TextDirection,
}

impl Default for Help {
    fn default() -> Self {
        Self::new()
    }
}

impl Help {
    /// Create a new help widget with no entries.
    #[must_use]
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            mode: HelpMode::Short,
            separator: " • ".to_string(),
            ellipsis: "…".to_string(),
            key_style: Style::new().bold(),
            desc_style: Style::default(),
            separator_style: Style::default(),
            hint_ids: Vec::new(),
            a11y_label: None,
        }
    }

    /// Override the accessibility group label (default: `"Keyboard shortcuts"`).
    ///
    /// Allows localized applications to translate the help bar's screen-reader
    /// landmark name without wrapping the widget.
    #[must_use]
    pub fn with_a11y_label(mut self, label: impl Into<String>) -> Self {
        self.a11y_label = Some(label.into());
        self
    }

    /// Build a help bar from a [`KeyMap`]: one entry per labelled binding
    /// that wins under `active` contexts (shadowed bindings are left out),
    /// with the chord's display text as the key and the label as the
    /// description. Unlabelled bindings have nothing to say and are skipped.
    ///
    /// Entries keep bind order; attach a ranker with
    /// [`Help::register_with_ranker`] and feed dispatched chords back through
    /// [`Help::record_used`] with `chord.to_string()` to reorder by use.
    #[must_use]
    pub fn from_keymap<A>(map: &KeyMap<A>, active: &[ContextId]) -> Self {
        let mut help = Self::new();
        for binding in map.bindings() {
            let Some(label) = binding.label.as_deref() else {
                continue;
            };
            let wins = map
                .lookup(&binding.chord, active)
                .exact
                .is_some_and(|winner| winner.id == binding.id);
            if wins {
                help.entries
                    .push(HelpEntry::new(binding.chord.to_string(), label));
            }
        }
        help
    }

    /// Register every entry with a [`HintRanker`] so the widget can be
    /// reordered by learned utility (see [`Help::apply_ranking`]).
    ///
    /// Each entry becomes one ranker hint whose display cost is the width of
    /// `"key desc"` in columns; the returned ids are in entry order, so callers
    /// can feed usage back with [`HintRanker::record_usage`] when a shortcut is
    /// pressed. Call this once after the entries are final; adding entries
    /// afterwards requires registering again.
    pub fn register_with_ranker(
        &mut self,
        ranker: &mut HintRanker,
        context: HintContext,
    ) -> Vec<usize> {
        self.hint_ids = self
            .entries
            .iter()
            .map(|entry| {
                let cost = (display_width(&entry.key) + 1 + display_width(&entry.desc)) as f64;
                ranker.register(
                    format!("{} {}", entry.key, entry.desc),
                    cost,
                    context.clone(),
                    0,
                )
            })
            .collect();
        self.hint_ids.clone()
    }

    /// Hint id of the entry at `index`, once registered with a ranker.
    #[must_use]
    pub fn hint_id(&self, index: usize) -> Option<usize> {
        self.hint_ids.get(index).copied()
    }

    /// Reorder the entries by the ranker's current utility ordering.
    ///
    /// The ranker decides (expected utility, a value-of-information
    /// exploration bonus, display cost, and a hysteresis margin that stops
    /// near-ties from flickering); this method only applies the order. Entries
    /// the ranker did not rank (for example filtered out by `context_key`)
    /// keep their relative order after the ranked ones. Returns the ranker's
    /// evidence ledger so callers can log why the hints are ordered this way.
    /// Does nothing if the entries were never registered or changed since.
    pub fn apply_ranking(
        &mut self,
        ranker: &mut HintRanker,
        context_key: Option<&str>,
    ) -> Vec<RankingEvidence> {
        if self.hint_ids.len() != self.entries.len() || self.entries.is_empty() {
            return Vec::new();
        }
        let (order, ledger) = ranker.rank(context_key);
        let position = |hint_id: usize| order.iter().position(|id| *id == hint_id);
        let mut indexed: Vec<(usize, usize)> = (0..self.entries.len())
            .map(|index| (index, position(self.hint_ids[index]).unwrap_or(usize::MAX)))
            .collect();
        // Stable sort: unranked entries (usize::MAX) keep their relative order.
        indexed.sort_by_key(|(_, rank)| *rank);
        let entries = std::mem::take(&mut self.entries);
        let hint_ids = std::mem::take(&mut self.hint_ids);
        let mut old_entries: Vec<Option<HelpEntry>> = entries.into_iter().map(Some).collect();
        for (index, _) in &indexed {
            self.entries
                .push(old_entries[*index].take().expect("entry moved once"));
            self.hint_ids.push(hint_ids[*index]);
        }
        ledger
    }

    /// Record that the shortcut labelled `key` was pressed.
    ///
    /// Looks the entry up by its key label, records a use for its hint and
    /// returns `true` when the key belongs to a registered entry. Call it
    /// from `update()` when a bound key fires; the next
    /// [`Help::apply_ranking`] moves frequently used shortcuts forward.
    pub fn record_used(&self, ranker: &mut HintRanker, key: &str) -> bool {
        let Some(index) = self.entries.iter().position(|entry| entry.key == key) else {
            return false;
        };
        match self.hint_ids.get(index) {
            Some(&id) => {
                ranker.record_usage(id);
                true
            }
            None => false,
        }
    }

    /// Record that the entries were displayed without being used.
    ///
    /// Call once per interaction round for every registered entry except the
    /// one that was used (`except_key`); the ranker treats it as negative
    /// evidence, so hints nobody acts on drift to the end of the bar.
    pub fn record_shown(&self, ranker: &mut HintRanker, except_key: Option<&str>) {
        for (entry, &id) in self.entries.iter().zip(&self.hint_ids) {
            if except_key.is_some_and(|key| key == entry.key) {
                continue;
            }
            ranker.record_shown_not_used(id);
        }
    }

    /// Add an entry to the help widget.
    #[must_use]
    pub fn entry(mut self, key: impl Into<String>, desc: impl Into<String>) -> Self {
        self.entries.push(HelpEntry::new(key, desc));
        self
    }

    /// Add a pre-built entry.
    #[must_use]
    pub fn with_entry(mut self, entry: HelpEntry) -> Self {
        self.entries.push(entry);
        self
    }

    /// Set all entries at once.
    #[must_use]
    pub fn with_entries(mut self, entries: Vec<HelpEntry>) -> Self {
        self.entries = entries;
        self
    }

    /// Set the display mode.
    #[must_use]
    pub fn with_mode(mut self, mode: HelpMode) -> Self {
        self.mode = mode;
        self
    }

    /// Set the separator used between entries in short mode.
    #[must_use]
    pub fn with_separator(mut self, sep: impl Into<String>) -> Self {
        self.separator = sep.into();
        self
    }

    /// Set the ellipsis string.
    #[must_use]
    pub fn with_ellipsis(mut self, ellipsis: impl Into<String>) -> Self {
        self.ellipsis = ellipsis.into();
        self
    }

    /// Set the style for key text.
    #[must_use]
    pub fn with_key_style(mut self, style: Style) -> Self {
        self.key_style = style;
        self
    }

    /// Set the style for description text.
    #[must_use]
    pub fn with_desc_style(mut self, style: Style) -> Self {
        self.desc_style = style;
        self
    }

    /// Set the style for separators and ellipsis.
    #[must_use]
    pub fn with_separator_style(mut self, style: Style) -> Self {
        self.separator_style = style;
        self
    }

    /// Get the entries.
    #[must_use]
    pub fn entries(&self) -> &[HelpEntry] {
        &self.entries
    }

    /// Get the current mode.
    #[must_use]
    pub fn mode(&self) -> HelpMode {
        self.mode
    }

    /// Toggle between short and full mode.
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            HelpMode::Short => HelpMode::Full,
            HelpMode::Full => HelpMode::Short,
        };
    }

    /// Add an entry mutably.
    pub fn push_entry(&mut self, entry: HelpEntry) {
        self.entries.push(entry);
    }

    /// Collect the enabled entries.
    fn enabled_entries(&self) -> Vec<&HelpEntry> {
        self.entries.iter().filter(|e| e.enabled).collect()
    }

    /// Render short mode: entries inline on one line.
    fn render_short(&self, area: Rect, frame: &mut Frame) {
        let entries = self.enabled_entries();
        if entries.is_empty() || area.width == 0 || area.height == 0 {
            return;
        }

        let deg = frame.buffer.degradation;
        let rtl = frame.text_direction.is_rtl();
        let sep_width = display_width(&self.separator);
        let ellipsis_width = display_width(&self.ellipsis);
        let max_x = area.right();
        let y = area.y;

        if rtl {
            let mut right_x = max_x;
            let mut emitted = false;
            let sep_style = if deg.apply_styling() {
                self.separator_style
            } else {
                Style::default()
            };
            let key_style = if deg.apply_styling() {
                self.key_style
            } else {
                Style::default()
            };
            let desc_style = if deg.apply_styling() {
                self.desc_style
            } else {
                Style::default()
            };

            for entry in &entries {
                if entry.key.is_empty() && entry.desc.is_empty() {
                    continue;
                }

                let sep_w = if emitted { sep_width } else { 0 };
                let key_w = display_width(&entry.key);
                let desc_w = display_width(&entry.desc);
                let item_w = key_w + 1 + desc_w;
                let total_item_w = sep_w + item_w;

                let space_left = (right_x as usize).saturating_sub(area.x as usize);
                if total_item_w > space_left {
                    let ell_total = if emitted {
                        ellipsis_width + 1
                    } else {
                        ellipsis_width
                    };
                    if ell_total <= space_left {
                        let ell_x = right_x.saturating_sub(ell_total as u16);
                        let next_x =
                            draw_text_span(frame, ell_x, y, &self.ellipsis, sep_style, right_x);
                        if emitted {
                            draw_text_span(frame, next_x, y, " ", sep_style, right_x);
                        }
                    }
                    break;
                }

                let slot_x = right_x.saturating_sub(total_item_w as u16);
                let mut draw_x = slot_x;
                draw_x = draw_text_span(frame, draw_x, y, &entry.desc, desc_style, right_x);
                draw_x = draw_text_span(frame, draw_x, y, " ", desc_style, right_x);
                draw_x = draw_text_span(frame, draw_x, y, &entry.key, key_style, right_x);
                if emitted {
                    draw_text_span(frame, draw_x, y, &self.separator, sep_style, right_x);
                }
                right_x = slot_x;
                emitted = true;
            }
            return;
        }

        let mut x = area.x;
        let mut emitted = false;

        for entry in &entries {
            if entry.key.is_empty() && entry.desc.is_empty() {
                continue;
            }

            // Separator before non-first emitted items
            let sep_w = if emitted { sep_width } else { 0 };

            // Calculate item width: key + " " + desc
            let key_w = display_width(&entry.key);
            let desc_w = display_width(&entry.desc);
            let item_w = key_w + 1 + desc_w;
            let total_item_w = sep_w + item_w;

            // Check if this item fits, accounting for possible ellipsis
            let space_left = (max_x as usize).saturating_sub(x as usize);
            if total_item_w > space_left {
                // Try to fit ellipsis
                let ell_total = if emitted {
                    1 + ellipsis_width
                } else {
                    ellipsis_width
                };
                if ell_total <= space_left {
                    let ellipsis_style = if deg.apply_styling() {
                        self.separator_style
                    } else {
                        Style::default()
                    };
                    if emitted {
                        x = draw_text_span(frame, x, y, " ", ellipsis_style, max_x);
                    }
                    draw_text_span(frame, x, y, &self.ellipsis, ellipsis_style, max_x);
                }
                break;
            }

            // Draw separator
            if emitted {
                if deg.apply_styling() {
                    x = draw_text_span(frame, x, y, &self.separator, self.separator_style, max_x);
                } else {
                    x = draw_text_span(frame, x, y, &self.separator, Style::default(), max_x);
                }
            }

            // Draw key
            if deg.apply_styling() {
                x = draw_text_span(frame, x, y, &entry.key, self.key_style, max_x);
                x = draw_text_span(frame, x, y, " ", self.desc_style, max_x);
                x = draw_text_span(frame, x, y, &entry.desc, self.desc_style, max_x);
            } else {
                let text = format!("{} {}", entry.key, entry.desc);
                x = draw_text_span(frame, x, y, &text, Style::default(), max_x);
            }
            emitted = true;
        }
    }

    /// Render full mode: entries stacked vertically with aligned columns.
    fn render_full(&self, area: Rect, frame: &mut Frame) {
        let entries = self.enabled_entries();
        if entries.is_empty() || area.width == 0 || area.height == 0 {
            return;
        }

        let deg = frame.buffer.degradation;

        // Find max key width for alignment
        let max_key_w = entries
            .iter()
            .filter(|e| !e.key.is_empty() || !e.desc.is_empty())
            .map(|e| display_width(&e.key))
            .max()
            .unwrap_or(0);

        let max_x = area.right();
        let rtl = frame.text_direction.is_rtl();
        let mut row: u16 = 0;
        let key_style = if deg.apply_styling() {
            self.key_style
        } else {
            Style::default()
        };
        let desc_style = if deg.apply_styling() {
            self.desc_style
        } else {
            Style::default()
        };

        for entry in &entries {
            if entry.key.is_empty() && entry.desc.is_empty() {
                continue;
            }
            if row >= area.height {
                break;
            }

            let y = area.y.saturating_add(row);
            let key_w = display_width(&entry.key);
            if rtl {
                let key_col_w = max_key_w.min(area.width as usize);
                let key_draw_w = key_w.min(key_col_w);
                let key_x = max_x.saturating_sub(key_draw_w as u16);
                draw_text_span(frame, key_x, y, &entry.key, key_style, max_x);
                let key_col_left = max_x.saturating_sub(key_col_w as u16);
                if key_col_left >= area.x.saturating_add(2) {
                    let desc_right = key_col_left.saturating_sub(2);
                    let avail = desc_right.saturating_sub(area.x) as usize;
                    let desc_w = display_width(&entry.desc).min(avail);
                    let desc_x = desc_right.saturating_sub(desc_w as u16);
                    draw_text_span(frame, desc_x, y, &entry.desc, desc_style, desc_right);
                }
            } else {
                let mut x = area.x;
                x = draw_text_span(frame, x, y, &entry.key, key_style, max_x);
                let pad = max_key_w.saturating_sub(key_w);
                for _ in 0..pad {
                    x = draw_text_span(frame, x, y, " ", Style::default(), max_x);
                }
                x = draw_text_span(frame, x, y, "  ", Style::default(), max_x);
                draw_text_span(frame, x, y, &entry.desc, desc_style, max_x);
            }

            row += 1;
        }
    }

    fn entry_hash(entry: &HelpEntry) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        entry.key.hash(&mut hasher);
        entry.desc.hash(&mut hasher);
        entry.enabled.hash(&mut hasher);
        entry.category.hash(&mut hasher);
        hasher.finish()
    }

    fn hash_str(value: &str) -> u64 {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    fn layout_key(
        &self,
        area: Rect,
        degradation: DegradationLevel,
        text_direction: TextDirection,
    ) -> LayoutKey {
        LayoutKey {
            mode: self.mode,
            width: area.width,
            height: area.height,
            separator_hash: Self::hash_str(&self.separator),
            ellipsis_hash: Self::hash_str(&self.ellipsis),
            key_style: StyleKey::from(self.key_style),
            desc_style: StyleKey::from(self.desc_style),
            separator_style: StyleKey::from(self.separator_style),
            degradation,
            text_direction,
        }
    }

    fn build_layout(&self, area: Rect, rtl: bool) -> HelpLayout {
        match self.mode {
            HelpMode::Short => self.build_short_layout(area, rtl),
            HelpMode::Full => self.build_full_layout(area, rtl),
        }
    }

    fn build_short_layout(&self, area: Rect, rtl: bool) -> HelpLayout {
        let mut entries = Vec::new();
        let mut ellipsis = None;
        let sep_width = display_width(&self.separator);
        let ellipsis_width = display_width(&self.ellipsis);
        let max_x = area.width;
        let mut x: u16 = 0;
        let mut right_x: u16 = area.width;
        let mut first = true;

        for entry in self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
        {
            let key_width = display_width(&entry.key);
            let desc_width = display_width(&entry.desc);
            let item_width = key_width + 1 + desc_width;
            let total_width = if first {
                item_width
            } else {
                sep_width + item_width
            };
            let space_left = if rtl {
                right_x as usize
            } else {
                (max_x as usize).saturating_sub(x as usize)
            };

            if total_width > space_left {
                let ell_total = if first {
                    ellipsis_width
                } else {
                    1 + ellipsis_width
                };
                if ell_total <= space_left {
                    let ell_x = if rtl {
                        right_x.saturating_sub(ell_total as u16)
                    } else {
                        x
                    };
                    ellipsis = Some(EllipsisSlot {
                        x: ell_x,
                        prefix_space: !first,
                    });
                }
                break;
            }

            let slot_x = if rtl {
                right_x.saturating_sub(total_width as u16)
            } else {
                x
            };
            entries.push(EntrySlot {
                x: slot_x,
                y: 0,
                width: total_width as u16,
                key_width,
            });
            if rtl {
                right_x = slot_x;
            } else {
                x = x.saturating_add(total_width as u16);
            }
            first = false;
        }

        HelpLayout {
            mode: HelpMode::Short,
            width: area.width,
            rtl,
            entries,
            ellipsis,
            max_key_width: 0,
            separator_width: sep_width,
        }
    }

    fn build_full_layout(&self, area: Rect, rtl: bool) -> HelpLayout {
        let mut max_key_width = 0usize;
        for entry in self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
        {
            let key_width = display_width(&entry.key);
            max_key_width = max_key_width.max(key_width);
        }

        let mut entries = Vec::new();
        let mut row: u16 = 0;
        for entry in self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
        {
            if row >= area.height {
                break;
            }
            let key_width = display_width(&entry.key);
            let desc_width = display_width(&entry.desc);
            let entry_width = max_key_width.saturating_add(2).saturating_add(desc_width);
            let slot_width = if rtl {
                area.width
            } else {
                entry_width.min(area.width as usize) as u16
            };
            entries.push(EntrySlot {
                x: 0,
                y: row,
                width: slot_width,
                key_width,
            });
            row = row.saturating_add(1);
        }

        HelpLayout {
            mode: HelpMode::Full,
            width: area.width,
            rtl,
            entries,
            ellipsis: None,
            max_key_width,
            separator_width: 0,
        }
    }

    fn render_cached(&self, area: Rect, frame: &mut Frame, layout: &HelpLayout) {
        match layout.mode {
            HelpMode::Short => self.render_short_cached(area, frame, layout),
            HelpMode::Full => self.render_full_cached(area, frame, layout),
        }
    }

    fn render_short_cached(&self, area: Rect, frame: &mut Frame, layout: &HelpLayout) {
        if (layout.entries.is_empty() && layout.ellipsis.is_none())
            || area.width == 0
            || area.height == 0
        {
            return;
        }

        let deg = frame.buffer.degradation;
        let max_x = area.right();
        let mut enabled_iter = self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()));

        for (idx, slot) in layout.entries.iter().enumerate() {
            let Some(entry) = enabled_iter.next() else {
                break;
            };
            let mut x = area.x.saturating_add(slot.x);
            let y = area.y.saturating_add(slot.y);
            let slot_max_x = x.saturating_add(slot.width).min(max_x);

            let sep_style = if deg.apply_styling() {
                self.separator_style
            } else {
                Style::default()
            };
            let key_style = if deg.apply_styling() {
                self.key_style
            } else {
                Style::default()
            };
            let desc_style = if deg.apply_styling() {
                self.desc_style
            } else {
                Style::default()
            };

            if layout.rtl {
                x = draw_text_span(frame, x, y, &entry.desc, desc_style, slot_max_x);
                x = draw_text_span(frame, x, y, " ", desc_style, slot_max_x);
                x = draw_text_span(frame, x, y, &entry.key, key_style, slot_max_x);
                if idx > 0 {
                    draw_text_span(frame, x, y, &self.separator, sep_style, slot_max_x);
                }
            } else {
                if idx > 0 {
                    x = draw_text_span(frame, x, y, &self.separator, sep_style, max_x);
                }
                x = draw_text_span(frame, x, y, &entry.key, key_style, max_x);
                x = draw_text_span(frame, x, y, " ", desc_style, max_x);
                draw_text_span(frame, x, y, &entry.desc, desc_style, max_x);
            }
        }

        if let Some(ellipsis) = &layout.ellipsis {
            let y = area.y.saturating_add(0);
            let mut x = area.x.saturating_add(ellipsis.x);
            let ellipsis_style = if deg.apply_styling() {
                self.separator_style
            } else {
                Style::default()
            };
            if layout.rtl {
                x = draw_text_span(frame, x, y, &self.ellipsis, ellipsis_style, max_x);
                if ellipsis.prefix_space {
                    draw_text_span(frame, x, y, " ", ellipsis_style, max_x);
                }
            } else {
                if ellipsis.prefix_space {
                    x = draw_text_span(frame, x, y, " ", ellipsis_style, max_x);
                }
                draw_text_span(frame, x, y, &self.ellipsis, ellipsis_style, max_x);
            }
        }
    }

    fn render_full_cached(&self, area: Rect, frame: &mut Frame, layout: &HelpLayout) {
        if layout.entries.is_empty() || area.width == 0 || area.height == 0 {
            return;
        }

        let deg = frame.buffer.degradation;
        let max_x = area.right();

        let mut enabled_iter = self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()));

        for slot in layout.entries.iter() {
            let Some(entry) = enabled_iter.next() else {
                break;
            };

            let y = area.y.saturating_add(slot.y);
            let key_style = if deg.apply_styling() {
                self.key_style
            } else {
                Style::default()
            };
            let desc_style = if deg.apply_styling() {
                self.desc_style
            } else {
                Style::default()
            };

            if layout.rtl {
                let key_col_w = layout.max_key_width.min(area.width as usize);
                let key_draw_w = slot.key_width.min(key_col_w);
                let key_x = max_x.saturating_sub(key_draw_w as u16);
                draw_text_span(frame, key_x, y, &entry.key, key_style, max_x);
                let key_col_left = max_x.saturating_sub(key_col_w as u16);
                if key_col_left >= area.x.saturating_add(2) {
                    let desc_right = key_col_left.saturating_sub(2);
                    let avail = desc_right.saturating_sub(area.x) as usize;
                    let desc_w = display_width(&entry.desc).min(avail);
                    let desc_x = desc_right.saturating_sub(desc_w as u16);
                    draw_text_span(frame, desc_x, y, &entry.desc, desc_style, desc_right);
                }
            } else {
                let mut x = area.x.saturating_add(slot.x);
                x = draw_text_span(frame, x, y, &entry.key, key_style, max_x);
                let pad = layout.max_key_width.saturating_sub(slot.key_width);
                for _ in 0..pad {
                    x = draw_text_span(frame, x, y, " ", Style::default(), max_x);
                }
                x = draw_text_span(frame, x, y, "  ", Style::default(), max_x);
                draw_text_span(frame, x, y, &entry.desc, desc_style, max_x);
            }
        }
    }

    fn render_short_entry(
        &self,
        slot: &EntrySlot,
        entry: &HelpEntry,
        is_first: bool,
        rtl: bool,
        frame: &mut Frame,
    ) {
        let deg = frame.buffer.degradation;
        let max_x = slot.x.saturating_add(slot.width);

        let rect = Rect::new(slot.x, slot.y, slot.width, 1);
        frame.buffer.fill(rect, Cell::default());

        let sep_style = if deg.apply_styling() {
            self.separator_style
        } else {
            Style::default()
        };
        let key_style = if deg.apply_styling() {
            self.key_style
        } else {
            Style::default()
        };
        let desc_style = if deg.apply_styling() {
            self.desc_style
        } else {
            Style::default()
        };

        if rtl {
            let sep_w = if is_first {
                0
            } else {
                display_width(&self.separator)
            };
            let actual_w = display_width(&entry.desc)
                .saturating_add(1)
                .saturating_add(display_width(&entry.key))
                .saturating_add(sep_w);
            let mut x = max_x
                .saturating_sub(u16::try_from(actual_w).unwrap_or(u16::MAX))
                .max(slot.x);
            x = draw_text_span(frame, x, slot.y, &entry.desc, desc_style, max_x);
            x = draw_text_span(frame, x, slot.y, " ", desc_style, max_x);
            x = draw_text_span(frame, x, slot.y, &entry.key, key_style, max_x);
            if !is_first {
                draw_text_span(frame, x, slot.y, &self.separator, sep_style, max_x);
            }
        } else {
            let mut x = slot.x;
            if !is_first {
                x = draw_text_span(frame, x, slot.y, &self.separator, sep_style, max_x);
            }
            x = draw_text_span(frame, x, slot.y, &entry.key, key_style, max_x);
            x = draw_text_span(frame, x, slot.y, " ", desc_style, max_x);
            draw_text_span(frame, x, slot.y, &entry.desc, desc_style, max_x);
        }
    }

    fn render_full_entry(
        &self,
        slot: &EntrySlot,
        entry: &HelpEntry,
        layout: &HelpLayout,
        frame: &mut Frame,
    ) {
        let deg = frame.buffer.degradation;
        let max_x = slot.x.saturating_add(slot.width);

        let rect = Rect::new(slot.x, slot.y, slot.width, 1);
        frame.buffer.fill(rect, Cell::default());

        let key_style = if deg.apply_styling() {
            self.key_style
        } else {
            Style::default()
        };
        let desc_style = if deg.apply_styling() {
            self.desc_style
        } else {
            Style::default()
        };

        if layout.rtl {
            let key_col_w = layout.max_key_width.min(slot.width as usize);
            let key_draw_w = display_width(&entry.key).min(key_col_w);
            let key_x = max_x.saturating_sub(key_draw_w as u16);
            draw_text_span(frame, key_x, slot.y, &entry.key, key_style, max_x);
            let key_col_left = max_x.saturating_sub(key_col_w as u16);
            if key_col_left >= slot.x.saturating_add(2) {
                let desc_right = key_col_left.saturating_sub(2);
                let avail = desc_right.saturating_sub(slot.x) as usize;
                let desc_w = display_width(&entry.desc).min(avail);
                let desc_x = desc_right.saturating_sub(desc_w as u16);
                draw_text_span(frame, desc_x, slot.y, &entry.desc, desc_style, desc_right);
            }
        } else {
            let mut x = slot.x;
            x = draw_text_span(frame, x, slot.y, &entry.key, key_style, max_x);
            let pad = layout
                .max_key_width
                .saturating_sub(display_width(&entry.key));
            for _ in 0..pad {
                x = draw_text_span(frame, x, slot.y, " ", Style::default(), max_x);
            }
            x = draw_text_span(frame, x, slot.y, "  ", Style::default(), max_x);
            draw_text_span(frame, x, slot.y, &entry.desc, desc_style, max_x);
        }
    }
}

impl Help {
    fn push_a11y_nodes(&self, area: Rect, frame: &mut Frame) {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole};

        if !frame.a11y_enabled() {
            return;
        }
        let bounds = area.intersection(&frame.buffer.current_scissor());
        if bounds.is_empty() {
            return;
        }
        let enabled: Vec<&HelpEntry> = self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
            .collect();
        if enabled.is_empty() {
            return;
        }

        let base_id = A11yNodeInfo::stable_id_for(A11yRole::Group, area);
        let group_label = self.a11y_label.as_deref().unwrap_or("Keyboard shortcuts");
        let group = A11yNodeInfo::new(base_id, A11yRole::Group, bounds)
            .with_name(group_label)
            .with_description(format!("{} shortcuts", enabled.len()));

        frame.with_a11y_scope(group, |frame| {
            for (idx, entry) in enabled.into_iter().enumerate() {
                let label = if entry.desc.is_empty() {
                    entry.key.as_str()
                } else {
                    entry.desc.as_str()
                };
                let mut node = A11yNodeInfo::new(
                    base_id.wrapping_add(1).wrapping_add(idx as u64),
                    A11yRole::Label,
                    bounds,
                )
                .with_name(label);
                if !entry.key.is_empty() {
                    node = node.with_shortcut(&entry.key);
                }
                frame.push_a11y(node);
            }
        });
    }
}

impl ftui_a11y::Accessible for Help {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole};

        if area.is_empty() {
            return Vec::new();
        }
        let enabled: Vec<&HelpEntry> = self
            .entries
            .iter()
            .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
            .collect();
        if enabled.is_empty() {
            return Vec::new();
        }
        let base_id = A11yNodeInfo::stable_id_for(A11yRole::Group, area);
        let child_ids: Vec<u64> = (0..enabled.len())
            .map(|idx| base_id.wrapping_add(1).wrapping_add(idx as u64))
            .collect();

        let group_label = self.a11y_label.as_deref().unwrap_or("Keyboard shortcuts");
        let group = A11yNodeInfo::new(base_id, A11yRole::Group, area)
            .with_name(group_label)
            .with_description(format!("{} shortcuts", enabled.len()))
            .with_children(child_ids);

        let mut nodes = Vec::with_capacity(1 + enabled.len());
        nodes.push(group);
        for (idx, entry) in enabled.into_iter().enumerate() {
            let label = if entry.desc.is_empty() {
                entry.key.as_str()
            } else {
                entry.desc.as_str()
            };
            let mut node = A11yNodeInfo::new(
                base_id.wrapping_add(1).wrapping_add(idx as u64),
                A11yRole::Label,
                area,
            )
            .with_name(label)
            .with_parent(base_id);
            if !entry.key.is_empty() {
                node = node.with_shortcut(&entry.key);
            }
            nodes.push(node);
        }
        nodes
    }
}

impl Widget for Help {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty()
            || area.width == 0
            || area.height == 0
            || !frame.buffer.degradation.render_decorative()
        {
            return;
        }

        clear_text_area(frame, area, Style::default());

        match self.mode {
            HelpMode::Short => self.render_short(area, frame),
            HelpMode::Full => self.render_full(area, frame),
        }

        self.push_a11y_nodes(area, frame);
    }

    fn is_essential(&self) -> bool {
        false
    }
}

impl StatefulWidget for Help {
    type State = HelpRenderState;

    fn render(&self, area: Rect, frame: &mut Frame, state: &mut HelpRenderState) {
        if area.is_empty()
            || area.width == 0
            || area.height == 0
            || !frame.buffer.degradation.render_decorative()
        {
            state.cache = None;
            state.dirty_rects.clear();
            state.dirty_indices.clear();
            state.enabled_indices.clear();
            return;
        }

        state.dirty_rects.clear();
        state.dirty_indices.clear();

        let layout_key = self.layout_key(area, frame.buffer.degradation, frame.text_direction);
        let enabled_count = collect_enabled_indices(&self.entries, &mut state.enabled_indices);

        let cache_miss = state
            .cache
            .as_ref()
            .is_none_or(|cache| cache.key != layout_key || !cache.graphemes_live(frame.pool));

        if cache_miss {
            rebuild_cache(self, area, frame, state, layout_key, enabled_count);
            blit_cache(state.cache.as_ref(), area, frame);
            self.push_a11y_nodes(area, frame);
            return;
        }

        let cache = state
            .cache
            .as_mut()
            .expect("cache present after miss check");
        if enabled_count != cache.enabled_count {
            rebuild_cache(self, area, frame, state, layout_key, enabled_count);
            blit_cache(state.cache.as_ref(), area, frame);
            self.push_a11y_nodes(area, frame);
            return;
        }

        let mut layout_changed = false;
        let visible_count = cache.layout.entries.len();

        for (pos, entry_idx) in state.enabled_indices.iter().enumerate() {
            let entry = &self.entries[*entry_idx];
            let hash = Help::entry_hash(entry);

            if pos >= cache.entry_hashes.len() {
                layout_changed = true;
                break;
            }

            if hash != cache.entry_hashes[pos] {
                if pos >= visible_count || !entry_fits_slot(entry, pos, &cache.layout) {
                    layout_changed = true;
                    break;
                }
                cache.entry_hashes[pos] = hash;
                state.dirty_indices.push(pos);
            }
        }

        if layout_changed {
            rebuild_cache(self, area, frame, state, layout_key, enabled_count);
            blit_cache(state.cache.as_ref(), area, frame);
            self.push_a11y_nodes(area, frame);
            return;
        }

        if state.dirty_indices.is_empty() {
            state.stats.hits += 1;
            blit_cache(state.cache.as_ref(), area, frame);
            self.push_a11y_nodes(area, frame);
            return;
        }

        // Partial update: only changed entries are redrawn into the cached buffer.
        state.stats.dirty_updates += 1;

        let cache = state
            .cache
            .as_mut()
            .expect("cache present for dirty update");
        let mut cache_buffer = std::mem::take(&mut cache.buffer);
        cache_buffer.degradation = frame.buffer.degradation;
        {
            let mut cache_frame = Frame::from_buffer(cache_buffer, frame.pool);
            cache_frame.widget_budget = frame.widget_budget.clone();
            cache_frame.set_degradation(frame.buffer.degradation);
            cache_frame.text_direction = frame.text_direction;

            for idx in &state.dirty_indices {
                if let Some(entry_idx) = state.enabled_indices.get(*idx)
                    && let Some(slot) = cache.layout.entries.get(*idx)
                {
                    let entry = &self.entries[*entry_idx];
                    match cache.layout.mode {
                        HelpMode::Short => self.render_short_entry(
                            slot,
                            entry,
                            *idx == 0,
                            cache.layout.rtl,
                            &mut cache_frame,
                        ),
                        HelpMode::Full => {
                            self.render_full_entry(slot, entry, &cache.layout, &mut cache_frame)
                        }
                    }
                    state
                        .dirty_rects
                        .push(Rect::new(slot.x, slot.y, slot.width, 1));
                }
            }

            cache_buffer = cache_frame.buffer;
        }
        cache.graphemes = snapshot_buffer_graphemes(&cache_buffer, frame.pool);
        cache.buffer = cache_buffer;

        blit_cache(state.cache.as_ref(), area, frame);
        self.push_a11y_nodes(area, frame);
    }
}

fn collect_enabled_indices(entries: &[HelpEntry], out: &mut Vec<usize>) -> usize {
    out.clear();
    for (idx, entry) in entries.iter().enumerate() {
        if entry.enabled && (!entry.key.is_empty() || !entry.desc.is_empty()) {
            out.push(idx);
        }
    }
    out.len()
}

fn entry_fits_slot(entry: &HelpEntry, index: usize, layout: &HelpLayout) -> bool {
    match layout.mode {
        HelpMode::Short => {
            let entry_width = display_width(&entry.key) + 1 + display_width(&entry.desc);
            let slot = match layout.entries.get(index) {
                Some(slot) => slot,
                None => return false,
            };
            let sep_width = layout.separator_width;
            let max_width = if index == 0 {
                slot.width as usize
            } else {
                slot.width.saturating_sub(sep_width as u16) as usize
            };
            entry_width <= max_width
        }
        HelpMode::Full => {
            let key_width = display_width(&entry.key);
            let desc_width = display_width(&entry.desc);
            let entry_width = layout
                .max_key_width
                .saturating_add(2)
                .saturating_add(desc_width);
            let slot = match layout.entries.get(index) {
                Some(slot) => slot,
                None => return false,
            };
            if slot.width == layout.width {
                key_width <= layout.max_key_width
            } else {
                key_width <= layout.max_key_width && entry_width <= slot.width as usize
            }
        }
    }
}

fn rebuild_cache(
    help: &Help,
    area: Rect,
    frame: &mut Frame,
    state: &mut HelpRenderState,
    layout_key: LayoutKey,
    enabled_count: usize,
) {
    state.stats.misses += 1;
    state.stats.layout_rebuilds += 1;

    let layout_area = Rect::new(0, 0, area.width, area.height);
    let layout = help.build_layout(layout_area, frame.text_direction.is_rtl());

    let mut buffer = Buffer::new(area.width, area.height);
    buffer.degradation = frame.buffer.degradation;
    {
        let mut cache_frame = Frame::from_buffer(buffer, frame.pool);
        cache_frame.widget_budget = frame.widget_budget.clone();
        cache_frame.set_degradation(frame.buffer.degradation);
        cache_frame.text_direction = frame.text_direction;
        help.render_cached(layout_area, &mut cache_frame, &layout);
        buffer = cache_frame.buffer;
    }

    let mut entry_hashes = Vec::with_capacity(state.enabled_indices.len());
    for idx in &state.enabled_indices {
        entry_hashes.push(Help::entry_hash(&help.entries[*idx]));
    }

    let graphemes = snapshot_buffer_graphemes(&buffer, frame.pool);
    state.cache = Some(HelpCache {
        buffer,
        layout,
        key: layout_key,
        entry_hashes,
        enabled_count,
        graphemes,
    });
}

fn blit_cache(cache: Option<&HelpCache>, area: Rect, frame: &mut Frame) {
    let Some(cache) = cache else {
        return;
    };

    let src = Rect::new(
        0,
        0,
        area.width.min(cache.buffer.width()),
        area.height.min(cache.buffer.height()),
    );
    frame.buffer.copy_from(&cache.buffer, src, area.x, area.y);
}

/// Format for displaying key labels in hints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeyFormat {
    /// Plain key display: `q quit`
    #[default]
    Plain,
    /// Bracketed key display: `[q] quit`
    Bracketed,
}

/// A keybinding hints widget with category grouping and context-aware filtering.
///
/// Supports two entry scopes:
/// - **Global**: shortcuts always visible regardless of context.
/// - **Contextual**: shortcuts shown only when [`show_context`](Self::with_show_context)
///   is enabled (typically when a particular widget has focus).
///
/// In [`HelpMode::Full`] mode with categories enabled, entries are grouped
/// under category headers. In [`HelpMode::Short`] mode, entries are rendered
/// inline.
///
/// # Example
///
/// ```
/// use ftui_widgets::help::{KeybindingHints, HelpCategory, KeyFormat};
///
/// let hints = KeybindingHints::new()
///     .with_key_format(KeyFormat::Bracketed)
///     .global_entry("q", "quit")
///     .global_entry_categorized("Tab", "next", HelpCategory::Navigation)
///     .contextual_entry_categorized("^s", "save", HelpCategory::File);
///
/// assert_eq!(hints.global_entries().len(), 2);
/// assert_eq!(hints.contextual_entries().len(), 1);
/// ```
#[derive(Debug, Clone)]
pub struct KeybindingHints {
    global_entries: Vec<HelpEntry>,
    contextual_entries: Vec<HelpEntry>,
    key_format: KeyFormat,
    mode: HelpMode,
    key_style: Style,
    desc_style: Style,
    separator_style: Style,
    category_style: Style,
    separator: String,
    ellipsis: String,
    show_categories: bool,
    show_context: bool,
}

impl Default for KeybindingHints {
    fn default() -> Self {
        Self::new()
    }
}

impl KeybindingHints {
    /// Create a new hints widget with no entries.
    #[must_use]
    pub fn new() -> Self {
        Self {
            global_entries: Vec::new(),
            contextual_entries: Vec::new(),
            key_format: KeyFormat::default(),
            mode: HelpMode::Short,
            key_style: Style::new().bold(),
            desc_style: Style::default(),
            separator_style: Style::default(),
            category_style: Style::new().bold().underline(),
            separator: " • ".to_string(),
            ellipsis: "…".to_string(),
            show_categories: true,
            show_context: false,
        }
    }

    /// Build global keybinding hints from a [`KeyMap`]: one global entry per
    /// labelled binding that wins under `active` contexts (shadowed bindings
    /// are omitted).
    #[must_use]
    pub fn from_keymap<A>(map: &KeyMap<A>, active: &[ContextId]) -> Self {
        let mut hints = Self::new();
        for entry in Help::from_keymap(map, active).entries {
            hints
                .global_entries
                .push(entry.with_category(HelpCategory::Global));
        }
        hints
    }

    /// Add a global entry (always visible).
    #[must_use]
    pub fn global_entry(mut self, key: impl Into<String>, desc: impl Into<String>) -> Self {
        self.global_entries
            .push(HelpEntry::new(key, desc).with_category(HelpCategory::Global));
        self
    }

    /// Add a global entry with a specific category.
    #[must_use]
    pub fn global_entry_categorized(
        mut self,
        key: impl Into<String>,
        desc: impl Into<String>,
        category: HelpCategory,
    ) -> Self {
        self.global_entries
            .push(HelpEntry::new(key, desc).with_category(category));
        self
    }

    /// Add a contextual entry (shown when context is active).
    #[must_use]
    pub fn contextual_entry(mut self, key: impl Into<String>, desc: impl Into<String>) -> Self {
        self.contextual_entries.push(HelpEntry::new(key, desc));
        self
    }

    /// Add a contextual entry with a specific category.
    #[must_use]
    pub fn contextual_entry_categorized(
        mut self,
        key: impl Into<String>,
        desc: impl Into<String>,
        category: HelpCategory,
    ) -> Self {
        self.contextual_entries
            .push(HelpEntry::new(key, desc).with_category(category));
        self
    }

    /// Add a pre-built global entry.
    #[must_use]
    pub fn with_global_entry(mut self, entry: HelpEntry) -> Self {
        self.global_entries.push(entry);
        self
    }

    /// Add a pre-built contextual entry.
    #[must_use]
    pub fn with_contextual_entry(mut self, entry: HelpEntry) -> Self {
        self.contextual_entries.push(entry);
        self
    }

    /// Set the key display format.
    #[must_use]
    pub fn with_key_format(mut self, format: KeyFormat) -> Self {
        self.key_format = format;
        self
    }

    /// Set the display mode.
    #[must_use]
    pub fn with_mode(mut self, mode: HelpMode) -> Self {
        self.mode = mode;
        self
    }

    /// Set whether contextual entries are shown.
    #[must_use]
    pub fn with_show_context(mut self, show: bool) -> Self {
        self.show_context = show;
        self
    }

    /// Set whether category headers are shown in full mode.
    #[must_use]
    pub fn with_show_categories(mut self, show: bool) -> Self {
        self.show_categories = show;
        self
    }

    /// Set the style for key text.
    #[must_use]
    pub fn with_key_style(mut self, style: Style) -> Self {
        self.key_style = style;
        self
    }

    /// Set the style for description text.
    #[must_use]
    pub fn with_desc_style(mut self, style: Style) -> Self {
        self.desc_style = style;
        self
    }

    /// Set the style for separators.
    #[must_use]
    pub fn with_separator_style(mut self, style: Style) -> Self {
        self.separator_style = style;
        self
    }

    /// Set the style for category headers.
    #[must_use]
    pub fn with_category_style(mut self, style: Style) -> Self {
        self.category_style = style;
        self
    }

    /// Set the separator string for short mode.
    #[must_use]
    pub fn with_separator(mut self, sep: impl Into<String>) -> Self {
        self.separator = sep.into();
        self
    }

    /// Get the global entries.
    #[must_use]
    pub fn global_entries(&self) -> &[HelpEntry] {
        &self.global_entries
    }

    /// Get the contextual entries.
    #[must_use]
    pub fn contextual_entries(&self) -> &[HelpEntry] {
        &self.contextual_entries
    }

    /// Get the current mode.
    #[must_use]
    pub fn mode(&self) -> HelpMode {
        self.mode
    }

    /// Get the key format.
    #[must_use]
    pub fn key_format(&self) -> KeyFormat {
        self.key_format
    }

    /// Toggle between short and full mode.
    pub fn toggle_mode(&mut self) {
        self.mode = match self.mode {
            HelpMode::Short => HelpMode::Full,
            HelpMode::Full => HelpMode::Short,
        };
    }

    /// Set whether contextual entries are shown (mutable).
    pub fn set_show_context(&mut self, show: bool) {
        self.show_context = show;
    }

    /// Format a key string according to the current key format.
    fn format_key(&self, key: &str) -> String {
        match self.key_format {
            KeyFormat::Plain => key.to_string(),
            KeyFormat::Bracketed => format!("[{key}]"),
        }
    }

    /// Collect visible entries, applying scope filter and key formatting.
    #[must_use]
    pub fn visible_entries(&self) -> Vec<HelpEntry> {
        let mut entries = Vec::new();
        for e in &self.global_entries {
            if e.enabled {
                entries.push(HelpEntry {
                    key: self.format_key(&e.key),
                    desc: e.desc.clone(),
                    enabled: true,
                    category: e.category.clone(),
                });
            }
        }
        if self.show_context {
            for e in &self.contextual_entries {
                if e.enabled {
                    entries.push(HelpEntry {
                        key: self.format_key(&e.key),
                        desc: e.desc.clone(),
                        enabled: true,
                        category: e.category.clone(),
                    });
                }
            }
        }
        entries
    }

    /// Group entries by category, preserving insertion order within each group.
    fn grouped_entries(entries: &[HelpEntry]) -> Vec<(&HelpCategory, Vec<&HelpEntry>)> {
        let mut groups: Vec<(&HelpCategory, Vec<&HelpEntry>)> = Vec::new();
        for entry in entries {
            if let Some(group) = groups.iter_mut().find(|(cat, _)| **cat == entry.category) {
                group.1.push(entry);
            } else {
                groups.push((&entry.category, vec![entry]));
            }
        }
        groups
    }

    /// Render full mode with category headers.
    fn render_full_grouped(&self, entries: &[HelpEntry], area: Rect, frame: &mut Frame) {
        let groups = Self::grouped_entries(entries);
        let deg = frame.buffer.degradation;
        let max_x = area.right();
        let mut y = area.y;

        // Find max key width across all entries for alignment.
        let max_key_w = entries
            .iter()
            .map(|e| display_width(&e.key))
            .max()
            .unwrap_or(0);

        let rtl = frame.text_direction.is_rtl();

        for (i, (cat, group_entries)) in groups.iter().enumerate() {
            if y >= area.bottom() {
                break;
            }

            // Category header
            let cat_style = if deg.apply_styling() {
                self.category_style
            } else {
                Style::default()
            };
            let cat_x = if rtl {
                let cw = display_width(cat.label()).min(area.width as usize) as u16;
                max_x.saturating_sub(cw)
            } else {
                area.x
            };
            draw_text_span(frame, cat_x, y, cat.label(), cat_style, max_x);
            y += 1;

            // Entries in this category
            for entry in group_entries {
                if y >= area.bottom() {
                    break;
                }

                let key_style = if deg.apply_styling() {
                    self.key_style
                } else {
                    Style::default()
                };
                let desc_style = if deg.apply_styling() {
                    self.desc_style
                } else {
                    Style::default()
                };

                let key_w = display_width(&entry.key);
                if rtl {
                    let key_col_w = max_key_w.min(area.width as usize);
                    let key_draw_w = key_w.min(key_col_w);
                    let key_x = max_x.saturating_sub(key_draw_w as u16);
                    draw_text_span(frame, key_x, y, &entry.key, key_style, max_x);
                    let key_col_left = max_x.saturating_sub(key_col_w as u16);
                    if key_col_left >= area.x.saturating_add(2) {
                        let desc_right = key_col_left.saturating_sub(2);
                        let avail = desc_right.saturating_sub(area.x) as usize;
                        let desc_w = display_width(&entry.desc).min(avail);
                        let desc_x = desc_right.saturating_sub(desc_w as u16);
                        draw_text_span(frame, desc_x, y, &entry.desc, desc_style, desc_right);
                    }
                } else {
                    let mut x = area.x;
                    x = draw_text_span(frame, x, y, &entry.key, key_style, max_x);
                    let pad = max_key_w.saturating_sub(key_w);
                    for _ in 0..pad {
                        x = draw_text_span(frame, x, y, " ", Style::default(), max_x);
                    }
                    x = draw_text_span(frame, x, y, "  ", Style::default(), max_x);
                    draw_text_span(frame, x, y, &entry.desc, desc_style, max_x);
                }
                y += 1;
            }

            // Blank line between groups (except after last)
            if i + 1 < groups.len() {
                y += 1;
            }
        }

        if frame.a11y_enabled() {
            let bounds = area.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let enabled: Vec<&HelpEntry> = entries
                    .iter()
                    .filter(|e| e.enabled && (!e.key.is_empty() || !e.desc.is_empty()))
                    .collect();
                if !enabled.is_empty() {
                    use ftui_a11y::node::{A11yNodeInfo, A11yRole};
                    let base_id = A11yNodeInfo::stable_id_for(A11yRole::Group, area);
                    let group = A11yNodeInfo::new(base_id, A11yRole::Group, bounds)
                        .with_name("Keyboard shortcuts")
                        .with_description(format!("{} shortcuts", enabled.len()));
                    frame.with_a11y_scope(group, |frame| {
                        for (idx, entry) in enabled.into_iter().enumerate() {
                            let label = if entry.desc.is_empty() {
                                entry.key.as_str()
                            } else {
                                entry.desc.as_str()
                            };
                            let mut node = A11yNodeInfo::new(
                                base_id.wrapping_add(1).wrapping_add(idx as u64),
                                A11yRole::Label,
                                bounds,
                            )
                            .with_name(label);
                            if !entry.key.is_empty() {
                                node = node.with_shortcut(&entry.key);
                            }
                            frame.push_a11y(node);
                        }
                    });
                }
            }
        }
    }
}

impl ftui_a11y::Accessible for KeybindingHints {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        let help = Help::new()
            .with_mode(self.mode)
            .with_entries(self.visible_entries());
        ftui_a11y::Accessible::accessibility_nodes(&help, area)
    }
}

impl Widget for KeybindingHints {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty()
            || area.width == 0
            || area.height == 0
            || !frame.buffer.degradation.render_decorative()
        {
            return;
        }

        clear_text_area(frame, area, Style::default());

        let entries = self.visible_entries();
        if entries.is_empty() {
            return;
        }

        match self.mode {
            HelpMode::Short => {
                // In short mode, render all entries inline using Help widget.
                let help = Help::new()
                    .with_mode(HelpMode::Short)
                    .with_key_style(self.key_style)
                    .with_desc_style(self.desc_style)
                    .with_separator_style(self.separator_style)
                    .with_separator(self.separator.clone())
                    .with_ellipsis(self.ellipsis.clone())
                    .with_entries(entries);
                Widget::render(&help, area, frame);
            }
            HelpMode::Full => {
                if self.show_categories {
                    self.render_full_grouped(&entries, area, frame);
                } else {
                    let help = Help::new()
                        .with_mode(HelpMode::Full)
                        .with_key_style(self.key_style)
                        .with_desc_style(self.desc_style)
                        .with_entries(entries);
                    Widget::render(&help, area, frame);
                }
            }
        }
    }

    fn is_essential(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hint_ranker::RankerConfig;
    use ftui_render::buffer::Buffer;

    /// A shortcut that keeps getting used rises to the front; the others keep
    /// their relative order. The ranker's ledger comes back for logging.
    #[test]
    fn help_reorders_entries_by_learned_usage() {
        let mut help = Help::new()
            .entry("q", "quit")
            .entry("s", "save")
            .entry("?", "help");
        let mut ranker = HintRanker::new(RankerConfig::default());
        let ids = help.register_with_ranker(&mut ranker, HintContext::Global);
        assert_eq!(ids.len(), 3);
        assert_eq!(help.hint_id(2), Some(ids[2]));

        // "?" is used every time, "s" occasionally, "q" is shown but ignored.
        // (An entry with zero observations sits at its cold-start static
        // priority, so every entry gets evidence here.)
        for _ in 0..8 {
            ranker.record_usage(ids[2]);
            ranker.record_shown_not_used(ids[0]);
        }
        ranker.record_usage(ids[1]);
        ranker.record_shown_not_used(ids[1]);
        let ledger = help.apply_ranking(&mut ranker, None);
        assert_eq!(ledger.len(), 3, "one evidence row per hint");
        let keys: Vec<&str> = help.entries().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["?", "s", "q"], "ordered by learned utility");
        // ids follow their entries so later usage feedback still maps correctly.
        assert_eq!(help.hint_id(0), Some(ids[2]));
    }

    /// Apps feed usage back by key label: `record_used("s")` after the key
    /// fires and `record_shown` for the rest, and the bar reorders itself.
    #[test]
    fn help_usage_feedback_by_key_label_reorders_the_bar() {
        let mut help = Help::new()
            .entry("q", "quit")
            .entry("s", "save")
            .entry("?", "help");
        let mut ranker = HintRanker::new(RankerConfig::default());
        assert!(
            !help.record_used(&mut ranker, "s"),
            "nothing is registered yet, so nothing can be recorded"
        );
        let ids = help.register_with_ranker(&mut ranker, HintContext::Global);
        for _ in 0..8 {
            assert!(help.record_used(&mut ranker, "s"));
            help.record_shown(&mut ranker, Some("s"));
        }
        assert!(
            !help.record_used(&mut ranker, "zzz"),
            "unknown labels are ignored"
        );

        help.apply_ranking(&mut ranker, None);
        let keys: Vec<&str> = help.entries().iter().map(|e| e.key.as_str()).collect();
        assert_eq!(
            keys,
            vec!["s", "q", "?"],
            "used first; the ignored two keep their order"
        );
        assert_eq!(
            help.hint_id(0),
            Some(ids[1]),
            "hint ids travel with their entries"
        );
    }

    /// The ledger `apply_ranking` returns serializes to one JSONL evidence
    /// row per hint with the ranker schema tag, so apps can log why the bar
    /// is ordered the way it is.
    #[test]
    fn help_ranking_ledger_serializes_as_hint_ranking_evidence() {
        let mut help = Help::new().entry("q", "quit").entry("?", "help");
        let mut ranker = HintRanker::new(RankerConfig::default());
        help.register_with_ranker(&mut ranker, HintContext::Global);
        help.record_used(&mut ranker, "?");
        let ledger = help.apply_ranking(&mut ranker, None);
        assert_eq!(ledger.len(), 2);
        for (rank, row) in ledger.iter().enumerate() {
            let line = row.to_jsonl();
            let parsed: serde_json::Value =
                serde_json::from_str(&line).unwrap_or_else(|e| panic!("{e}: {line}"));
            assert_eq!(parsed["schema"], "hint-ranking-v1");
            assert_eq!(parsed["rank"].as_u64(), Some(rank as u64));
            assert!(parsed["label"].as_str().is_some_and(|l| l.contains(' ')));
            assert!(parsed["net_value"].is_number() && parsed["voi"].is_number());
        }
        assert_eq!(ledger[0].label, "? help", "the used shortcut ranks first");
    }

    /// A help bar generated from a KeyMap shows the winning labelled
    /// bindings for the active contexts, and its chord text is what
    /// `record_used` expects from a dispatched chord.
    #[test]
    fn help_from_keymap_lists_winning_labelled_bindings() {
        use ftui_core::keybinding::{Chord, Priority};

        let chord = |s: &str| Chord::parse(s).unwrap();
        let mut map = KeyMap::new();
        let editor = map.context("editor");
        let quit = map.bind(chord("q"), 1);
        map.set_label(quit, "quit");
        let top = map.bind(chord("g g"), 2);
        map.set_label(top, "top");
        map.bind(chord("x"), 3); // unlabelled: skipped
        let save = map.bind(chord("Ctrl+s"), 4);
        map.set_label(save, "save");
        let save_buffer = map.bind_in(chord("Ctrl+s"), 5, Priority::Widget, Some(editor));
        map.set_label(save_buffer, "save buffer");

        let global = Help::from_keymap(&map, &[]);
        let rows: Vec<(&str, &str)> = global
            .entries()
            .iter()
            .map(|e| (e.key.as_str(), e.desc.as_str()))
            .collect();
        assert_eq!(
            rows,
            vec![("q", "quit"), ("g g", "top"), ("Ctrl+s", "save")]
        );

        let mut in_editor = Help::from_keymap(&map, &[editor]);
        let descs: Vec<&str> = in_editor
            .entries()
            .iter()
            .map(|e| e.desc.as_str())
            .collect();
        assert_eq!(
            descs,
            vec!["quit", "top", "save buffer"],
            "the context binding shadows the global one"
        );

        let mut ranker = HintRanker::new(RankerConfig::default());
        in_editor.register_with_ranker(&mut ranker, HintContext::Global);
        assert!(in_editor.record_used(&mut ranker, &chord("g g").to_string()));
        assert!(
            !in_editor.record_used(&mut ranker, "x"),
            "unlabelled binding is not a hint"
        );
    }

    /// Hysteresis: without new evidence, re-ranking must not reorder.
    #[test]
    fn help_ranking_is_stable_without_new_evidence() {
        let mut help = Help::new().entry("a", "alpha").entry("b", "beta");
        let mut ranker = HintRanker::new(RankerConfig::default());
        help.register_with_ranker(&mut ranker, HintContext::Global);
        help.apply_ranking(&mut ranker, None);
        let first: Vec<String> = help.entries().iter().map(|e| e.key.clone()).collect();
        for _ in 0..5 {
            help.apply_ranking(&mut ranker, None);
        }
        let after: Vec<String> = help.entries().iter().map(|e| e.key.clone()).collect();
        assert_eq!(first, after);
    }

    /// Unregistered widgets are left alone.
    #[test]
    fn help_apply_ranking_without_registration_is_noop() {
        let mut help = Help::new().entry("x", "one").entry("y", "two");
        let mut ranker = HintRanker::new(RankerConfig::default());
        assert!(help.apply_ranking(&mut ranker, None).is_empty());
        assert_eq!(help.entries()[0].key, "x");
    }
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;
    use proptest::prelude::*;
    use proptest::string::string_regex;
    use std::time::Instant;

    fn row_text(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| {
                buf.get(x, y)
                    .and_then(|cell| cell.content.as_char())
                    .unwrap_or(' ')
            })
            .collect()
    }

    fn find_char_column(buf: &Buffer, y: u16, width: u16, target: char) -> Option<usize> {
        row_text(buf, y, width).chars().position(|ch| ch == target)
    }

    #[test]
    fn new_help_is_empty() {
        let help = Help::new();
        assert!(help.entries().is_empty());
        assert_eq!(help.mode(), HelpMode::Short);
    }

    #[test]
    fn entry_builder() {
        let help = Help::new().entry("q", "quit").entry("^s", "save");
        assert_eq!(help.entries().len(), 2);
        assert_eq!(help.entries()[0].key, "q");
        assert_eq!(help.entries()[0].desc, "quit");
    }

    #[test]
    fn with_entries_replaces() {
        let help = Help::new()
            .entry("old", "old")
            .with_entries(vec![HelpEntry::new("new", "new")]);
        assert_eq!(help.entries().len(), 1);
        assert_eq!(help.entries()[0].key, "new");
    }

    #[test]
    fn disabled_entries_hidden() {
        let help = Help::new()
            .with_entry(HelpEntry::new("a", "shown"))
            .with_entry(HelpEntry::new("b", "hidden").with_enabled(false))
            .with_entry(HelpEntry::new("c", "also shown"));
        assert_eq!(help.enabled_entries().len(), 2);
    }

    #[test]
    fn toggle_mode() {
        let mut help = Help::new();
        assert_eq!(help.mode(), HelpMode::Short);
        help.toggle_mode();
        assert_eq!(help.mode(), HelpMode::Full);
        help.toggle_mode();
        assert_eq!(help.mode(), HelpMode::Short);
    }

    #[test]
    fn push_entry() {
        let mut help = Help::new();
        help.push_entry(HelpEntry::new("x", "action"));
        assert_eq!(help.entries().len(), 1);
    }

    #[test]
    fn render_short_basic() {
        let help = Help::new().entry("q", "quit").entry("^s", "save");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&help, area, &mut frame);

        // Check that key text appears in buffer
        let cell_q = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell_q.content.as_char(), Some('q'));
    }

    #[test]
    fn render_short_truncation() {
        let help = Help::new()
            .entry("q", "quit")
            .entry("^s", "save")
            .entry("^x", "something very long that should not fit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);

        // First entry should be present
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    #[test]
    fn render_short_truncation_keeps_ellipsis_without_styling() {
        let help = Help::new()
            .entry("q", "quit")
            .entry("^s", "save")
            .entry("^x", "something very long that should not fit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        frame.buffer.degradation = DegradationLevel::NoStyling;
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);

        let saw_ellipsis = (area.x..area.right()).any(|x| {
            frame
                .buffer
                .get(x, area.y)
                .and_then(|cell| cell.content.as_char())
                == Some('…')
        });
        assert!(saw_ellipsis);
    }

    #[test]
    fn render_short_empty_entries() {
        let help = Help::new();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);

        // Buffer should remain default (empty cell)
        let cell = frame.buffer.get(0, 0).unwrap();
        assert!(cell.content.is_empty() || cell.content.as_char() == Some(' '));
    }

    #[test]
    fn render_short_shrinking_clears_stale_suffix() {
        let long = Help::new().entry("^x", "explode").entry("^s", "save");
        let short = Help::new().entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(24, 1, &mut pool);
        let area = Rect::new(0, 0, 24, 1);

        Widget::render(&long, area, &mut frame);
        Widget::render(&short, area, &mut frame);

        assert_eq!(row_text(&frame.buffer, 0, 24), "q quit                  ");
    }

    #[test]
    fn render_short_empty_entries_clear_stale_row() {
        let populated = Help::new().entry("q", "quit").entry("^s", "save");
        let empty = Help::new();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);

        Widget::render(&populated, area, &mut frame);
        Widget::render(&empty, area, &mut frame);

        assert_eq!(row_text(&frame.buffer, 0, 20), " ".repeat(20));
    }

    #[test]
    fn render_full_basic() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("^s", "save file");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 5, &mut pool);
        let area = Rect::new(0, 0, 30, 5);
        Widget::render(&help, area, &mut frame);

        // First row should have "q" key
        let cell = frame.buffer.get(0, 0).unwrap();
        assert!(cell.content.as_char() == Some(' ') || cell.content.as_char() == Some('q'));
        // Second row should have "^s" key (right-padded: " ^s")
        let cell_row2 = frame.buffer.get(0, 1).unwrap();
        assert!(
            cell_row2.content.as_char() == Some('^') || cell_row2.content.as_char() == Some(' ')
        );
    }

    #[test]
    fn render_full_to_short_clears_stale_lower_rows() {
        let full = Help::new()
            .with_mode(HelpMode::Full)
            .entry("a", "alpha")
            .entry("b", "beta");
        let short = Help::new().entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 2, &mut pool);
        let area = Rect::new(0, 0, 20, 2);

        Widget::render(&full, area, &mut frame);
        Widget::render(&short, area, &mut frame);

        assert_eq!(row_text(&frame.buffer, 0, 20), "q quit              ");
        assert_eq!(row_text(&frame.buffer, 1, 20), " ".repeat(20));
    }

    #[test]
    fn render_full_respects_height() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("a", "first")
            .entry("b", "second")
            .entry("c", "third");

        let mut pool = GraphemePool::new();
        // Only 2 rows available
        let mut frame = Frame::new(30, 2, &mut pool);
        let area = Rect::new(0, 0, 30, 2);
        Widget::render(&help, area, &mut frame);

        // Only first two entries should render (height=2)
        // No crash, no panic
    }

    #[test]
    fn help_entry_equality() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "quit");
        let c = HelpEntry::new("x", "exit");
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn help_entry_disabled() {
        let entry = HelpEntry::new("q", "quit").with_enabled(false);
        assert!(!entry.enabled);
    }

    #[test]
    fn with_separator() {
        let help = Help::new().with_separator(" | ");
        assert_eq!(help.separator, " | ");
    }

    #[test]
    fn with_ellipsis() {
        let help = Help::new().with_ellipsis("...");
        assert_eq!(help.ellipsis, "...");
    }

    #[test]
    fn render_zero_area() {
        let help = Help::new().entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 0, 0);
        Widget::render(&help, area, &mut frame); // Should not panic
    }

    #[test]
    fn is_not_essential() {
        let help = Help::new();
        assert!(!help.is_essential());
    }

    #[test]
    fn render_full_alignment() {
        // Verify key column alignment in full mode
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("ctrl+s", "save");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 3, &mut pool);
        let area = Rect::new(0, 0, 30, 3);
        Widget::render(&help, area, &mut frame);

        // "q" is 1 char, "ctrl+s" is 6 chars, max_key_w = 6
        // Row 0: "q      quit" (q + 5 spaces + 2 spaces + quit)
        // Row 1: "ctrl+s  save"
        // Check that descriptions start at the same column
        // Key col = 6, gap = 2, desc starts at col 8
    }

    #[test]
    fn render_full_no_styling_keeps_left_aligned_key_column() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("ctrl+s", "save");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 3, &mut pool);
        frame.buffer.degradation = DegradationLevel::NoStyling;
        let area = Rect::new(0, 0, 30, 3);
        Widget::render(&help, area, &mut frame);

        assert_eq!(
            frame
                .buffer
                .get(0, 0)
                .and_then(|cell| cell.content.as_char()),
            Some('q'),
            "short key should stay left-aligned in degraded full mode"
        );
        assert_eq!(
            find_char_column(&frame.buffer, 0, area.width, 'q'),
            Some(0),
            "short key drifted right in degraded full mode"
        );
        assert_eq!(
            find_char_column(&frame.buffer, 0, area.width, 'q'),
            find_char_column(&frame.buffer, 1, area.width, 'c')
        );
    }

    #[test]
    fn render_full_no_styling_uses_display_width_for_wide_keys() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("🦀", "crab")
            .entry("ctrl+s", "write");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 3, &mut pool);
        frame.buffer.degradation = DegradationLevel::NoStyling;
        let area = Rect::new(0, 0, 30, 3);
        Widget::render(&help, area, &mut frame);

        let crab_desc_col = find_char_column(&frame.buffer, 0, area.width, 'c');
        let save_desc_col = find_char_column(&frame.buffer, 1, area.width, 'w');
        assert_eq!(
            crab_desc_col, save_desc_col,
            "wide-key descriptions should align to the same display column in degraded full mode"
        );
    }

    #[test]
    fn default_impl() {
        let help = Help::default();
        assert!(help.entries().is_empty());
    }

    #[test]
    fn cache_hit_same_hints() {
        let help = Help::new().entry("q", "quit").entry("^s", "save");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);

        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let stats_after_first = state.stats();
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let stats_after_second = state.stats();

        assert!(
            stats_after_second.hits > stats_after_first.hits,
            "Second render should be a cache hit"
        );
        assert!(state.dirty_rects().is_empty(), "No dirty rects on hit");
    }

    #[test]
    fn dirty_rect_only_changes() {
        let mut help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("w", "write")
            .entry("e", "edit");

        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 3, &mut pool);
        let area = Rect::new(0, 0, 40, 3);

        StatefulWidget::render(&help, area, &mut frame, &mut state);

        help.entries[1].desc.clear();
        help.entries[1].desc.push_str("save");

        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let dirty = state.take_dirty_rects();

        assert_eq!(dirty.len(), 1, "Only one row should be dirty");
        assert_eq!(dirty[0].y, 1, "Second entry row should be dirty");
    }

    proptest! {
        #[test]
        fn prop_cache_hits_on_stable_entries(entries in prop::collection::vec(
            (string_regex("[a-z]{1,6}").unwrap(), string_regex("[a-z]{1,10}").unwrap()),
            1..6
        )) {
            let mut help = Help::new();
            for (key, desc) in entries {
                help = help.entry(key, desc);
            }
            let mut state = HelpRenderState::default();
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(80, 1, &mut pool);
            let area = Rect::new(0, 0, 80, 1);

            StatefulWidget::render(&help, area, &mut frame, &mut state);
            let stats_after_first = state.stats();
            StatefulWidget::render(&help, area, &mut frame, &mut state);
            let stats_after_second = state.stats();

            prop_assert!(stats_after_second.hits > stats_after_first.hits);
            prop_assert!(state.dirty_rects().is_empty());
        }
    }

    #[test]
    fn perf_micro_hint_update() {
        let mut help = Help::new()
            .with_mode(HelpMode::Short)
            .entry("^T", "Theme")
            .entry("^C", "Quit")
            .entry("?", "Help")
            .entry("F12", "Debug");

        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 1, &mut pool);
        let area = Rect::new(0, 0, 120, 1);

        StatefulWidget::render(&help, area, &mut frame, &mut state);

        let iterations = 200u32;
        let mut times_us = Vec::with_capacity(iterations as usize);
        for i in 0..iterations {
            let label = if i % 2 == 0 { "Close" } else { "Open" };
            help.entries[1].desc.clear();
            help.entries[1].desc.push_str(label);

            let start = Instant::now();
            StatefulWidget::render(&help, area, &mut frame, &mut state);
            let elapsed = start.elapsed();
            times_us.push(elapsed.as_micros() as u64);
        }

        times_us.sort();
        let len = times_us.len();
        let p50 = times_us[len / 2];
        let p95 = times_us[((len as f64 * 0.95) as usize).min(len.saturating_sub(1))];
        let p99 = times_us[((len as f64 * 0.99) as usize).min(len.saturating_sub(1))];
        let updates_per_sec = 1_000_000u64.checked_div(p50).unwrap_or(0);

        eprintln!(
            "{{\"ts\":\"2026-02-03T00:00:00Z\",\"case\":\"help_hint_update\",\"iterations\":{},\"p50_us\":{},\"p95_us\":{},\"p99_us\":{},\"updates_per_sec\":{},\"hits\":{},\"misses\":{},\"dirty_updates\":{}}}",
            iterations,
            p50,
            p95,
            p99,
            updates_per_sec,
            state.stats().hits,
            state.stats().misses,
            state.stats().dirty_updates
        );

        // Budget: keep p95 under 2ms in CI (500 updates/sec).
        assert!(p95 <= 2000, "p95 too slow: {p95}us");
    }

    // ── HelpCategory tests ─────────────────────────────────────────

    #[test]
    fn help_category_default_is_general() {
        assert_eq!(HelpCategory::default(), HelpCategory::General);
    }

    #[test]
    fn help_category_labels() {
        assert_eq!(HelpCategory::General.label(), "General");
        assert_eq!(HelpCategory::Navigation.label(), "Navigation");
        assert_eq!(HelpCategory::Editing.label(), "Editing");
        assert_eq!(HelpCategory::File.label(), "File");
        assert_eq!(HelpCategory::View.label(), "View");
        assert_eq!(HelpCategory::Global.label(), "Global");
        assert_eq!(
            HelpCategory::Custom("My Section".into()).label(),
            "My Section"
        );
    }

    #[test]
    fn help_entry_with_category() {
        let entry = HelpEntry::new("q", "quit").with_category(HelpCategory::Navigation);
        assert_eq!(entry.category, HelpCategory::Navigation);
    }

    #[test]
    fn help_entry_default_category_is_general() {
        let entry = HelpEntry::new("q", "quit");
        assert_eq!(entry.category, HelpCategory::General);
    }

    #[test]
    fn category_changes_entry_hash() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "quit").with_category(HelpCategory::Navigation);
        assert_ne!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    // ── KeyFormat tests ────────────────────────────────────────────

    #[test]
    fn key_format_default_is_plain() {
        assert_eq!(KeyFormat::default(), KeyFormat::Plain);
    }

    // ── KeybindingHints tests ──────────────────────────────────────

    #[test]
    fn keybinding_hints_new_is_empty() {
        let hints = KeybindingHints::new();
        assert!(hints.global_entries().is_empty());
        assert!(hints.contextual_entries().is_empty());
        assert_eq!(hints.mode(), HelpMode::Short);
        assert_eq!(hints.key_format(), KeyFormat::Plain);
    }

    #[test]
    fn keybinding_hints_default() {
        let hints = KeybindingHints::default();
        assert!(hints.global_entries().is_empty());
    }

    #[test]
    fn keybinding_hints_global_entry() {
        let hints = KeybindingHints::new()
            .global_entry("q", "quit")
            .global_entry("^s", "save");
        assert_eq!(hints.global_entries().len(), 2);
        assert_eq!(hints.global_entries()[0].key, "q");
        assert_eq!(hints.global_entries()[0].category, HelpCategory::Global);
    }

    #[test]
    fn keybinding_hints_categorized_entries() {
        let hints = KeybindingHints::new()
            .global_entry_categorized("Tab", "next", HelpCategory::Navigation)
            .global_entry_categorized("q", "quit", HelpCategory::Global);
        assert_eq!(hints.global_entries()[0].category, HelpCategory::Navigation);
        assert_eq!(hints.global_entries()[1].category, HelpCategory::Global);
    }

    #[test]
    fn keybinding_hints_contextual_entry() {
        let hints = KeybindingHints::new()
            .contextual_entry("^s", "save")
            .contextual_entry_categorized("^f", "find", HelpCategory::Editing);
        assert_eq!(hints.contextual_entries().len(), 2);
        assert_eq!(
            hints.contextual_entries()[0].category,
            HelpCategory::General
        );
        assert_eq!(
            hints.contextual_entries()[1].category,
            HelpCategory::Editing
        );
    }

    #[test]
    fn keybinding_hints_with_prebuilt_entries() {
        let global = HelpEntry::new("q", "quit").with_category(HelpCategory::Global);
        let ctx = HelpEntry::new("^s", "save").with_category(HelpCategory::File);
        let hints = KeybindingHints::new()
            .with_global_entry(global)
            .with_contextual_entry(ctx);
        assert_eq!(hints.global_entries().len(), 1);
        assert_eq!(hints.contextual_entries().len(), 1);
    }

    #[test]
    fn keybinding_hints_toggle_mode() {
        let mut hints = KeybindingHints::new();
        assert_eq!(hints.mode(), HelpMode::Short);
        hints.toggle_mode();
        assert_eq!(hints.mode(), HelpMode::Full);
        hints.toggle_mode();
        assert_eq!(hints.mode(), HelpMode::Short);
    }

    #[test]
    fn keybinding_hints_set_show_context() {
        let mut hints = KeybindingHints::new()
            .global_entry("q", "quit")
            .contextual_entry("^s", "save");

        // Context off: only global visible
        let visible = hints.visible_entries();
        assert_eq!(visible.len(), 1);

        // Context on: both visible
        hints.set_show_context(true);
        let visible = hints.visible_entries();
        assert_eq!(visible.len(), 2);
    }

    #[test]
    fn keybinding_hints_bracketed_format() {
        let hints = KeybindingHints::new()
            .with_key_format(KeyFormat::Bracketed)
            .global_entry("q", "quit");
        let visible = hints.visible_entries();
        assert_eq!(visible[0].key, "[q]");
    }

    #[test]
    fn keybinding_hints_plain_format() {
        let hints = KeybindingHints::new()
            .with_key_format(KeyFormat::Plain)
            .global_entry("q", "quit");
        let visible = hints.visible_entries();
        assert_eq!(visible[0].key, "q");
    }

    #[test]
    fn keybinding_hints_disabled_entries_hidden() {
        let hints = KeybindingHints::new()
            .with_global_entry(HelpEntry::new("a", "shown"))
            .with_global_entry(HelpEntry::new("b", "hidden").with_enabled(false));
        let visible = hints.visible_entries();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].key, "a");
    }

    #[test]
    fn keybinding_hints_grouped_entries() {
        let entries = vec![
            HelpEntry::new("Tab", "next").with_category(HelpCategory::Navigation),
            HelpEntry::new("q", "quit").with_category(HelpCategory::Global),
            HelpEntry::new("S-Tab", "prev").with_category(HelpCategory::Navigation),
        ];
        let groups = KeybindingHints::grouped_entries(&entries);
        assert_eq!(groups.len(), 2);
        assert_eq!(*groups[0].0, HelpCategory::Navigation);
        assert_eq!(groups[0].1.len(), 2);
        assert_eq!(*groups[1].0, HelpCategory::Global);
        assert_eq!(groups[1].1.len(), 1);
    }

    #[test]
    fn keybinding_hints_render_short() {
        let hints = KeybindingHints::new()
            .global_entry("q", "quit")
            .global_entry("^s", "save");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&hints, area, &mut frame);

        // First char should be 'q' (plain format)
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    #[test]
    fn keybinding_hints_render_short_bracketed() {
        let hints = KeybindingHints::new()
            .with_key_format(KeyFormat::Bracketed)
            .global_entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&hints, area, &mut frame);

        // First char should be '[' (bracketed format)
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('['));
    }

    #[test]
    fn keybinding_hints_render_full_grouped() {
        let hints = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(true)
            .global_entry_categorized("Tab", "next", HelpCategory::Navigation)
            .global_entry_categorized("q", "quit", HelpCategory::Global);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 10, &mut pool);
        let area = Rect::new(0, 0, 40, 10);
        Widget::render(&hints, area, &mut frame);

        // Row 0 should contain category header "Navigation"
        let mut row0 = String::new();
        for x in 0..40u16 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && let Some(ch) = cell.content.as_char()
            {
                row0.push(ch);
            }
        }
        assert!(
            row0.contains("Navigation"),
            "First row should be Navigation header: {row0}"
        );
    }

    #[test]
    fn keybinding_hints_render_full_no_categories() {
        let hints = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(false)
            .global_entry("q", "quit")
            .global_entry("^s", "save");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        let area = Rect::new(0, 0, 40, 5);
        // Should not panic
        Widget::render(&hints, area, &mut frame);
    }

    #[test]
    fn keybinding_hints_render_empty() {
        let hints = KeybindingHints::new();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        // Should not panic
        Widget::render(&hints, area, &mut frame);
        assert_eq!(row_text(&frame.buffer, 0, 20), " ".repeat(20));
    }

    #[test]
    fn keybinding_hints_empty_clears_stale_row() {
        let populated = KeybindingHints::new()
            .global_entry("q", "quit")
            .global_entry("^s", "save");
        let empty = KeybindingHints::new();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);

        Widget::render(&populated, area, &mut frame);
        Widget::render(&empty, area, &mut frame);

        assert_eq!(row_text(&frame.buffer, 0, 20), " ".repeat(20));
    }

    #[test]
    fn keybinding_hints_full_to_short_clears_stale_lower_rows() {
        let full = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(true)
            .global_entry("q", "quit")
            .global_entry("^s", "save");
        let short = KeybindingHints::new().global_entry("x", "exit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(24, 4, &mut pool);
        let area = Rect::new(0, 0, 24, 4);

        Widget::render(&full, area, &mut frame);
        Widget::render(&short, area, &mut frame);

        assert_eq!(row_text(&frame.buffer, 0, 24), "x exit                  ");
        assert_eq!(row_text(&frame.buffer, 1, 24), " ".repeat(24));
        assert_eq!(row_text(&frame.buffer, 2, 24), " ".repeat(24));
        assert_eq!(row_text(&frame.buffer, 3, 24), " ".repeat(24));
    }

    #[test]
    fn keybinding_hints_render_zero_area() {
        let hints = KeybindingHints::new().global_entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 0, 0);
        // Should not panic
        Widget::render(&hints, area, &mut frame);
    }

    #[test]
    fn keybinding_hints_is_not_essential() {
        let hints = KeybindingHints::new();
        assert!(!hints.is_essential());
    }

    // ── Property tests for KeybindingHints ──────────────────────────

    proptest! {
        #[test]
        fn prop_visible_entries_count(
            n_global in 0..5usize,
            n_ctx in 0..5usize,
            show_ctx in proptest::bool::ANY,
        ) {
            let mut hints = KeybindingHints::new().with_show_context(show_ctx);
            for i in 0..n_global {
                hints = hints.global_entry(format!("g{i}"), format!("global {i}"));
            }
            for i in 0..n_ctx {
                hints = hints.contextual_entry(format!("c{i}"), format!("ctx {i}"));
            }
            let visible = hints.visible_entries();
            let expected = if show_ctx { n_global + n_ctx } else { n_global };
            prop_assert_eq!(visible.len(), expected);
        }

        #[test]
        fn prop_bracketed_keys_wrapped(
            keys in prop::collection::vec(string_regex("[a-z]{1,4}").unwrap(), 1..5),
        ) {
            let mut hints = KeybindingHints::new().with_key_format(KeyFormat::Bracketed);
            for key in &keys {
                hints = hints.global_entry(key.clone(), "action");
            }
            let visible = hints.visible_entries();
            for entry in &visible {
                prop_assert!(entry.key.starts_with('['), "Key should start with [: {}", entry.key);
                prop_assert!(entry.key.ends_with(']'), "Key should end with ]: {}", entry.key);
            }
        }

        #[test]
        fn prop_grouped_preserves_count(
            entries in prop::collection::vec(
                (string_regex("[a-z]{1,4}").unwrap(), 0..3u8),
                1..8
            ),
        ) {
            let help_entries: Vec<HelpEntry> = entries.into_iter().map(|(key, cat_idx)| {
                let cat = match cat_idx {
                    0 => HelpCategory::Navigation,
                    1 => HelpCategory::Editing,
                    _ => HelpCategory::Global,
                };
                HelpEntry::new(key, "action").with_category(cat)
            }).collect();

            let total = help_entries.len();
            let groups = KeybindingHints::grouped_entries(&help_entries);
            let grouped_total: usize = groups.iter().map(|(_, v)| v.len()).sum();
            prop_assert_eq!(total, grouped_total, "Grouping should preserve total entry count");
        }

        #[test]
        fn prop_render_no_panic(
            n_global in 0..5usize,
            n_ctx in 0..5usize,
            width in 1..80u16,
            height in 1..20u16,
            show_ctx in proptest::bool::ANY,
            use_full in proptest::bool::ANY,
            use_brackets in proptest::bool::ANY,
            show_cats in proptest::bool::ANY,
        ) {
            let mode = if use_full { HelpMode::Full } else { HelpMode::Short };
            let fmt = if use_brackets { KeyFormat::Bracketed } else { KeyFormat::Plain };
            let mut hints = KeybindingHints::new()
                .with_mode(mode)
                .with_key_format(fmt)
                .with_show_context(show_ctx)
                .with_show_categories(show_cats);

            for i in 0..n_global {
                hints = hints.global_entry(format!("g{i}"), format!("global action {i}"));
            }
            for i in 0..n_ctx {
                hints = hints.contextual_entry(format!("c{i}"), format!("ctx action {i}"));
            }

            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(width, height, &mut pool);
            let area = Rect::new(0, 0, width, height);
            Widget::render(&hints, area, &mut frame);
            // No panic = pass
        }
    }

    // ========================================================================
    // Edge-case tests (bd-1noim)
    // ========================================================================

    // ── HelpCategory edge cases ─────────────────────────────────────

    #[test]
    fn help_category_custom_empty_string() {
        let cat = HelpCategory::Custom(String::new());
        assert_eq!(cat.label(), "");
    }

    #[test]
    fn help_category_custom_eq() {
        let a = HelpCategory::Custom("Foo".into());
        let b = HelpCategory::Custom("Foo".into());
        let c = HelpCategory::Custom("Bar".into());
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn help_category_clone() {
        let cat = HelpCategory::Navigation;
        let cloned = cat.clone();
        assert_eq!(cat, cloned);
    }

    #[test]
    fn help_category_hash_consistency() {
        use std::collections::hash_map::DefaultHasher;
        let mut h1 = DefaultHasher::new();
        let mut h2 = DefaultHasher::new();
        HelpCategory::File.hash(&mut h1);
        HelpCategory::File.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
    }

    #[test]
    fn help_category_debug_format() {
        let dbg = format!("{:?}", HelpCategory::General);
        assert!(dbg.contains("General"));
        let dbg_custom = format!("{:?}", HelpCategory::Custom("X".into()));
        assert!(dbg_custom.contains("Custom"));
    }

    // ── HelpEntry edge cases ────────────────────────────────────────

    #[test]
    fn help_entry_empty_key_and_desc() {
        let entry = HelpEntry::new("", "");
        assert!(entry.key.is_empty());
        assert!(entry.desc.is_empty());
        assert!(entry.enabled);
    }

    #[test]
    fn help_entry_clone() {
        let entry = HelpEntry::new("q", "quit").with_category(HelpCategory::File);
        let cloned = entry.clone();
        assert_eq!(entry, cloned);
    }

    #[test]
    fn help_entry_debug_format() {
        let entry = HelpEntry::new("^s", "save");
        let dbg = format!("{:?}", entry);
        assert!(dbg.contains("HelpEntry"));
        assert!(dbg.contains("save"));
    }

    // ── HelpMode edge cases ─────────────────────────────────────────

    #[test]
    fn help_mode_default_is_short() {
        assert_eq!(HelpMode::default(), HelpMode::Short);
    }

    #[test]
    fn help_mode_eq_and_hash() {
        use std::collections::hash_map::DefaultHasher;
        assert_eq!(HelpMode::Short, HelpMode::Short);
        assert_ne!(HelpMode::Short, HelpMode::Full);
        let mut h = DefaultHasher::new();
        HelpMode::Full.hash(&mut h);
        // Just verify it doesn't panic
    }

    #[test]
    fn help_mode_copy() {
        let m = HelpMode::Full;
        let m2 = m; // Copy
        assert_eq!(m, m2);
    }

    // ── Help rendering edge cases ───────────────────────────────────

    #[test]
    fn render_short_all_disabled() {
        let help = Help::new()
            .with_entry(HelpEntry::new("a", "first").with_enabled(false))
            .with_entry(HelpEntry::new("b", "second").with_enabled(false));

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&help, area, &mut frame);
        // No visible entries, buffer stays default
        let cell = frame.buffer.get(0, 0).unwrap();
        assert!(cell.content.is_empty() || cell.content.as_char() == Some(' '));
    }

    #[test]
    fn render_short_empty_key_desc_entries_skipped() {
        let help = Help::new()
            .with_entry(HelpEntry::new("", ""))
            .entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&help, area, &mut frame);
        // The empty entry produces no text but separator logic still fires.
        // Verify 'q' appears somewhere in the rendered row.
        let mut found_q = false;
        for x in 0..40 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && cell.content.as_char() == Some('q')
            {
                found_q = true;
                break;
            }
        }
        assert!(found_q, "'q' should appear in the rendered row");
    }

    #[test]
    fn render_short_width_one() {
        let help = Help::new().entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        let area = Rect::new(0, 0, 1, 1);
        Widget::render(&help, area, &mut frame);
        // Should not panic; may show ellipsis or partial
    }

    #[test]
    fn render_full_width_one() {
        let help = Help::new().with_mode(HelpMode::Full).entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 5, &mut pool);
        let area = Rect::new(0, 0, 1, 5);
        Widget::render(&help, area, &mut frame);
        // Should not panic
    }

    #[test]
    fn render_full_height_one() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("a", "first")
            .entry("b", "second")
            .entry("c", "third");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&help, area, &mut frame);
        // Only first entry should render
    }

    #[test]
    fn render_short_single_entry_exact_fit() {
        // "q quit" = 6 chars, area width = 6
        let help = Help::new().entry("q", "quit");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 1, &mut pool);
        let area = Rect::new(0, 0, 6, 1);
        Widget::render(&help, area, &mut frame);
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    #[test]
    fn render_short_empty_separator() {
        let help = Help::new()
            .with_separator("")
            .entry("a", "x")
            .entry("b", "y");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);
        Widget::render(&help, area, &mut frame);
        // Both entries render without separator
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('a'));
    }

    // ── Help builder edge cases ─────────────────────────────────────

    #[test]
    fn help_with_mode_full() {
        let help = Help::new().with_mode(HelpMode::Full);
        assert_eq!(help.mode(), HelpMode::Full);
    }

    #[test]
    fn help_clone() {
        let help = Help::new()
            .entry("q", "quit")
            .with_separator(" | ")
            .with_ellipsis("...");
        let cloned = help.clone();
        assert_eq!(cloned.entries().len(), 1);
        assert_eq!(cloned.separator, " | ");
        assert_eq!(cloned.ellipsis, "...");
    }

    #[test]
    fn help_debug_format() {
        let help = Help::new().entry("q", "quit");
        let dbg = format!("{:?}", help);
        assert!(dbg.contains("Help"));
    }

    // ── HelpRenderState edge cases ──────────────────────────────────

    #[test]
    fn help_render_state_default() {
        let state = HelpRenderState::default();
        assert!(state.cache.is_none());
        assert!(state.dirty_rects().is_empty());
        assert_eq!(state.stats().hits, 0);
        assert_eq!(state.stats().misses, 0);
    }

    #[test]
    fn help_render_state_clear_dirty_rects() {
        let mut state = HelpRenderState::default();
        state.dirty_rects.push(Rect::new(0, 0, 10, 1));
        assert_eq!(state.dirty_rects().len(), 1);
        state.clear_dirty_rects();
        assert!(state.dirty_rects().is_empty());
    }

    #[test]
    fn help_render_state_take_dirty_rects() {
        let mut state = HelpRenderState::default();
        state.dirty_rects.push(Rect::new(0, 0, 5, 1));
        state.dirty_rects.push(Rect::new(0, 1, 5, 1));
        let taken = state.take_dirty_rects();
        assert_eq!(taken.len(), 2);
        assert!(state.dirty_rects().is_empty()); // cleared after take
    }

    #[test]
    fn help_render_state_reset_stats() {
        let mut state = HelpRenderState::default();
        state.stats.hits = 42;
        state.stats.misses = 7;
        state.stats.dirty_updates = 3;
        state.stats.layout_rebuilds = 2;
        state.reset_stats();
        assert_eq!(state.stats(), HelpCacheStats::default());
    }

    #[test]
    fn help_cache_stats_default() {
        let stats = HelpCacheStats::default();
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 0);
        assert_eq!(stats.dirty_updates, 0);
        assert_eq!(stats.layout_rebuilds, 0);
    }

    #[test]
    fn help_cache_stats_clone_eq() {
        let a = HelpCacheStats {
            hits: 5,
            misses: 2,
            dirty_updates: 1,
            layout_rebuilds: 3,
        };
        let b = a;
        assert_eq!(a, b);
    }

    #[test]
    fn stateful_render_empty_area_clears_cache() {
        let help = Help::new().entry("q", "quit");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);

        // First render populates cache
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        assert!(state.cache.is_some());
        state.dirty_rects.push(Rect::new(0, 0, 3, 1));
        state.dirty_indices.push(0);
        state.enabled_indices.push(0);

        // Render with empty area clears cache and transient dirty state.
        let empty = Rect::new(0, 0, 0, 0);
        StatefulWidget::render(&help, empty, &mut frame, &mut state);
        assert!(state.cache.is_none());
        assert!(state.dirty_rects().is_empty());
        assert!(state.dirty_indices.is_empty());
        assert!(state.enabled_indices.is_empty());
    }

    #[test]
    fn stateful_render_cache_miss_on_area_change() {
        let help = Help::new().entry("q", "quit").entry("^s", "save");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 5, &mut pool);

        StatefulWidget::render(&help, Rect::new(0, 0, 40, 1), &mut frame, &mut state);
        let misses1 = state.stats().misses;

        StatefulWidget::render(&help, Rect::new(0, 0, 60, 1), &mut frame, &mut state);
        let misses2 = state.stats().misses;

        assert!(misses2 > misses1, "Area change should cause cache miss");
    }

    #[test]
    fn stateful_render_cache_miss_on_mode_change() {
        let mut help = Help::new().entry("q", "quit");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        let area = Rect::new(0, 0, 40, 5);

        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let misses1 = state.stats().misses;

        help.toggle_mode();
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let misses2 = state.stats().misses;

        assert!(misses2 > misses1, "Mode change should cause cache miss");
    }

    #[test]
    fn stateful_render_layout_rebuild_on_enabled_count_change() {
        let mut help = Help::new()
            .entry("q", "quit")
            .entry("^s", "save")
            .entry("^x", "exit");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 1, &mut pool);
        let area = Rect::new(0, 0, 80, 1);

        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let rebuilds1 = state.stats().layout_rebuilds;

        // Disable one entry
        help.entries[1].enabled = false;
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let rebuilds2 = state.stats().layout_rebuilds;

        assert!(
            rebuilds2 > rebuilds1,
            "Enabled count change should trigger layout rebuild"
        );
    }

    // ── KeyFormat edge cases ────────────────────────────────────────

    #[test]
    fn key_format_eq_and_hash() {
        use std::collections::hash_map::DefaultHasher;
        assert_eq!(KeyFormat::Plain, KeyFormat::Plain);
        assert_ne!(KeyFormat::Plain, KeyFormat::Bracketed);
        let mut h = DefaultHasher::new();
        KeyFormat::Bracketed.hash(&mut h);
    }

    #[test]
    fn key_format_copy() {
        let f = KeyFormat::Bracketed;
        let f2 = f;
        assert_eq!(f, f2);
    }

    #[test]
    fn key_format_debug() {
        let dbg = format!("{:?}", KeyFormat::Bracketed);
        assert!(dbg.contains("Bracketed"));
    }

    // ── KeybindingHints edge cases ──────────────────────────────────

    #[test]
    fn keybinding_hints_clone() {
        let hints = KeybindingHints::new()
            .global_entry("q", "quit")
            .contextual_entry("^s", "save");
        let cloned = hints.clone();
        assert_eq!(cloned.global_entries().len(), 1);
        assert_eq!(cloned.contextual_entries().len(), 1);
    }

    #[test]
    fn keybinding_hints_debug() {
        let hints = KeybindingHints::new().global_entry("q", "quit");
        let dbg = format!("{:?}", hints);
        assert!(dbg.contains("KeybindingHints"));
    }

    #[test]
    fn keybinding_hints_with_separator() {
        let hints = KeybindingHints::new().with_separator(" | ");
        assert_eq!(hints.separator, " | ");
    }

    #[test]
    fn keybinding_hints_with_styles() {
        let hints = KeybindingHints::new()
            .with_key_style(Style::new().bold())
            .with_desc_style(Style::default())
            .with_separator_style(Style::default())
            .with_category_style(Style::new().underline());
        // Just verify builder doesn't panic
        assert_eq!(hints.mode(), HelpMode::Short);
    }

    #[test]
    fn keybinding_hints_visible_entries_disabled_contextual() {
        let hints = KeybindingHints::new()
            .with_show_context(true)
            .global_entry("q", "quit")
            .with_contextual_entry(HelpEntry::new("^s", "save").with_enabled(false));
        let visible = hints.visible_entries();
        // Only global "q" visible; disabled contextual "^s" hidden
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].desc, "quit");
    }

    #[test]
    fn keybinding_hints_empty_global_nonempty_ctx_hidden() {
        let hints = KeybindingHints::new()
            .contextual_entry("^s", "save")
            .contextual_entry("^f", "find");
        // Context off by default
        let visible = hints.visible_entries();
        assert!(visible.is_empty());
    }

    #[test]
    fn keybinding_hints_render_full_grouped_height_limit() {
        let hints = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(true)
            .global_entry_categorized("a", "first", HelpCategory::Navigation)
            .global_entry_categorized("b", "second", HelpCategory::Navigation)
            .global_entry_categorized("c", "third", HelpCategory::Navigation)
            .global_entry_categorized("d", "fourth", HelpCategory::Global)
            .global_entry_categorized("e", "fifth", HelpCategory::Global);

        let mut pool = GraphemePool::new();
        // Only 3 rows: header + 2 entries, can't fit all
        let mut frame = Frame::new(40, 3, &mut pool);
        let area = Rect::new(0, 0, 40, 3);
        Widget::render(&hints, area, &mut frame);
        // Should not panic; clips to available height
    }

    #[test]
    fn keybinding_hints_render_empty_area() {
        let hints = KeybindingHints::new().global_entry("q", "quit");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Widget::render(&hints, Rect::new(0, 0, 0, 0), &mut frame);
        // Should not panic (is_empty check)
    }

    // ── Help entry_hash edge cases ──────────────────────────────────

    #[test]
    fn entry_hash_differs_for_different_keys() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("x", "quit");
        assert_ne!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    #[test]
    fn entry_hash_differs_for_different_descs() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "exit");
        assert_ne!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    #[test]
    fn entry_hash_differs_for_enabled_flag() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "quit").with_enabled(false);
        assert_ne!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    #[test]
    fn entry_hash_same_for_equal_entries() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "quit");
        assert_eq!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    // ── Additional edge-case tests (bd-1noim, LavenderStone) ─────────

    // ── HelpCategory: variant inequality + Custom("General") != General ──

    #[test]
    fn help_category_custom_general_not_eq_general() {
        // Custom("General") and General are different enum variants
        assert_ne!(
            HelpCategory::Custom("General".into()),
            HelpCategory::General
        );
    }

    #[test]
    fn help_category_all_variants_distinct() {
        let variants: Vec<HelpCategory> = vec![
            HelpCategory::General,
            HelpCategory::Navigation,
            HelpCategory::Editing,
            HelpCategory::File,
            HelpCategory::View,
            HelpCategory::Global,
            HelpCategory::Custom("X".into()),
        ];
        for (i, a) in variants.iter().enumerate() {
            for (j, b) in variants.iter().enumerate() {
                if i != j {
                    assert_ne!(a, b, "Variant {i} should differ from variant {j}");
                }
            }
        }
    }

    // ── HelpEntry: field-by-field hash sensitivity ───────────────────

    #[test]
    fn help_entry_hash_differs_by_category() {
        let a = HelpEntry::new("q", "quit");
        let b = HelpEntry::new("q", "quit").with_category(HelpCategory::File);
        assert_ne!(Help::entry_hash(&a), Help::entry_hash(&b));
    }

    #[test]
    fn help_entry_only_key_no_desc_renders() {
        let help = Help::new().with_entry(HelpEntry::new("q", ""));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);
        // "q " should render (key + space + empty desc)
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    #[test]
    fn help_entry_only_desc_no_key_renders() {
        let help = Help::new().with_entry(HelpEntry::new("", "quit"));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);
        // " quit" should render (empty key + space + desc)
        let cell = frame.buffer.get(1, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    #[test]
    fn help_entry_unicode_key_and_desc() {
        let help = Help::new().with_entry(HelpEntry::new("\u{2191}", "up arrow"));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        let area = Rect::new(0, 0, 20, 1);
        Widget::render(&help, area, &mut frame);
    }

    #[test]
    fn help_entry_chained_builder_overrides() {
        let entry = HelpEntry::new("q", "quit")
            .with_enabled(false)
            .with_category(HelpCategory::File)
            .with_enabled(true)
            .with_category(HelpCategory::View);
        assert!(entry.enabled);
        assert_eq!(entry.category, HelpCategory::View);
    }

    // ── Help: rendering with area offsets ─────────────────────────────

    #[test]
    fn render_short_area_offset() {
        let help = Help::new().entry("x", "action");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        let area = Rect::new(5, 2, 20, 1);
        Widget::render(&help, area, &mut frame);
        let cell = frame.buffer.get(5, 2).unwrap();
        assert_eq!(cell.content.as_char(), Some('x'));
        // Column 0,0 should be untouched
        let cell_origin = frame.buffer.get(0, 0).unwrap();
        assert!(cell_origin.content.is_empty() || cell_origin.content.as_char() == Some(' '));
    }

    #[test]
    fn render_full_area_offset() {
        let help = Help::new().with_mode(HelpMode::Full).entry("q", "quit");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        let area = Rect::new(3, 1, 20, 3);
        Widget::render(&help, area, &mut frame);
        let cell = frame.buffer.get(3, 1).unwrap();
        assert_eq!(cell.content.as_char(), Some('q'));
    }

    // ── Help: full mode with all entries disabled ─────────────────────

    #[test]
    fn render_full_all_disabled() {
        let help = Help::new()
            .with_mode(HelpMode::Full)
            .with_entry(HelpEntry::new("a", "first").with_enabled(false))
            .with_entry(HelpEntry::new("b", "second").with_enabled(false));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 3, &mut pool);
        let area = Rect::new(0, 0, 30, 3);
        Widget::render(&help, area, &mut frame);
    }

    // ── Help: ellipsis with empty ellipsis string ─────────────────────

    #[test]
    fn render_short_empty_ellipsis_string() {
        let help = Help::new()
            .with_ellipsis("")
            .entry("q", "quit")
            .entry("w", "this is a very long description that overflows");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 1, &mut pool);
        let area = Rect::new(0, 0, 12, 1);
        Widget::render(&help, area, &mut frame);
    }

    // ── Help: entry wider than entire area ────────────────────────────

    #[test]
    fn render_short_entry_wider_than_area() {
        let help = Help::new().entry("verylongkey", "very long description text");
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        let area = Rect::new(0, 0, 3, 1);
        Widget::render(&help, area, &mut frame);
    }

    // ── Stateful: style change invalidates cache ──────────────────────

    #[test]
    fn stateful_cache_invalidated_on_style_change() {
        let help1 = Help::new().entry("q", "quit");
        let help2 = Help::new()
            .entry("q", "quit")
            .with_key_style(Style::new().italic());
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);

        StatefulWidget::render(&help1, area, &mut frame, &mut state);
        let misses_1 = state.stats().misses;

        StatefulWidget::render(&help2, area, &mut frame, &mut state);
        assert!(
            state.stats().misses > misses_1,
            "Style change should cause cache miss"
        );
    }

    // ── Stateful: entry addition triggers layout rebuild ──────────────

    #[test]
    fn stateful_entry_addition_rebuilds_layout() {
        let mut help = Help::new().entry("q", "quit");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 3, &mut pool);
        let area = Rect::new(0, 0, 40, 3);

        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let rebuilds_1 = state.stats().layout_rebuilds;

        help.push_entry(HelpEntry::new("w", "write"));
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        assert!(
            state.stats().layout_rebuilds > rebuilds_1,
            "Entry addition should rebuild layout"
        );
    }

    // ── Stateful: separator change invalidates cache ──────────────────

    #[test]
    fn stateful_separator_change_invalidates_cache() {
        let help1 = Help::new()
            .with_separator(" | ")
            .entry("q", "quit")
            .entry("w", "write");
        let help2 = Help::new()
            .with_separator(" - ")
            .entry("q", "quit")
            .entry("w", "write");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);

        StatefulWidget::render(&help1, area, &mut frame, &mut state);
        let misses_1 = state.stats().misses;

        StatefulWidget::render(&help2, area, &mut frame, &mut state);
        assert!(
            state.stats().misses > misses_1,
            "Separator change should cause cache miss"
        );
    }

    // ── Stateful: dirty update in full mode tracks correct rects ──────

    #[test]
    fn stateful_full_mode_dirty_update_multiple() {
        let mut help = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("w", "save")
            .entry("e", "edit");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        let area = Rect::new(0, 0, 40, 5);

        StatefulWidget::render(&help, area, &mut frame, &mut state);

        // Change two entries (same-length descs to stay within slot width)
        help.entries[0].desc = "exit".to_string();
        help.entries[2].desc = "view".to_string();
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        let dirty = state.take_dirty_rects();
        assert_eq!(dirty.len(), 2, "Two changed entries produce 2 dirty rects");
    }

    // ── Stateful: short mode dirty update ─────────────────────────────

    #[test]
    fn stateful_short_mode_dirty_update() {
        let mut help = Help::new()
            .with_mode(HelpMode::Short)
            .entry("q", "quit")
            .entry("w", "write");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 1, &mut pool);
        let area = Rect::new(0, 0, 40, 1);

        StatefulWidget::render(&help, area, &mut frame, &mut state);

        help.entries[0].desc = "exit".to_string();
        StatefulWidget::render(&help, area, &mut frame, &mut state);
        assert!(
            state.stats().dirty_updates > 0,
            "Changed desc should trigger dirty update"
        );
    }

    // ── Layout builder edge cases ────────────────────────────────────

    #[test]
    fn build_short_layout_no_enabled_entries() {
        let help = Help::new().with_entry(HelpEntry::new("a", "b").with_enabled(false));
        let layout = help.build_short_layout(Rect::new(0, 0, 40, 1), false);
        assert!(layout.entries.is_empty());
        assert!(layout.ellipsis.is_none());
    }

    #[test]
    fn build_full_layout_no_enabled_entries() {
        let help = Help::new().with_entry(HelpEntry::new("a", "b").with_enabled(false));
        let layout = help.build_full_layout(Rect::new(0, 0, 40, 5), false);
        assert!(layout.entries.is_empty());
        assert_eq!(layout.max_key_width, 0);
    }

    #[test]
    fn build_short_layout_triggers_ellipsis() {
        let help = Help::new()
            .entry("longkey", "long description text here")
            .entry("another", "even longer description text");
        let layout = help.build_short_layout(Rect::new(0, 0, 20, 1), false);
        // Second entry won't fit; ellipsis should appear
        assert!(
            !layout.entries.is_empty() || layout.ellipsis.is_some(),
            "Should have entries or ellipsis"
        );
    }

    #[test]
    fn build_full_layout_respects_height() {
        let help = Help::new()
            .entry("a", "first")
            .entry("b", "second")
            .entry("c", "third")
            .entry("d", "fourth");
        let layout = help.build_full_layout(Rect::new(0, 0, 40, 2), false);
        assert_eq!(layout.entries.len(), 2, "Should respect height=2 limit");
    }

    #[test]
    fn build_short_layout_zero_width() {
        let help = Help::new().entry("q", "quit");
        let layout = help.build_short_layout(Rect::new(0, 0, 0, 1), false);
        assert!(layout.entries.is_empty());
    }

    #[test]
    fn build_full_layout_zero_height() {
        let help = Help::new().entry("q", "quit");
        let layout = help.build_full_layout(Rect::new(0, 0, 40, 0), false);
        assert!(layout.entries.is_empty());
    }

    // ── entry_fits_slot edge cases ───────────────────────────────────

    #[test]
    fn entry_fits_slot_out_of_bounds_index_short() {
        let help = Help::new().entry("q", "quit");
        let layout = help.build_short_layout(Rect::new(0, 0, 40, 1), false);
        let entry = &help.entries[0];
        assert!(!entry_fits_slot(entry, 999, &layout));
    }

    #[test]
    fn entry_fits_slot_out_of_bounds_index_full() {
        let help = Help::new().entry("q", "quit");
        let layout = help.build_full_layout(Rect::new(0, 0, 40, 1), false);
        let entry = &help.entries[0];
        assert!(!entry_fits_slot(entry, 999, &layout));
    }

    #[test]
    fn entry_fits_slot_full_key_too_wide() {
        let help = Help::new().entry("x", "d");
        let layout = help.build_full_layout(Rect::new(0, 0, 40, 1), false);
        if !layout.entries.is_empty() {
            let wide_entry = HelpEntry::new("verylongkeyname", "d");
            assert!(!entry_fits_slot(&wide_entry, 0, &layout));
        }
    }

    // ── collect_enabled_indices edge cases ────────────────────────────

    #[test]
    fn collect_enabled_indices_all_disabled() {
        let entries = vec![
            HelpEntry::new("a", "b").with_enabled(false),
            HelpEntry::new("c", "d").with_enabled(false),
        ];
        let mut out = Vec::new();
        let count = collect_enabled_indices(&entries, &mut out);
        assert_eq!(count, 0);
        assert!(out.is_empty());
    }

    #[test]
    fn collect_enabled_indices_empty_entries_filtered() {
        let entries = vec![
            HelpEntry::new("", ""),
            HelpEntry::new("q", "quit"),
            HelpEntry::new("", ""),
        ];
        let mut out = Vec::new();
        let count = collect_enabled_indices(&entries, &mut out);
        assert_eq!(count, 1);
        assert_eq!(out, vec![1]);
    }

    #[test]
    fn collect_enabled_indices_mixed() {
        let entries = vec![
            HelpEntry::new("a", "first"),
            HelpEntry::new("b", "second").with_enabled(false),
            HelpEntry::new("", ""),
            HelpEntry::new("d", "fourth"),
        ];
        let mut out = Vec::new();
        let count = collect_enabled_indices(&entries, &mut out);
        assert_eq!(count, 2);
        assert_eq!(out, vec![0, 3]);
    }

    #[test]
    fn collect_enabled_indices_clears_previous_data() {
        let entries = vec![HelpEntry::new("a", "b")];
        let mut out = vec![99, 100, 101];
        let count = collect_enabled_indices(&entries, &mut out);
        assert_eq!(count, 1);
        assert_eq!(out, vec![0]);
    }

    // ── blit_cache edge cases ────────────────────────────────────────

    #[test]
    fn blit_cache_none_is_noop() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        let area = Rect::new(0, 0, 10, 1);
        blit_cache(None, area, &mut frame);
    }

    // ── StyleKey edge cases ──────────────────────────────────────────

    #[test]
    fn style_key_from_default_style() {
        let sk = StyleKey::from(Style::default());
        assert!(sk.fg.is_none());
        assert!(sk.bg.is_none());
        assert!(sk.attrs.is_none());
    }

    #[test]
    fn style_key_from_styled() {
        let style = Style::new().bold();
        let sk = StyleKey::from(style);
        assert!(sk.attrs.is_some());
    }

    #[test]
    fn style_key_equality_and_hash() {
        use std::collections::hash_map::DefaultHasher;
        let a = StyleKey::from(Style::new().italic());
        let b = StyleKey::from(Style::new().italic());
        assert_eq!(a, b);
        let mut h1 = DefaultHasher::new();
        let mut h2 = DefaultHasher::new();
        a.hash(&mut h1);
        b.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
    }

    #[test]
    fn style_key_different_styles_ne() {
        let a = StyleKey::from(Style::new().bold());
        let b = StyleKey::from(Style::new().italic());
        assert_ne!(a, b);
    }

    // ── hash_str edge cases ──────────────────────────────────────────

    #[test]
    fn hash_str_empty_deterministic() {
        assert_eq!(Help::hash_str(""), Help::hash_str(""));
    }

    #[test]
    fn hash_str_different_strings_differ() {
        assert_ne!(Help::hash_str("abc"), Help::hash_str("def"));
    }

    // ── KeybindingHints: custom categories in grouped view ───────────

    #[test]
    fn keybinding_hints_custom_categories_grouped() {
        let entries = vec![
            HelpEntry::new("a", "one").with_category(HelpCategory::Custom("Alpha".into())),
            HelpEntry::new("b", "two").with_category(HelpCategory::Custom("Beta".into())),
            HelpEntry::new("c", "three").with_category(HelpCategory::Custom("Alpha".into())),
        ];
        let groups = KeybindingHints::grouped_entries(&entries);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].1.len(), 2); // Alpha has 2 entries
        assert_eq!(groups[1].1.len(), 1); // Beta has 1 entry
    }

    #[test]
    fn keybinding_hints_all_contextual_context_on() {
        let hints = KeybindingHints::new()
            .with_show_context(true)
            .contextual_entry("^s", "save")
            .contextual_entry("^f", "find");
        let visible = hints.visible_entries();
        assert_eq!(visible.len(), 2);
    }

    #[test]
    fn keybinding_hints_format_key_plain_empty() {
        let hints = KeybindingHints::new().with_key_format(KeyFormat::Plain);
        assert_eq!(hints.format_key(""), "");
    }

    #[test]
    fn keybinding_hints_format_key_bracketed_empty() {
        let hints = KeybindingHints::new().with_key_format(KeyFormat::Bracketed);
        assert_eq!(hints.format_key(""), "[]");
    }

    #[test]
    fn keybinding_hints_format_key_bracketed_unicode() {
        let hints = KeybindingHints::new().with_key_format(KeyFormat::Bracketed);
        assert_eq!(hints.format_key("\u{2191}"), "[\u{2191}]");
    }

    // ── KeybindingHints: render full grouped with single category ─────

    #[test]
    fn keybinding_hints_render_full_grouped_single_category() {
        let hints = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(true)
            .global_entry_categorized("a", "first", HelpCategory::Navigation)
            .global_entry_categorized("b", "second", HelpCategory::Navigation);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 10, &mut pool);
        let area = Rect::new(0, 0, 40, 10);
        Widget::render(&hints, area, &mut frame);
        // Single category: header "Navigation" + 2 entries, no trailing blank
    }

    // ── HelpCacheStats trait coverage ─────────────────────────────────

    #[test]
    fn help_cache_stats_ne() {
        let a = HelpCacheStats::default();
        let b = HelpCacheStats {
            hits: 1,
            ..Default::default()
        };
        assert_ne!(a, b);
    }

    #[test]
    fn help_cache_stats_debug() {
        let stats = HelpCacheStats {
            hits: 5,
            misses: 2,
            dirty_updates: 1,
            layout_rebuilds: 3,
        };
        let dbg = format!("{stats:?}");
        assert!(dbg.contains("hits"));
        assert!(dbg.contains("misses"));
        assert!(dbg.contains("dirty_updates"));
        assert!(dbg.contains("layout_rebuilds"));
    }

    // ── LayoutKey copy + hash coverage ────────────────────────────────

    #[test]
    fn layout_key_copy_and_eq() {
        let help = Help::new().entry("q", "quit");
        let area = Rect::new(0, 0, 40, 1);
        let key1 = help.layout_key(area, DegradationLevel::Full, TextDirection::Ltr);
        let key2 = key1; // Copy
        assert_eq!(key1, key2);
    }

    #[test]
    fn layout_key_differs_by_mode() {
        let help_s = Help::new().entry("q", "quit");
        let help_f = Help::new().with_mode(HelpMode::Full).entry("q", "quit");
        let area = Rect::new(0, 0, 40, 1);
        let deg = DegradationLevel::Full;
        assert_ne!(
            help_s.layout_key(area, deg, TextDirection::Ltr),
            help_f.layout_key(area, deg, TextDirection::Ltr)
        );
    }

    #[test]
    fn layout_key_differs_by_dimensions() {
        let help = Help::new().entry("q", "quit");
        let deg = DegradationLevel::Full;
        let k1 = help.layout_key(Rect::new(0, 0, 40, 1), deg, TextDirection::Ltr);
        let k2 = help.layout_key(Rect::new(0, 0, 80, 1), deg, TextDirection::Ltr);
        assert_ne!(k1, k2);
    }

    #[test]
    fn layout_key_hash_consistent() {
        use std::collections::hash_map::DefaultHasher;
        let help = Help::new().entry("q", "quit");
        let key = help.layout_key(
            Rect::new(0, 0, 40, 1),
            DegradationLevel::Full,
            TextDirection::Ltr,
        );
        let mut h1 = DefaultHasher::new();
        let mut h2 = DefaultHasher::new();
        key.hash(&mut h1);
        key.hash(&mut h2);
        assert_eq!(h1.finish(), h2.finish());
    }

    #[test]
    fn narrow_short_help_renders_ellipsis_when_zero_entries_fit() {
        let help = Help::new()
            .entry("Ctrl+Shift+P", "command palette")
            .with_ellipsis("...");
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 1, &mut pool);
        StatefulWidget::render(&help, Rect::new(0, 0, 4, 1), &mut frame, &mut state);
        let row: String = (0..4)
            .filter_map(|x| frame.buffer.get(x, 0)?.content.as_char())
            .collect();
        assert!(
            row.contains("..."),
            "narrow short Help must render ellipsis even when no entry fits, got {row:?}"
        );
    }

    #[test]
    fn stateful_help_partial_update_uses_new_key_width_and_clears_stale_cells() {
        let area = Rect::new(0, 0, 20, 2);
        let mut state = HelpRenderState::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 2, &mut pool);

        let initial = Help::new()
            .with_mode(HelpMode::Full)
            .entry("Ctrl+K", "palette")
            .entry("q", "quit");
        StatefulWidget::render(&initial, area, &mut frame, &mut state);

        // Shorten first entry key in-place so partial update runs without layout rebuild.
        let updated = Help::new()
            .with_mode(HelpMode::Full)
            .entry("k", "palette")
            .entry("q", "quit");
        StatefulWidget::render(&updated, area, &mut frame, &mut state);

        let row0: String = (0..20)
            .map(|x| {
                frame
                    .buffer
                    .get(x, 0)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        let row1: String = (0..20)
            .map(|x| {
                frame
                    .buffer
                    .get(x, 1)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        let col0 = row0.find("palette").expect("palette rendered");
        let col1 = row1.find("quit").expect("quit rendered");
        assert_eq!(
            col0, col1,
            "description column must stay aligned after in-place key shrink: row0={row0:?} row1={row1:?}"
        );

        // Removing the second entry must clear row 1 rather than leaving stale cells.
        let shrunk = Help::new().with_mode(HelpMode::Full).entry("k", "palette");
        StatefulWidget::render(&shrunk, area, &mut frame, &mut state);
        let row1_after: String = (0..20)
            .map(|x| {
                frame
                    .buffer
                    .get(x, 1)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        assert!(
            row1_after.trim().is_empty(),
            "removed entry row must be cleared, got {row1_after:?}"
        );
    }

    #[test]
    fn keybinding_hints_full_grouped_emits_a11y_nodes() {
        use ftui_a11y::node::A11yRole;
        use ftui_a11y::tree::A11yTreeBuilder;

        let hints = KeybindingHints::new()
            .with_mode(HelpMode::Full)
            .with_show_categories(true)
            .global_entry("q", "quit")
            .global_entry("j/k", "move");
        let area = Rect::new(0, 0, 40, 10);
        let mut pool = GraphemePool::new();
        let mut builder = A11yTreeBuilder::new();
        {
            let mut frame = Frame::new(40, 10, &mut pool);
            frame.set_a11y(&mut builder);
            Widget::render(&hints, area, &mut frame);
            frame.finish_a11y();
        }
        let tree = builder.build();
        assert!(tree.node_count() >= 3, "expected group + 2 shortcut labels");
        assert!(
            tree.nodes()
                .any(|n| n.role == A11yRole::Group
                    && n.name.as_deref() == Some("Keyboard shortcuts")),
            "grouped KeybindingHints must emit Keyboard shortcuts group"
        );
        assert!(
            tree.nodes()
                .any(|n| n.role == A11yRole::Label && n.shortcut.as_deref() == Some("q")),
            "grouped KeybindingHints must emit shortcut metadata"
        );
    }

    #[test]
    fn help_short_skips_leading_empty_entry_without_stray_separator_and_survives_pool_clear() {
        let help = Help::new()
            .with_mode(HelpMode::Short)
            .entry("", "")
            .entry("🚀", "launch");
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        {
            let mut frame = Frame::new(20, 1, &mut pool);
            Widget::render(&help, area, &mut frame);
            let gid = frame
                .buffer
                .get(0, 0)
                .unwrap()
                .content
                .grapheme_id()
                .expect("leading entry should start at col 0 with no stray separator");
            assert_eq!(frame.pool.get(gid), Some("🚀"));
        }

        // Stateful HelpRenderState invalidates cleanly after GraphemePool::clear().
        let mut state = HelpRenderState::default();
        {
            let mut frame = Frame::new(20, 1, &mut pool);
            StatefulWidget::render(&help, area, &mut frame, &mut state);
            assert_eq!(state.stats().misses, 1);
        }
        pool.clear();
        {
            let mut frame = Frame::new(20, 1, &mut pool);
            StatefulWidget::render(&help, area, &mut frame, &mut state);
            assert_eq!(state.stats().misses, 2);
            let gid = frame
                .buffer
                .get(0, 0)
                .unwrap()
                .content
                .grapheme_id()
                .expect("rebuilt grapheme must resolve after pool clear");
            assert_eq!(frame.pool.get(gid), Some("🚀"));
        }
    }

    #[test]
    fn help_rtl_mirrors_short_and_full_and_invalidates_stateful_cache() {
        let help_short = Help::new()
            .with_mode(HelpMode::Short)
            .with_separator(" | ")
            .entry("q", "quit")
            .entry("s", "save");
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();

        // Stateless RTL short mode anchors first entry at right edge: "save s | quit q".
        let stateless_row: Vec<char> = {
            let mut stateless = Frame::new(20, 1, &mut pool);
            stateless.text_direction = TextDirection::Rtl;
            Widget::render(&help_short, area, &mut stateless);
            assert_eq!(
                stateless.buffer.get(19, 0).unwrap().content.as_char(),
                Some('q')
            );
            assert_eq!(
                stateless.buffer.get(14, 0).unwrap().content.as_char(),
                Some('q')
            );
            (0..20)
                .map(|x| {
                    stateless
                        .buffer
                        .get(x, 0)
                        .unwrap()
                        .content
                        .as_char()
                        .unwrap_or(' ')
                })
                .collect()
        };

        // Stateful HelpRenderState invalidates on LTR -> RTL switch and matches stateless output.
        let mut state = HelpRenderState::default();
        {
            let mut ltr_frame = Frame::new(20, 1, &mut pool);
            StatefulWidget::render(&help_short, area, &mut ltr_frame, &mut state);
            assert_eq!(state.stats().misses, 1);
        }

        {
            let mut rtl_frame = Frame::new(20, 1, &mut pool);
            rtl_frame.text_direction = TextDirection::Rtl;
            StatefulWidget::render(&help_short, area, &mut rtl_frame, &mut state);
            assert_eq!(
                state.stats().misses,
                2,
                "direction change must miss Help cache"
            );
            for (x, expected) in stateless_row.iter().enumerate() {
                assert_eq!(
                    rtl_frame
                        .buffer
                        .get(x as u16, 0)
                        .unwrap()
                        .content
                        .as_char()
                        .unwrap_or(' '),
                    *expected,
                    "stateful and stateless RTL short help must match at col {x}"
                );
            }

            // Shrinking entries in RTL partial dirty updates must remain right-aligned
            // inside their slots so entry 0 stays flush at area.right() and entry 1's
            // separator stays attached to entry 0's slot edge.
            let help_shrunk = Help::new()
                .with_mode(HelpMode::Short)
                .with_separator(" | ")
                .entry("q", "ok")
                .entry("s", "go");
            StatefulWidget::render(&help_shrunk, area, &mut rtl_frame, &mut state);
            assert_eq!(
                state.stats().misses,
                2,
                "shrinking entries should use partial dirty update without full cache miss"
            );
            assert_eq!(
                rtl_frame.buffer.get(19, 0).unwrap().content.as_char(),
                Some('q'),
                "shrunk RTL entry 0 must remain anchored at area.right() - 1"
            );
            assert_eq!(
                rtl_frame.buffer.get(12, 0).unwrap().content.as_char(),
                Some('|'),
                "shrunk RTL entry 1 separator must stay attached to slot 0"
            );
        }

        // Full mode RTL right-aligns key column at area.right() and desc to its left.
        let help_full = Help::new()
            .with_mode(HelpMode::Full)
            .entry("q", "quit")
            .entry("Ctrl+S", "save");
        let full_area = Rect::new(0, 0, 20, 2);
        let full_stateless_rows: Vec<Vec<char>> = {
            let mut full_stateless = Frame::new(20, 2, &mut pool);
            full_stateless.text_direction = TextDirection::Rtl;
            Widget::render(&help_full, full_area, &mut full_stateless);
            assert_eq!(
                full_stateless.buffer.get(19, 0).unwrap().content.as_char(),
                Some('q')
            );
            assert_eq!(
                full_stateless.buffer.get(14, 1).unwrap().content.as_char(),
                Some('C')
            );
            assert_eq!(
                full_stateless.buffer.get(11, 0).unwrap().content.as_char(),
                Some('t')
            );
            (0..2)
                .map(|y| {
                    (0..20)
                        .map(|x| {
                            full_stateless
                                .buffer
                                .get(x, y)
                                .unwrap()
                                .content
                                .as_char()
                                .unwrap_or(' ')
                        })
                        .collect()
                })
                .collect()
        };

        let mut full_state = HelpRenderState::default();
        let mut full_stateful = Frame::new(20, 2, &mut pool);
        full_stateful.text_direction = TextDirection::Rtl;
        StatefulWidget::render(&help_full, full_area, &mut full_stateful, &mut full_state);
        for (y, row) in full_stateless_rows.iter().enumerate() {
            for (x, expected) in row.iter().enumerate() {
                assert_eq!(
                    full_stateful
                        .buffer
                        .get(x as u16, y as u16)
                        .unwrap()
                        .content
                        .as_char()
                        .unwrap_or(' '),
                    *expected,
                    "stateful and stateless RTL full help must match at ({x}, {y})"
                );
            }
        }
    }
}
