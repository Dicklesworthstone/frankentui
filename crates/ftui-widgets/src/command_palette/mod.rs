#![forbid(unsafe_code)]

//! Command Palette widget for instant action search.
//!
//! This module provides a fuzzy-search command palette with:
//! - Bayesian match scoring with evidence ledger
//! - Incremental scoring with query-prefix pruning
//! - Word-start, prefix, substring, and fuzzy matching
//! - Conformal rank confidence for tie-break stability
//! - Match position tracking for highlighting
//!
//! # Usage
//!
//! ```ignore
//! let mut palette = CommandPalette::new();
//! palette.register("Open File", Some("Open a file from disk"), &["file", "open"]);
//! palette.register("Save File", Some("Save current file"), &["file", "save"]);
//! palette.open(); // Show the palette
//!
//! // In your update loop, handle events:
//! if let Some(action) = palette.handle_event(event) {
//!     match action {
//!         PaletteAction::Execute(id) => { /* run the action */ }
//!         PaletteAction::Dismiss => { /* palette was closed */ }
//!     }
//! }
//!
//! // Render as a Widget
//! palette.render(area, &mut frame);
//! ```
//!
//! # Submodules
//!
//! - [`scorer`]: Bayesian fuzzy matcher with explainable scoring

pub mod scorer;

#[cfg(feature = "experimental")]
pub use scorer::ConformalRanker;
pub use scorer::{
    BayesianScorer, EvidenceKind, EvidenceLedger, IncrementalScorer, IncrementalStats, MatchResult,
    MatchType, RankConfidence, RankStability, RankedItem, RankedResults, RankingSummary,
};

use std::cell::Cell as StdCell;

use ftui_a11y::node::{A11yNodeInfo, A11yRole, LiveRegion};
use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_render::cell::{Cell, CellAttrs, CellContent, PackedRgba, StyleFlags as CellStyleFlags};
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::{display_width, grapheme_width, graphemes};

/// Hit-region data sentinel for clicks outside the palette box (backdrop dismiss).
pub const PALETTE_HIT_BACKDROP: u64 = u64::MAX;
/// Hit-region data sentinel for clicks on the palette frame/border.
pub const PALETTE_HIT_BODY: u64 = u64::MAX - 1;
/// Hit-region data sentinel for clicks on the query input line.
pub const PALETTE_HIT_INPUT: u64 = u64::MAX - 2;

use crate::Widget;
use crate::adaptive_radix::AdaptiveRadixTree;

#[cfg(feature = "tracing")]
use tracing::{debug, info};
#[cfg(feature = "tracing")]
use web_time::Instant;

#[cfg(feature = "tracing")]
const TELEMETRY_TARGET: &str = "ftui_widgets::command_palette";

#[cfg(feature = "tracing")]
fn emit_palette_opened(action_count: usize, result_count: usize) {
    info!(
        target: TELEMETRY_TARGET,
        event = "palette_opened",
        action_count,
        result_count
    );
}

#[cfg(feature = "tracing")]
fn emit_palette_query_updated(query: &str, match_count: usize, latency_ms: u128) {
    info!(
        target: TELEMETRY_TARGET,
        event = "palette_query_updated",
        query_len = query.len(),
        match_count,
        latency_ms
    );
    if tracing::enabled!(target: TELEMETRY_TARGET, tracing::Level::DEBUG) {
        debug!(
            target: TELEMETRY_TARGET,
            event = "palette_query_text",
            query
        );
    }
}

#[cfg(feature = "tracing")]
fn emit_palette_action_executed(action_id: &str, latency_ms: Option<u128>) {
    if let Some(latency_ms) = latency_ms {
        info!(
            target: TELEMETRY_TARGET,
            event = "palette_action_executed",
            action_id,
            latency_ms
        );
    } else {
        info!(
            target: TELEMETRY_TARGET,
            event = "palette_action_executed",
            action_id
        );
    }
}

#[cfg(feature = "tracing")]
fn emit_palette_closed(reason: PaletteCloseReason) {
    info!(
        target: TELEMETRY_TARGET,
        event = "palette_closed",
        reason = reason.as_str()
    );
}

// ---------------------------------------------------------------------------
// Action Item
// ---------------------------------------------------------------------------

/// A single action that can be invoked from the command palette.
#[derive(Debug, Clone)]
pub struct ActionItem {
    /// Unique identifier for this action.
    pub id: String,
    /// Display title (searched by the scorer).
    pub title: String,
    /// Optional description shown below the title.
    pub description: Option<String>,
    /// Tags for boosting search relevance.
    pub tags: Vec<String>,
    /// Category for visual grouping (e.g., "Git", "File", "View").
    pub category: Option<String>,
}

impl ActionItem {
    /// Create a new action item.
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            description: None,
            tags: Vec::new(),
            category: None,
        }
    }

    /// Set description (builder).
    #[must_use]
    pub fn with_description(mut self, desc: impl Into<String>) -> Self {
        self.description = Some(desc.into());
        self
    }

    /// Set tags (builder).
    #[must_use]
    pub fn with_tags(mut self, tags: &[&str]) -> Self {
        self.tags = tags.iter().map(|s| (*s).to_string()).collect();
        self
    }

    /// Set category (builder).
    #[must_use]
    pub fn with_category(mut self, cat: impl Into<String>) -> Self {
        self.category = Some(cat.into());
        self
    }
}

// ---------------------------------------------------------------------------
// Palette Action
// ---------------------------------------------------------------------------

/// Action returned from event handling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    /// User selected an action to execute (contains the action ID).
    Execute(String),
    /// User dismissed the palette (Esc).
    Dismiss,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PaletteCloseReason {
    Dismiss,
    Execute,
    Toggle,
    Programmatic,
}

impl PaletteCloseReason {
    #[cfg(feature = "tracing")]
    const fn as_str(self) -> &'static str {
        match self {
            Self::Dismiss => "dismiss",
            Self::Execute => "execute",
            Self::Toggle => "toggle",
            Self::Programmatic => "programmatic",
        }
    }
}

fn compute_word_starts(title_lower: &str) -> Vec<usize> {
    let bytes = title_lower.as_bytes();
    title_lower
        .char_indices()
        .filter_map(|(i, _)| {
            let is_word_start = i == 0 || {
                let prev = bytes.get(i.saturating_sub(1)).copied().unwrap_or(b' ');
                prev == b' ' || prev == b'-' || prev == b'_'
            };
            is_word_start.then_some(i)
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Palette Style
// ---------------------------------------------------------------------------

/// Visual styling for the command palette.
#[derive(Debug, Clone)]
pub struct PaletteStyle {
    /// Border style.
    pub border: Style,
    /// Query input style.
    pub input: Style,
    /// Normal result item style.
    pub item: Style,
    /// Selected/highlighted result item style.
    pub item_selected: Style,
    /// Match highlight style (for matched characters).
    pub match_highlight: Style,
    /// Description text style.
    pub description: Style,
    /// Category badge style.
    pub category: Style,
    /// Empty state / hint text style.
    pub hint: Style,
}

impl Default for PaletteStyle {
    fn default() -> Self {
        // Colors chosen for WCAG AA contrast ratios against bg(30,30,40):
        // - item (190,190,200) on bg(30,30,40) ≈ 9.5:1 (AAA)
        // - selected (255,255,255) on bg(50,50,75) ≈ 8.8:1 (AAA)
        // - highlight (255,210,60) on bg(30,30,40) ≈ 11:1 (AAA)
        // - description (140,140,160) on bg(30,30,40) ≈ 5.2:1 (AA)
        Self {
            border: Style::new().fg(PackedRgba::rgb(100, 100, 120)),
            input: Style::new().fg(PackedRgba::rgb(220, 220, 230)),
            item: Style::new().fg(PackedRgba::rgb(190, 190, 200)),
            item_selected: Style::new()
                .fg(PackedRgba::rgb(255, 255, 255))
                .bg(PackedRgba::rgb(50, 50, 75)),
            match_highlight: Style::new().fg(PackedRgba::rgb(255, 210, 60)),
            description: Style::new().fg(PackedRgba::rgb(140, 140, 160)),
            category: Style::new().fg(PackedRgba::rgb(100, 180, 255)),
            hint: Style::new().fg(PackedRgba::rgb(100, 100, 120)),
        }
    }
}

// ---------------------------------------------------------------------------
// Scored Item (internal)
// ---------------------------------------------------------------------------

/// Internal: a scored result with corpus index.
#[derive(Debug)]
struct ScoredItem {
    /// Index into the actions vec.
    action_index: usize,
    /// Match result from scorer.
    result: MatchResult,
}

// ---------------------------------------------------------------------------
// Public Result View
// ---------------------------------------------------------------------------

/// Read-only view of a scored palette item.
#[derive(Debug, Clone, Copy)]
pub struct PaletteMatch<'a> {
    /// Action metadata.
    pub action: &'a ActionItem,
    /// Match result (score, match type, evidence).
    pub result: &'a MatchResult,
}

// ---------------------------------------------------------------------------
// Match Filter
// ---------------------------------------------------------------------------

/// Optional match-type filter for palette results.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchFilter {
    /// Show all matches.
    All,
    /// Exact match only.
    Exact,
    /// Prefix match only.
    Prefix,
    /// Word-start match only.
    WordStart,
    /// Substring match only.
    Substring,
    /// Fuzzy match only.
    Fuzzy,
}

impl MatchFilter {
    fn allows(self, match_type: MatchType) -> bool {
        matches!(
            (self, match_type),
            (Self::All, _)
                | (Self::Exact, MatchType::Exact)
                | (Self::Prefix, MatchType::Prefix)
                | (Self::WordStart, MatchType::WordStart)
                | (Self::Substring, MatchType::Substring)
                | (Self::Fuzzy, MatchType::Fuzzy)
        )
    }
}

// ---------------------------------------------------------------------------
// Command Palette Widget
// ---------------------------------------------------------------------------

/// Command palette widget for instant action search.
///
/// Provides a fuzzy-search overlay with keyboard navigation, match highlighting,
/// and incremental scoring for responsive keystroke handling.
///
/// # Invariants
///
/// 1. `selected` is always < `filtered.len()` (or 0 when empty).
/// 2. Results are sorted by descending score with stable tie-breaking.
/// 3. Query changes trigger incremental re-scoring (not full rescan)
///    when the query extends the previous one.
#[derive(Debug)]
pub struct CommandPalette {
    /// Registered actions.
    actions: Vec<ActionItem>,
    /// Cached titles for scoring (avoids per-keystroke Vec allocation).
    titles_cache: Vec<String>,
    /// Cached lowercased titles for scoring.
    titles_lower: Vec<String>,
    /// Cached word-start positions for each lowercased title.
    titles_word_starts: Vec<Vec<usize>>,
    /// Adaptive radix index over lowercased titles for prefix-only searches.
    prefix_index: AdaptiveRadixTree<usize>,
    /// Current query text.
    query: String,
    /// Cursor position in the query (byte offset for simplicity).
    cursor: usize,
    /// Currently selected index in filtered results.
    selected: usize,
    /// Scroll offset for visible window.
    scroll_offset: usize,
    /// Whether the palette is visible.
    visible: bool,
    /// Visual styling.
    style: PaletteStyle,
    /// Incremental scorer for fast keystroke handling.
    scorer: IncrementalScorer,
    /// Current filtered results.
    filtered: Vec<ScoredItem>,
    /// Optional match-type filter.
    match_filter: MatchFilter,
    /// Generation counter for corpus invalidation.
    generation: u64,
    /// Maximum visible results.
    max_visible: usize,
    /// Custom title for the palette border (default: " Command Palette ").
    title: String,
    /// Custom placeholder shown when query is empty (default: "Type to search...").
    placeholder: String,
    /// Custom hint shown when no actions are registered (default: "No actions registered").
    empty_hint: String,
    /// Custom hint shown when query matches zero actions (default: "No results").
    no_results_hint: String,
    /// When true, use the full `Rect` passed to `render()` instead of
    /// computing a centered sub-area.
    fill_area: bool,
    /// Stable identity for this palette's semantic dialog tree.
    accessibility_id: u64,
    /// Optional hit ID for registering hit-test regions during render.
    hit_id: Option<HitId>,
    /// Last rendered palette frame area for mouse hit-testing.
    last_palette_area: StdCell<Rect>,
    /// Last rendered query input area for mouse hit-testing.
    last_input_area: StdCell<Rect>,
    /// Last rendered results list area for mouse hit-testing.
    last_results_area: StdCell<Rect>,
    /// Whether the last render used RTL layout.
    last_rtl: StdCell<bool>,
    /// Telemetry timing anchor (only when tracing feature is enabled).
    #[cfg(feature = "tracing")]
    opened_at: Option<Instant>,
}

impl Default for CommandPalette {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandPalette {
    fn next_accessibility_id() -> u64 {
        use std::hash::{Hash, Hasher};
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let sequence = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("ftui.command_palette", sequence).hash(&mut hasher);
        hasher.finish()
    }

    /// Create a new empty command palette.
    pub fn new() -> Self {
        Self {
            actions: Vec::new(),
            titles_cache: Vec::new(),
            titles_lower: Vec::new(),
            titles_word_starts: Vec::new(),
            prefix_index: AdaptiveRadixTree::new(),
            query: String::new(),
            cursor: 0,
            selected: 0,
            scroll_offset: 0,
            visible: false,
            style: PaletteStyle::default(),
            scorer: IncrementalScorer::new(),
            filtered: Vec::new(),
            match_filter: MatchFilter::All,
            generation: 0,
            max_visible: 10,
            title: " Command Palette ".to_string(),
            placeholder: "Type to search...".to_string(),
            empty_hint: "No actions registered".to_string(),
            no_results_hint: "No results".to_string(),
            fill_area: false,
            accessibility_id: Self::next_accessibility_id(),
            hit_id: None,
            last_palette_area: StdCell::new(Rect::default()),
            last_input_area: StdCell::new(Rect::default()),
            last_results_area: StdCell::new(Rect::default()),
            last_rtl: StdCell::new(false),
            #[cfg(feature = "tracing")]
            opened_at: None,
        }
    }

    /// Set the visual style (builder).
    #[must_use]
    pub fn with_style(mut self, style: PaletteStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the visual style.
    pub fn set_style(&mut self, style: PaletteStyle) {
        self.style = style;
    }

    /// Set max visible results (builder).
    #[must_use]
    pub fn with_max_visible(mut self, n: usize) -> Self {
        self.max_visible = n;
        self
    }

    /// Set a custom title for the palette border (builder).
    ///
    /// Defaults to `" Command Palette "`. The title is rendered centered in the
    /// top border. Surrounding spaces are the caller's responsibility.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Set a custom title for the palette border.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = title.into();
    }

    /// Override the search input placeholder text (for localization).
    #[must_use]
    pub fn with_placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Override the hint shown when no actions are registered (for localization).
    #[must_use]
    pub fn with_empty_hint(mut self, hint: impl Into<String>) -> Self {
        self.empty_hint = hint.into();
        self
    }

    /// Override the hint shown when a search matches no results (for localization).
    #[must_use]
    pub fn with_no_results_hint(mut self, hint: impl Into<String>) -> Self {
        self.no_results_hint = hint.into();
        self
    }

    /// Use the full area passed to `render()` instead of computing a centered
    /// sub-area (builder).
    ///
    /// When `true`, the palette fills the entire `Rect` handed to
    /// [`Widget::render`], letting the caller control position and size
    /// externally. When `false` (the default), the palette computes its own
    /// dimensions (~60 % width, centered, 1/6 from top).
    #[must_use]
    pub fn with_fill_area(mut self, fill: bool) -> Self {
        self.fill_area = fill;
        self
    }

    /// Set whether the palette should fill the entire render area.
    pub fn set_fill_area(&mut self, fill: bool) {
        self.fill_area = fill;
    }

    /// Override the stable accessibility identity for this palette instance.
    #[must_use]
    pub fn with_accessibility_id(mut self, id: u64) -> Self {
        self.accessibility_id = id;
        self
    }

    /// Update the stable accessibility identity in place.
    pub fn set_accessibility_id(&mut self, id: u64) {
        self.accessibility_id = id;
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

    /// Enable or disable evidence tracking for match results.
    pub fn enable_evidence_tracking(&mut self, enabled: bool) {
        self.scorer = if enabled {
            IncrementalScorer::with_scorer(BayesianScorer::new())
        } else {
            IncrementalScorer::new()
        };
        self.update_filtered(false);
    }

    // --- Action Registration ---

    fn push_title_cache_into(
        titles_cache: &mut Vec<String>,
        titles_lower: &mut Vec<String>,
        titles_word_starts: &mut Vec<Vec<usize>>,
        title: &str,
    ) {
        titles_cache.push(title.to_string());
        let lower = title.to_lowercase();
        titles_word_starts.push(compute_word_starts(&lower));
        titles_lower.push(lower);
    }

    fn push_title_cache(&mut self, title: &str) {
        Self::push_title_cache_into(
            &mut self.titles_cache,
            &mut self.titles_lower,
            &mut self.titles_word_starts,
            title,
        );
    }

    fn prefix_index_key(title_lower: &str, action_index: usize) -> String {
        format!("{title_lower}\u{1f}{action_index:020}")
    }

    fn insert_prefix_index_entry(&mut self, action_index: usize) {
        let key = self
            .titles_lower
            .get(action_index)
            .map(|title_lower| Self::prefix_index_key(title_lower, action_index));
        if let Some(key) = key {
            self.prefix_index.insert(&key, action_index);
        }
    }

    fn rebuild_prefix_index(&mut self) {
        let mut prefix_index = AdaptiveRadixTree::new();
        for (action_index, title_lower) in self.titles_lower.iter().enumerate() {
            let key = Self::prefix_index_key(title_lower, action_index);
            prefix_index.insert(&key, action_index);
        }
        self.prefix_index = prefix_index;
    }

    fn rebuild_title_cache(&mut self) {
        self.titles_cache.clear();
        self.titles_lower.clear();
        self.titles_word_starts.clear();

        self.titles_cache.reserve(self.actions.len());
        self.titles_lower.reserve(self.actions.len());
        self.titles_word_starts.reserve(self.actions.len());

        let titles_cache = &mut self.titles_cache;
        let titles_lower = &mut self.titles_lower;
        let titles_word_starts = &mut self.titles_word_starts;
        for action in &self.actions {
            Self::push_title_cache_into(
                titles_cache,
                titles_lower,
                titles_word_starts,
                &action.title,
            );
        }
    }

    fn rebuild_search_cache(&mut self) {
        self.rebuild_title_cache();
        self.rebuild_prefix_index();
    }

    /// Register a new action.
    pub fn register(
        &mut self,
        title: impl Into<String>,
        description: Option<&str>,
        tags: &[&str],
    ) -> &mut Self {
        let title = title.into();
        let id = title.to_lowercase().replace(' ', "_");
        let mut item = ActionItem::new(id, title);
        if let Some(desc) = description {
            item.description = Some(desc.to_string());
        }
        item.tags = tags.iter().map(|s| (*s).to_string()).collect();
        let action_index = self.actions.len();
        self.push_title_cache(&item.title);
        self.insert_prefix_index_entry(action_index);
        self.actions.push(item);
        self.generation = self.generation.wrapping_add(1);
        self.refresh_filtered_after_action_change();
        self
    }

    /// Register an action item directly.
    pub fn register_action(&mut self, action: ActionItem) -> &mut Self {
        let action_index = self.actions.len();
        self.push_title_cache(&action.title);
        self.insert_prefix_index_entry(action_index);
        self.actions.push(action);
        self.generation = self.generation.wrapping_add(1);
        self.refresh_filtered_after_action_change();
        self
    }

    /// Replace all actions with a new list.
    ///
    /// This resets caches and refreshes the filtered results.
    pub fn replace_actions(&mut self, actions: Vec<ActionItem>) {
        self.actions = actions;
        self.rebuild_search_cache();
        self.generation = self.generation.wrapping_add(1);
        self.scorer.invalidate();
        self.selected = 0;
        self.scroll_offset = 0;
        self.update_filtered(false);
    }

    /// Clear all registered actions.
    pub fn clear_actions(&mut self) {
        self.replace_actions(Vec::new());
    }

    /// Number of registered actions.
    pub fn action_count(&self) -> usize {
        self.actions.len()
    }

    fn refresh_filtered_after_action_change(&mut self) {
        if self.visible
            || !self.query.is_empty()
            || !self.filtered.is_empty()
            || self.match_filter != MatchFilter::All
        {
            self.update_filtered(false);
        }
    }

    // --- Visibility ---

    /// Open the palette (show it and focus the query input).
    pub fn open(&mut self) {
        self.visible = true;
        self.query.clear();
        self.cursor = 0;
        self.selected = 0;
        self.scroll_offset = 0;
        self.scorer.invalidate();
        #[cfg(feature = "tracing")]
        {
            self.opened_at = Some(Instant::now());
        }
        self.update_filtered(false);
        #[cfg(feature = "tracing")]
        emit_palette_opened(self.actions.len(), self.filtered.len());
    }

    /// Close the palette.
    pub fn close(&mut self) {
        self.close_with_reason(PaletteCloseReason::Programmatic);
    }

    /// Toggle visibility.
    pub fn toggle(&mut self) {
        if self.visible {
            self.close_with_reason(PaletteCloseReason::Toggle);
        } else {
            self.open();
        }
    }

    /// Whether the palette is currently visible.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    // --- Query Access ---

    /// Current query string.
    pub fn query(&self) -> &str {
        &self.query
    }

    /// Replace the query string and re-run filtering.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.cursor = self.query.len();
        self.selected = 0;
        self.scroll_offset = 0;
        self.scorer.invalidate();
        self.update_filtered(false);
    }

    /// Number of filtered results.
    pub fn result_count(&self) -> usize {
        self.filtered.len()
    }

    /// Currently selected index.
    #[inline]
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    /// Get the currently selected action, if any.
    #[must_use = "use the selected action (if any)"]
    pub fn selected_action(&self) -> Option<&ActionItem> {
        self.filtered
            .get(self.selected)
            .map(|si| &self.actions[si.action_index])
    }

    /// Read-only access to the selected match (action + result).
    #[must_use = "use the selected match (if any)"]
    pub fn selected_match(&self) -> Option<PaletteMatch<'_>> {
        self.filtered.get(self.selected).map(|si| PaletteMatch {
            action: &self.actions[si.action_index],
            result: &si.result,
        })
    }

    /// Iterate over the current filtered results.
    pub fn results(&self) -> impl Iterator<Item = PaletteMatch<'_>> {
        self.filtered.iter().map(|si| PaletteMatch {
            action: &self.actions[si.action_index],
            result: &si.result,
        })
    }

    /// Set a match-type filter and refresh results.
    pub fn set_match_filter(&mut self, filter: MatchFilter) {
        if self.match_filter == filter {
            return;
        }
        self.match_filter = filter;
        self.selected = 0;
        self.scroll_offset = 0;
        self.update_filtered(false);
    }

    /// Get scorer statistics for diagnostics.
    pub fn scorer_stats(&self) -> &IncrementalStats {
        self.scorer.stats()
    }

    // --- Event Handling ---

    /// Handle an input event. Returns a `PaletteAction` if the user executed
    /// or dismissed the palette.
    ///
    /// Returns `None` if the event was consumed but no action was triggered,
    /// or if the palette is not visible.
    #[must_use = "use the returned action (if any) to execute or dismiss"]
    pub fn handle_event(&mut self, event: &Event) -> Option<PaletteAction> {
        if !self.visible {
            // Check for open shortcut (Ctrl+P)
            if let Event::Key(KeyEvent {
                code: KeyCode::Char('p'),
                modifiers,
                kind: KeyEventKind::Press,
            }) = event
                && modifiers.contains(Modifiers::CTRL)
            {
                self.open();
            }
            return None;
        }

        match event {
            Event::Key(KeyEvent {
                code,
                modifiers,
                kind: KeyEventKind::Press,
            }) => self.handle_key(*code, *modifiers),
            Event::Paste(paste) => self.handle_paste(&paste.text),
            Event::Mouse(mouse) => self.handle_mouse(mouse),
            _ => None,
        }
    }

    /// Insert pasted text into the query (single-line sanitized).
    fn handle_paste(&mut self, text: &str) -> Option<PaletteAction> {
        let clean: String = text
            .chars()
            .map(|c| {
                if c == '\n' || c == '\r' || c == '\t' {
                    ' '
                } else {
                    c
                }
            })
            .filter(|c| !c.is_control())
            .collect();
        if clean.is_empty() {
            return None;
        }
        let insert_at = self.cursor.min(self.query.len());
        self.query.insert_str(insert_at, &clean);
        self.cursor = insert_at + clean.len();
        self.selected = 0;
        self.scroll_offset = 0;
        self.update_filtered(true);
        None
    }

    /// Handle mouse scroll, result row click-to-execute, input cursor click, and backdrop dismiss.
    fn handle_mouse(&mut self, mouse: &MouseEvent) -> Option<PaletteAction> {
        match mouse.kind {
            MouseEventKind::ScrollUp => {
                if self.selected > 0 {
                    self.selected -= 1;
                    self.adjust_scroll();
                }
                None
            }
            MouseEventKind::ScrollDown => {
                if !self.filtered.is_empty() && self.selected + 1 < self.filtered.len() {
                    self.selected += 1;
                    self.adjust_scroll();
                }
                None
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let results_area = self.last_results_area.get();
                if !results_area.is_empty() && results_area.contains(mouse.x, mouse.y) {
                    let row = usize::from(mouse.y - results_area.y);
                    let idx = self.scroll_offset.saturating_add(row);
                    if let Some(si) = self.filtered.get(idx) {
                        self.selected = idx;
                        let id = self.actions[si.action_index].id.clone();
                        #[cfg(feature = "tracing")]
                        {
                            let latency_ms =
                                self.opened_at.map(|start| start.elapsed().as_millis());
                            emit_palette_action_executed(&id, latency_ms);
                        }
                        self.close_with_reason(PaletteCloseReason::Execute);
                        return Some(PaletteAction::Execute(id));
                    }
                    return None;
                }

                let input_area = self.last_input_area.get();
                if !input_area.is_empty() && input_area.contains(mouse.x, mouse.y) {
                    let target_col = if self.last_rtl.get() {
                        let total_w = display_width(&self.query).min(input_area.width as usize);
                        let text_start = input_area.right().saturating_sub(total_w as u16);
                        usize::from(mouse.x.saturating_sub(text_start))
                    } else {
                        usize::from(mouse.x - input_area.x)
                    };
                    let mut col = 0usize;
                    let mut byte_pos = 0usize;
                    for g in graphemes(&self.query) {
                        let w = grapheme_width(g);
                        if col.saturating_add(w) > target_col {
                            break;
                        }
                        col = col.saturating_add(w);
                        byte_pos += g.len();
                    }
                    self.cursor = byte_pos.min(self.query.len());
                    return None;
                }

                let palette_area = self.last_palette_area.get();
                if !palette_area.is_empty() && !palette_area.contains(mouse.x, mouse.y) {
                    self.close_with_reason(PaletteCloseReason::Dismiss);
                    return Some(PaletteAction::Dismiss);
                }

                None
            }
            _ => None,
        }
    }

    /// Handle a key press while the palette is open.
    fn handle_key(&mut self, code: KeyCode, modifiers: Modifiers) -> Option<PaletteAction> {
        match code {
            KeyCode::Escape => {
                self.close_with_reason(PaletteCloseReason::Dismiss);
                return Some(PaletteAction::Dismiss);
            }

            KeyCode::Enter => {
                if let Some(si) = self.filtered.get(self.selected) {
                    let id = self.actions[si.action_index].id.clone();
                    #[cfg(feature = "tracing")]
                    {
                        let latency_ms = self.opened_at.map(|start| start.elapsed().as_millis());
                        emit_palette_action_executed(&id, latency_ms);
                    }
                    self.close_with_reason(PaletteCloseReason::Execute);
                    return Some(PaletteAction::Execute(id));
                }
            }

            KeyCode::Up if self.selected > 0 => {
                self.selected -= 1;
                self.adjust_scroll();
            }

            KeyCode::Down
                if !self.filtered.is_empty() && self.selected < self.filtered.len() - 1 =>
            {
                self.selected += 1;
                self.adjust_scroll();
            }

            KeyCode::PageUp => {
                self.selected = self.selected.saturating_sub(self.max_visible);
                self.adjust_scroll();
            }

            KeyCode::PageDown if !self.filtered.is_empty() => {
                self.selected = (self.selected + self.max_visible).min(self.filtered.len() - 1);
                self.adjust_scroll();
            }

            KeyCode::Home => {
                self.selected = 0;
                self.scroll_offset = 0;
            }

            KeyCode::End if !self.filtered.is_empty() => {
                self.selected = self.filtered.len() - 1;
                self.adjust_scroll();
            }

            KeyCode::Backspace if self.cursor > 0 => {
                // Find the previous char boundary before the cursor and remove that char.
                let prev = self.query[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
                self.query.drain(prev..self.cursor);
                self.cursor = prev;
                self.selected = 0;
                self.scroll_offset = 0;
                self.update_filtered(true);
            }

            KeyCode::Delete if self.cursor < self.query.len() => {
                // Find the next char boundary after the cursor and remove that char.
                let next = self.query[self.cursor..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| self.cursor + i)
                    .unwrap_or(self.query.len());
                self.query.drain(self.cursor..next);
                self.selected = 0;
                self.scroll_offset = 0;
                self.update_filtered(true);
            }

            KeyCode::Left if self.cursor > 0 => {
                // Move cursor to previous char boundary.
                self.cursor = self.query[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map(|(i, _)| i)
                    .unwrap_or(0);
            }

            KeyCode::Right if self.cursor < self.query.len() => {
                // Move cursor to next char boundary.
                self.cursor = self.query[self.cursor..]
                    .char_indices()
                    .nth(1)
                    .map(|(i, _)| self.cursor + i)
                    .unwrap_or(self.query.len());
            }

            KeyCode::Char(c) => {
                if modifiers.contains(Modifiers::CTRL) {
                    // Ctrl+A: move cursor to start
                    if c == 'a' {
                        self.cursor = 0;
                    }
                    // Ctrl+E: move cursor to end
                    if c == 'e' {
                        self.cursor = self.query.len();
                    }
                    // Ctrl+U: clear query
                    if c == 'u' {
                        self.query.clear();
                        self.cursor = 0;
                        self.selected = 0;
                        self.scroll_offset = 0;
                        self.update_filtered(true);
                    }
                } else {
                    // Insert character at cursor position.
                    self.query.insert(self.cursor, c);
                    self.cursor += c.len_utf8();
                    self.selected = 0;
                    self.scroll_offset = 0;
                    self.update_filtered(true);
                }
            }

            _ => {}
        }

        None
    }

    /// Re-score the corpus against the current query.
    fn update_filtered(&mut self, _emit_telemetry: bool) {
        #[cfg(feature = "tracing")]
        // Don't gate on `tracing::enabled!` here: callsite interest can be cached across
        // dynamic subscribers (tests), which may suppress telemetry unexpectedly.
        // Emitting the event is already cheap when disabled.
        let start = _emit_telemetry.then(Instant::now);

        if self.titles_cache.len() != self.actions.len()
            || self.titles_lower.len() != self.actions.len()
            || self.titles_word_starts.len() != self.actions.len()
            || self.prefix_index.len() != self.actions.len()
        {
            self.rebuild_search_cache();
        }

        let mut results = if self.match_filter == MatchFilter::Prefix && !self.query.is_empty() {
            let query_lower = self.query.to_lowercase();
            let candidate_indices: Vec<usize> = self
                .prefix_index
                .prefix_scan(&query_lower)
                .into_iter()
                .map(|(_, action_index)| *action_index)
                .collect();
            self.scorer.score_candidate_indices_with_lowered_and_words(
                &self.query,
                &self.titles_cache,
                &self.titles_lower,
                &self.titles_word_starts,
                &candidate_indices,
                Some(self.generation),
            )
        } else {
            self.scorer.score_corpus_with_lowered_and_words(
                &self.query,
                &self.titles_cache,
                &self.titles_lower,
                &self.titles_word_starts,
                Some(self.generation),
            )
        };
        // `ActionItem::tags` is documented as "for boosting search relevance",
        // but the corpus scorers take titles only and nothing passed the tags
        // on: every action ranked by its title alone, however it was tagged.
        self.scorer
            .apply_tag_boosts(&self.query, &mut results, |index| {
                self.actions[index].tags.as_slice()
            });

        self.filtered = results
            .into_iter()
            .filter(|(_, result)| self.match_filter.allows(result.match_type))
            .map(|(idx, result)| ScoredItem {
                action_index: idx,
                result,
            })
            .collect();

        // Clamp selection.
        if !self.filtered.is_empty() {
            self.selected = self.selected.min(self.filtered.len() - 1);
            self.adjust_scroll();
        } else {
            self.selected = 0;
            self.scroll_offset = 0;
        }

        #[cfg(feature = "tracing")]
        if let Some(start) = start {
            emit_palette_query_updated(
                &self.query,
                self.filtered.len(),
                start.elapsed().as_millis(),
            );
        }
    }

    fn close_with_reason(&mut self, _reason: PaletteCloseReason) {
        self.visible = false;
        self.query.clear();
        self.cursor = 0;
        self.filtered.clear();
        #[cfg(feature = "tracing")]
        {
            self.opened_at = None;
            emit_palette_closed(_reason);
        }
    }

    /// Adjust scroll_offset to keep selected item visible.
    fn adjust_scroll(&mut self) {
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset.saturating_add(self.max_visible) {
            self.scroll_offset = self
                .selected
                .saturating_sub(self.max_visible.saturating_sub(1));
        }
    }
}

// ---------------------------------------------------------------------------
// Widget Implementation
// ---------------------------------------------------------------------------

impl Widget for CommandPalette {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if !self.visible
            || area.width < 10
            || area.height < 5
            || frame.buffer.degradation == ftui_render::budget::DegradationLevel::SkipFrame
        {
            self.last_palette_area.set(Rect::default());
            self.last_input_area.set(Rect::default());
            self.last_results_area.set(Rect::default());
            return;
        }

        let palette_area = if self.fill_area {
            // Caller controls layout — use the full area as-is.
            area
        } else {
            // Calculate palette dimensions: centered, ~60% width, height based on results.
            let palette_width = ((u32::from(area.width) * 3 / 5) as u16)
                .max(30)
                .min(area.width.saturating_sub(2));
            let result_rows = self.filtered.len().min(self.max_visible);
            // +3 for: border top, query line, border bottom. +1 if empty hint.
            let palette_height = u16::try_from(result_rows)
                .unwrap_or(u16::MAX)
                .saturating_add(3)
                .max(5)
                .min(area.height.saturating_sub(2));
            let palette_x = area
                .x
                .saturating_add(area.width.saturating_sub(palette_width) / 2);
            let palette_y = area
                .y
                .saturating_add(area.height / 6) // ~1/6 from top
                .min(area.bottom().saturating_sub(palette_height))
                .max(area.y);
            Rect::new(palette_x, palette_y, palette_width, palette_height)
        };

        // Clear the palette area.
        self.clear_area(palette_area, frame);

        // Draw border.
        self.draw_border(palette_area, frame);

        // Draw query input line.
        let input_area = Rect::new(
            palette_area.x + 2,
            palette_area.y + 1,
            palette_area.width.saturating_sub(4),
            1,
        );
        self.draw_query_input(input_area, frame);

        // Draw results list (skip at Skeleton so essential query bar remains fast).
        let results_y = palette_area.y + 2;
        let results_height = palette_area.height.saturating_sub(3);
        let results_area = Rect::new(
            palette_area.x + 1,
            results_y,
            palette_area.width.saturating_sub(2),
            results_height,
        );
        if frame.buffer.degradation.render_content() {
            self.draw_results(results_area, frame);
        }

        let is_rtl = frame.text_direction.is_rtl();
        self.last_palette_area.set(palette_area);
        self.last_input_area.set(input_area);
        self.last_results_area.set(results_area);
        self.last_rtl.set(is_rtl);

        if let Some(id) = self.hit_id {
            frame.register_hit(area, id, HitRegion::Content, PALETTE_HIT_BACKDROP);
            frame.register_hit(palette_area, id, HitRegion::Content, PALETTE_HIT_BODY);
            frame.register_hit(input_area, id, HitRegion::Content, PALETTE_HIT_INPUT);
            if !results_area.is_empty() {
                let visible_end =
                    (self.scroll_offset + results_area.height as usize).min(self.filtered.len());
                for row_idx in 0..visible_end.saturating_sub(self.scroll_offset) {
                    let y = results_area.y.saturating_add(row_idx as u16);
                    frame.register_hit(
                        Rect::new(results_area.x, y, results_area.width, 1),
                        id,
                        HitRegion::Content,
                        (self.scroll_offset + row_idx) as u64,
                    );
                }
            }
        }

        self.emit_accessibility(palette_area, input_area, results_area, frame);

        // Position cursor in query input.
        // Calculate visual cursor position from byte offset by computing display width
        // of the text up to the cursor position.
        let cursor_visual_pos = display_width(&self.query[..self.cursor.min(self.query.len())]);
        let cursor_x = if is_rtl {
            let total_w = display_width(&self.query).min(input_area.width as usize);
            let text_start = input_area.right().saturating_sub(total_w as u16);
            if total_w == 0 {
                input_area.right().saturating_sub(1).max(input_area.x)
            } else {
                text_start
                    .saturating_add(cursor_visual_pos.min(total_w) as u16)
                    .min(input_area.right().saturating_sub(1).max(input_area.x))
            }
        } else {
            input_area.x + cursor_visual_pos.min(input_area.width as usize) as u16
        };
        if frame
            .buffer
            .current_scissor()
            .contains(cursor_x, input_area.y)
        {
            frame.cursor_position = Some((cursor_x, input_area.y));
            frame.cursor_visible = true;
        } else {
            frame.cursor_position = None;
            frame.cursor_visible = false;
        }
    }

    fn is_essential(&self) -> bool {
        true
    }
}

impl CommandPalette {
    fn accessibility_child_id(&self, kind: &str, key: usize) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        (
            "ftui.command_palette.child",
            self.accessibility_id,
            kind,
            key,
        )
            .hash(&mut hasher);
        hasher.finish()
    }

    fn emit_accessibility(
        &self,
        palette_area: Rect,
        input_area: Rect,
        results_area: Rect,
        frame: &mut Frame,
    ) {
        if !frame.a11y_enabled() {
            return;
        }
        let bounds = palette_area.intersection(&frame.buffer.current_scissor());
        if bounds.is_empty() {
            return;
        }
        let name = self.title.trim();
        let root = A11yNodeInfo::new(self.accessibility_id, A11yRole::Dialog, bounds).with_name(
            if name.is_empty() {
                "Command Palette"
            } else {
                name
            },
        );

        frame.with_a11y_scope(root, |frame| {
            let query_bounds = input_area.intersection(&frame.buffer.current_scissor());
            if !query_bounds.is_empty() {
                let mut query = A11yNodeInfo::new(
                    self.accessibility_child_id("query", 0),
                    A11yRole::TextInput,
                    query_bounds,
                )
                .with_name("Search commands")
                .with_description("Type to filter commands");
                query.state.focused = true;
                query.state.value_text = Some(self.query.clone());
                frame.push_a11y(query);
            }

            let menu_bounds = results_area.intersection(&frame.buffer.current_scissor());
            if !menu_bounds.is_empty() {
                let menu_id = self.accessibility_child_id("results", 0);
                let menu = A11yNodeInfo::new(menu_id, A11yRole::Menu, menu_bounds)
                    .with_name("Command results")
                    .with_description(format!("{} results", self.filtered.len()));
                frame.with_a11y_scope(menu, |frame| {
                    let visible_end = (self.scroll_offset + results_area.height as usize)
                        .min(self.filtered.len());
                    for (row_idx, scored) in self.filtered[self.scroll_offset..visible_end]
                        .iter()
                        .enumerate()
                    {
                        let y = results_area.y.saturating_add(row_idx as u16);
                        let item_bounds = Rect::new(results_area.x, y, results_area.width, 1)
                            .intersection(&frame.buffer.current_scissor());
                        if item_bounds.is_empty() {
                            continue;
                        }
                        let action = &self.actions[scored.action_index];
                        let mut item = A11yNodeInfo::new(
                            self.accessibility_child_id("item", scored.action_index),
                            A11yRole::MenuItem,
                            item_bounds,
                        )
                        .with_name(&action.title);
                        item.state.selected =
                            self.scroll_offset.saturating_add(row_idx) == self.selected;
                        let mut details = Vec::new();
                        if let Some(category) = action.category.as_deref() {
                            details.push(category.to_owned());
                        }
                        if let Some(description) = action.description.as_deref() {
                            details.push(description.to_owned());
                        }
                        if !details.is_empty() {
                            item.description = Some(details.join(". "));
                        }
                        frame.push_a11y(item);
                    }
                });
            }

            let status_bounds = input_area.intersection(&frame.buffer.current_scissor());
            if !status_bounds.is_empty() {
                let status_name = self.selected_action().map_or_else(
                    || {
                        if self.query.is_empty() {
                            "No actions registered".to_owned()
                        } else {
                            "No matching commands".to_owned()
                        }
                    },
                    |action| {
                        format!(
                            "{}. Result {}",
                            action.title,
                            self.selected.saturating_add(1)
                        )
                    },
                );
                let mut status = A11yNodeInfo::new(
                    self.accessibility_child_id("selection", 0),
                    A11yRole::Label,
                    status_bounds,
                )
                .with_name(status_name)
                .with_live_region(LiveRegion::Polite);
                if let Some(description) = self
                    .selected_action()
                    .and_then(|action| action.description.as_deref())
                {
                    status.description = Some(description.to_owned());
                }
                frame.push_a11y(status);
            }
        });
    }

    /// Resolve the palette surface background.
    ///
    /// Prefer explicit style backgrounds when provided so host apps can
    /// theme the overlay; otherwise fall back to the historical dark surface.
    fn palette_background(&self) -> PackedRgba {
        self.style
            .border
            .bg
            .or(self.style.input.bg)
            .or(self.style.item.bg)
            .or(self.style.hint.bg)
            .or(self.style.item_selected.bg)
            .unwrap_or(PackedRgba::rgb(30, 30, 40))
    }

    /// Clear the palette area with a background color.
    fn clear_area(&self, area: Rect, frame: &mut Frame) {
        let apply_styling = frame.buffer.degradation.apply_styling();
        let bg = self.palette_background();
        let cell = if apply_styling {
            Cell::from_char(' ').with_bg(bg)
        } else {
            Cell::from_char(' ')
        };
        frame.buffer.fill_rect_clipped(area, cell);
    }

    /// Draw a rounded (or ASCII-degraded) border around the palette.
    fn draw_border(&self, area: Rect, frame: &mut Frame) {
        let deg = frame.buffer.degradation;
        let apply_styling = deg.apply_styling();
        let (tl, h, tr, v, bl, br) = if deg.use_unicode_borders() {
            ('╭', '─', '╮', '│', '╰', '╯')
        } else {
            ('+', '-', '+', '|', '+', '+')
        };
        let border_fg = self
            .style
            .border
            .fg
            .unwrap_or(PackedRgba::rgb(100, 100, 120));
        let bg = self.palette_background();

        let make_border_cell = |ch: char| {
            let mut cell = Cell::from_char(ch);
            if apply_styling {
                cell.fg = border_fg;
                cell.bg = bg;
            }
            cell
        };

        // Top border with title.
        frame.buffer.set_fast(area.x, area.y, make_border_cell(tl));

        for x in (area.x + 1)..area.right().saturating_sub(1) {
            frame.buffer.set_fast(x, area.y, make_border_cell(h));
        }
        if area.width > 1 {
            frame
                .buffer
                .set_fast(area.right() - 1, area.y, make_border_cell(tr));
        }

        // Title in top border.
        let title = &self.title;
        let title_width = display_width(title).min(area.width as usize);
        let title_x = area.x + (area.width.saturating_sub(title_width as u16)) / 2;
        let title_style = if apply_styling {
            Style::new().fg(PackedRgba::rgb(200, 200, 220)).bg(bg)
        } else {
            Style::default()
        };
        crate::draw_text_span(frame, title_x, area.y, title, title_style, area.right());

        // Side borders.
        for y in (area.y + 1)..area.bottom().saturating_sub(1) {
            frame.buffer.set_fast(area.x, y, make_border_cell(v));

            if area.width > 1 {
                frame
                    .buffer
                    .set_fast(area.right() - 1, y, make_border_cell(v));
            }
        }

        // Bottom border.
        if area.height > 1 {
            let by = area.bottom() - 1;
            frame.buffer.set_fast(area.x, by, make_border_cell(bl));

            for x in (area.x + 1)..area.right().saturating_sub(1) {
                frame.buffer.set_fast(x, by, make_border_cell(h));
            }
            if area.width > 1 {
                frame
                    .buffer
                    .set_fast(area.right() - 1, by, make_border_cell(br));
            }
        }
    }

    /// Draw the query input line with prompt.
    fn draw_query_input(&self, area: Rect, frame: &mut Frame) {
        let apply_styling = frame.buffer.degradation.apply_styling();
        let is_rtl = frame.text_direction.is_rtl();
        let input_fg = self
            .style
            .input
            .fg
            .unwrap_or(PackedRgba::rgb(220, 220, 230));
        let bg = self.palette_background();
        let prompt_fg = PackedRgba::rgb(100, 180, 255);

        let scissor = frame.buffer.current_scissor();
        // Draw prompt: ">" on the left in LTR, "<" on the right in RTL.
        let (prompt_x, prompt_ch) = if is_rtl {
            (area.right(), '<')
        } else {
            (area.x.saturating_sub(1), '>')
        };
        if scissor.contains(prompt_x, area.y)
            && let Some(cell) = frame.buffer.get_mut(prompt_x, area.y)
        {
            cell.content = CellContent::from_char(prompt_ch);
            if apply_styling {
                cell.fg = prompt_fg;
                cell.bg = bg;
            }
        }

        // Draw query text.
        if self.query.is_empty() {
            // Placeholder.
            let hint = self.placeholder.as_str();
            let hint_fg = self.style.hint.fg.unwrap_or(PackedRgba::rgb(100, 100, 120));
            let start_x = if is_rtl {
                let w = display_width(hint).min(area.width as usize) as u16;
                area.right().saturating_sub(w)
            } else {
                area.x
            };
            for (i, ch) in hint.chars().enumerate() {
                let x = start_x.saturating_add(i as u16);
                if x >= area.right() {
                    break;
                }
                if scissor.contains(x, area.y)
                    && let Some(cell) = frame.buffer.get_mut(x, area.y)
                {
                    cell.content = CellContent::from_char(ch);
                    if apply_styling {
                        cell.fg = hint_fg;
                        cell.bg = bg;
                    }
                }
            }
        } else {
            // Render query text with proper grapheme/width handling.
            let mut col = if is_rtl {
                let w = display_width(&self.query).min(area.width as usize) as u16;
                area.right().saturating_sub(w)
            } else {
                area.x
            };
            for grapheme in graphemes(&self.query) {
                let w = grapheme_width(grapheme);
                if w == 0 {
                    continue;
                }
                if col >= area.right() {
                    break;
                }
                if col.saturating_add(w as u16) > area.right() {
                    break;
                }
                let content = if w > 1 || grapheme.chars().count() > 1 {
                    let id = frame.intern_with_width(grapheme, w as u8);
                    CellContent::from_grapheme(id)
                } else if let Some(ch) = grapheme.chars().next() {
                    CellContent::from_char(ch)
                } else {
                    continue;
                };
                let mut cell = Cell::new(content);
                if apply_styling {
                    cell.fg = input_fg;
                    cell.bg = bg;
                }
                frame.buffer.set_fast(col, area.y, cell);
                col = col.saturating_add(w as u16);
            }
        }
    }

    /// Draw the filtered results list.
    fn draw_results(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() {
            return;
        }
        let apply_styling = frame.buffer.degradation.apply_styling();
        let is_rtl = frame.text_direction.is_rtl();
        let scissor = frame.buffer.current_scissor();
        if self.filtered.is_empty() {
            // Empty state.
            let msg = if self.query.is_empty() {
                self.empty_hint.as_str()
            } else {
                self.no_results_hint.as_str()
            };
            let hint_fg = self.style.hint.fg.unwrap_or(PackedRgba::rgb(100, 100, 120));
            let bg = self.palette_background();
            let start_x = if is_rtl {
                let msg_w = display_width(msg).min(area.width.saturating_sub(1) as usize) as u16;
                area.right().saturating_sub(1).saturating_sub(msg_w)
            } else {
                area.x + 1
            };
            for (i, ch) in msg.chars().enumerate() {
                let x = start_x.saturating_add(i as u16);
                if x >= area.right() {
                    break;
                }
                if scissor.contains(x, area.y)
                    && let Some(cell) = frame.buffer.get_mut(x, area.y)
                {
                    cell.content = CellContent::from_char(ch);
                    if apply_styling {
                        cell.fg = hint_fg;
                        cell.bg = bg;
                    }
                }
            }
            return;
        }

        let item_fg = self.style.item.fg.unwrap_or(PackedRgba::rgb(180, 180, 190));
        let selected_fg = self
            .style
            .item_selected
            .fg
            .unwrap_or(PackedRgba::rgb(255, 255, 255));
        let selected_bg = self
            .style
            .item_selected
            .bg
            .unwrap_or(PackedRgba::rgb(60, 60, 80));
        let highlight_fg = self
            .style
            .match_highlight
            .fg
            .unwrap_or(PackedRgba::rgb(255, 200, 50));
        let desc_fg = self
            .style
            .description
            .fg
            .unwrap_or(PackedRgba::rgb(120, 120, 140));
        let cat_fg = self
            .style
            .category
            .fg
            .unwrap_or(PackedRgba::rgb(100, 180, 255));
        let bg = self.palette_background();

        let visible_end = (self.scroll_offset + area.height as usize).min(self.filtered.len());

        for (row_idx, si) in self.filtered[self.scroll_offset..visible_end]
            .iter()
            .enumerate()
        {
            let y = area.y + row_idx as u16;
            if y >= area.bottom() {
                break;
            }

            let action = &self.actions[si.action_index];
            let is_selected = (self.scroll_offset + row_idx) == self.selected;

            let row_fg = if is_selected { selected_fg } else { item_fg };
            let row_bg = if is_selected { selected_bg } else { bg };

            // Bold attribute for selected row (accessible without color).
            let row_attrs = if is_selected {
                CellAttrs::new(CellStyleFlags::BOLD, 0)
            } else {
                CellAttrs::default()
            };

            // Clear row.
            let row_clip = Rect::new(area.x, y, area.width, 1).intersection(&scissor);
            for x in row_clip.x..row_clip.right() {
                if let Some(cell) = frame.buffer.get_mut(x, y) {
                    *cell = Cell::from_char(' ');
                    if apply_styling {
                        cell.fg = row_fg;
                        cell.bg = row_bg;
                    }
                    cell.attrs = row_attrs;
                }
            }

            if is_rtl {
                // RTL row layout: right-aligned `<` selection marker, optional `[cat]`, title,
                // and optional description to the left when space permits.
                let marker_x = area.right().saturating_sub(1);
                if is_selected
                    && scissor.contains(marker_x, y)
                    && let Some(cell) = frame.buffer.get_mut(marker_x, y)
                {
                    cell.content = CellContent::from_char('<');
                    if apply_styling {
                        cell.fg = highlight_fg;
                        cell.bg = row_bg;
                    }
                    cell.attrs = CellAttrs::new(CellStyleFlags::BOLD, 0);
                }
                let mut right_edge = area.right().saturating_sub(2);

                if let Some(ref cat) = action.category {
                    let badge = format!(" [{}]", cat);
                    let badge_w = display_width(&badge)
                        .min(right_edge.saturating_sub(area.x) as usize)
                        as u16;
                    let start = right_edge.saturating_sub(badge_w);
                    let mut col = start;
                    for grapheme in graphemes(&badge) {
                        let w = grapheme_width(grapheme);
                        if w == 0 {
                            continue;
                        }
                        if col.saturating_add(w as u16) > right_edge {
                            break;
                        }
                        let content = if w > 1 || grapheme.chars().count() > 1 {
                            CellContent::from_grapheme(frame.intern_with_width(grapheme, w as u8))
                        } else if let Some(ch) = grapheme.chars().next() {
                            CellContent::from_char(ch)
                        } else {
                            continue;
                        };
                        let mut cell = Cell::new(content);
                        if apply_styling {
                            cell.fg = cat_fg;
                            cell.bg = row_bg;
                        }
                        cell.attrs = row_attrs;
                        frame.buffer.set_fast(col, y, cell);
                        col = col.saturating_add(w as u16);
                    }
                    right_edge = start;
                }

                let title_max_width = right_edge.saturating_sub(area.x) as usize;
                let title_width = display_width(action.title.as_str());
                let needs_ellipsis = title_width > title_max_width && title_max_width > 3;
                let rendered_title_w = if needs_ellipsis {
                    title_max_width
                } else {
                    title_width.min(title_max_width)
                };
                let title_start = right_edge.saturating_sub(rendered_title_w as u16);
                let title_display_width = if needs_ellipsis {
                    title_max_width.saturating_sub(1)
                } else {
                    title_max_width
                };
                let mut col = title_start;
                let mut title_used_width = 0usize;
                let mut char_idx = 0usize;
                let mut match_cursor = 0usize;
                let match_positions = &si.result.match_positions;
                for grapheme in graphemes(action.title.as_str()) {
                    let g_chars = grapheme.chars().count();
                    let char_end = char_idx + g_chars;
                    while match_cursor < match_positions.len()
                        && match_positions[match_cursor] < char_idx
                    {
                        match_cursor += 1;
                    }
                    let is_match = match_cursor < match_positions.len()
                        && match_positions[match_cursor] < char_end;
                    let w = grapheme_width(grapheme);
                    if w == 0 {
                        char_idx = char_end;
                        continue;
                    }
                    if title_used_width + w > title_display_width
                        || col.saturating_add(w as u16) > right_edge
                    {
                        break;
                    }
                    let content = if w > 1 || grapheme.chars().count() > 1 {
                        CellContent::from_grapheme(frame.intern_with_width(grapheme, w as u8))
                    } else if let Some(ch) = grapheme.chars().next() {
                        CellContent::from_char(ch)
                    } else {
                        char_idx = char_end;
                        continue;
                    };
                    let mut cell = Cell::new(content);
                    if apply_styling {
                        cell.fg = if is_match { highlight_fg } else { row_fg };
                        cell.bg = row_bg;
                    }
                    cell.attrs = row_attrs;
                    frame.buffer.set_fast(col, y, cell);
                    col = col.saturating_add(w as u16);
                    title_used_width += w;
                    char_idx = char_end;
                }
                if needs_ellipsis
                    && col < right_edge
                    && scissor.contains(col, y)
                    && let Some(cell) = frame.buffer.get_mut(col, y)
                {
                    cell.content = CellContent::from_char('\u{2026}');
                    if apply_styling {
                        cell.fg = row_fg;
                        cell.bg = row_bg;
                    }
                    cell.attrs = row_attrs;
                }
                right_edge = title_start;

                if let Some(ref desc) = action.description {
                    let desc_right = right_edge.saturating_sub(2);
                    let max_desc_width = desc_right.saturating_sub(area.x) as usize;
                    if max_desc_width > 5 {
                        let desc_width = display_width(desc.as_str());
                        let desc_needs_ellipsis = desc_width > max_desc_width && max_desc_width > 3;
                        let desc_rendered_w = if desc_needs_ellipsis {
                            max_desc_width
                        } else {
                            desc_width.min(max_desc_width)
                        };
                        let desc_display_width = if desc_needs_ellipsis {
                            max_desc_width.saturating_sub(1)
                        } else {
                            max_desc_width
                        };
                        let mut dcol = desc_right.saturating_sub(desc_rendered_w as u16);
                        let mut desc_used_width = 0usize;
                        for grapheme in graphemes(desc.as_str()) {
                            let w = grapheme_width(grapheme);
                            if w == 0 {
                                continue;
                            }
                            if desc_used_width + w > desc_display_width
                                || dcol.saturating_add(w as u16) > desc_right
                            {
                                break;
                            }
                            let content = if w > 1 || grapheme.chars().count() > 1 {
                                CellContent::from_grapheme(
                                    frame.intern_with_width(grapheme, w as u8),
                                )
                            } else if let Some(ch) = grapheme.chars().next() {
                                CellContent::from_char(ch)
                            } else {
                                continue;
                            };
                            let mut cell = Cell::new(content);
                            if apply_styling {
                                cell.fg = desc_fg;
                                cell.bg = row_bg;
                            }
                            cell.attrs = row_attrs;
                            frame.buffer.set_fast(dcol, y, cell);
                            dcol = dcol.saturating_add(w as u16);
                            desc_used_width += w;
                        }
                        if desc_needs_ellipsis
                            && dcol < desc_right
                            && scissor.contains(dcol, y)
                            && let Some(cell) = frame.buffer.get_mut(dcol, y)
                        {
                            cell.content = CellContent::from_char('\u{2026}');
                            if apply_styling {
                                cell.fg = desc_fg;
                                cell.bg = row_bg;
                            }
                            cell.attrs = row_attrs;
                        }
                    }
                }
                continue;
            }

            // Selection marker (visible without color — structural indicator).
            let mut col = area.x;
            if is_selected
                && scissor.contains(col, y)
                && let Some(cell) = frame.buffer.get_mut(col, y)
            {
                cell.content = CellContent::from_char('>');
                if apply_styling {
                    cell.fg = highlight_fg;
                    cell.bg = row_bg;
                }
                cell.attrs = CellAttrs::new(CellStyleFlags::BOLD, 0);
            }
            col += 2;

            // Category badge (if present).
            if let Some(ref cat) = action.category {
                let badge = format!("[{}] ", cat);
                for grapheme in graphemes(&badge) {
                    let w = grapheme_width(grapheme);
                    if w == 0 {
                        continue;
                    }
                    if col >= area.right() || col.saturating_add(w as u16) > area.right() {
                        break;
                    }
                    let content = if w > 1 || grapheme.chars().count() > 1 {
                        let id = frame.intern_with_width(grapheme, w as u8);
                        CellContent::from_grapheme(id)
                    } else if let Some(ch) = grapheme.chars().next() {
                        CellContent::from_char(ch)
                    } else {
                        continue;
                    };
                    let mut cell = Cell::new(content);
                    if apply_styling {
                        cell.fg = cat_fg;
                        cell.bg = row_bg;
                    }
                    cell.attrs = row_attrs;
                    frame.buffer.set_fast(col, y, cell);
                    col = col.saturating_add(w as u16);
                }
            }

            // Title with match highlighting and ellipsis truncation.
            let title_max_width = area.right().saturating_sub(col) as usize;
            let title_width = display_width(action.title.as_str());
            let needs_ellipsis = title_width > title_max_width && title_max_width > 3;
            let title_display_width = if needs_ellipsis {
                title_max_width.saturating_sub(1) // leave room for '…'
            } else {
                title_max_width
            };

            let mut title_used_width = 0usize;
            let mut char_idx = 0usize;
            let mut match_cursor = 0usize;
            let match_positions = &si.result.match_positions;
            for grapheme in graphemes(action.title.as_str()) {
                let g_chars = grapheme.chars().count();
                let char_end = char_idx + g_chars;
                while match_cursor < match_positions.len()
                    && match_positions[match_cursor] < char_idx
                {
                    match_cursor += 1;
                }
                let is_match = match_cursor < match_positions.len()
                    && match_positions[match_cursor] < char_end;

                let w = grapheme_width(grapheme);
                if w == 0 {
                    char_idx = char_end;
                    continue;
                }
                if title_used_width + w > title_display_width || col >= area.right() {
                    break;
                }
                if col.saturating_add(w as u16) > area.right() {
                    break;
                }

                let content = if w > 1 || grapheme.chars().count() > 1 {
                    let id = frame.intern_with_width(grapheme, w as u8);
                    CellContent::from_grapheme(id)
                } else if let Some(ch) = grapheme.chars().next() {
                    CellContent::from_char(ch)
                } else {
                    char_idx = char_end;
                    continue;
                };

                let mut cell = Cell::new(content);
                if apply_styling {
                    cell.fg = if is_match { highlight_fg } else { row_fg };
                    cell.bg = row_bg;
                }
                cell.attrs = row_attrs;
                frame.buffer.set_fast(col, y, cell);

                col = col.saturating_add(w as u16);
                title_used_width += w;
                char_idx = char_end;
            }

            // Ellipsis for truncated titles.
            if needs_ellipsis && col < area.right() {
                if scissor.contains(col, y)
                    && let Some(cell) = frame.buffer.get_mut(col, y)
                {
                    cell.content = CellContent::from_char('\u{2026}'); // …
                    if apply_styling {
                        cell.fg = row_fg;
                        cell.bg = row_bg;
                    }
                    cell.attrs = row_attrs;
                }
                col += 1;
            }

            // Description (if space allows, with ellipsis truncation).
            if let Some(ref desc) = action.description {
                col += 2; // gap
                let max_desc_width = area.right().saturating_sub(col) as usize;
                if max_desc_width > 5 {
                    let desc_width = display_width(desc.as_str());
                    let desc_needs_ellipsis = desc_width > max_desc_width && max_desc_width > 3;
                    let desc_display_width = if desc_needs_ellipsis {
                        max_desc_width.saturating_sub(1)
                    } else {
                        max_desc_width
                    };

                    let mut desc_used_width = 0usize;
                    for grapheme in graphemes(desc.as_str()) {
                        let w = grapheme_width(grapheme);
                        if w == 0 {
                            continue;
                        }
                        if desc_used_width + w > desc_display_width || col >= area.right() {
                            break;
                        }
                        if col.saturating_add(w as u16) > area.right() {
                            break;
                        }
                        let content = if w > 1 || grapheme.chars().count() > 1 {
                            let id = frame.intern_with_width(grapheme, w as u8);
                            CellContent::from_grapheme(id)
                        } else if let Some(ch) = grapheme.chars().next() {
                            CellContent::from_char(ch)
                        } else {
                            continue;
                        };
                        let mut cell = Cell::new(content);
                        if apply_styling {
                            cell.fg = desc_fg;
                            cell.bg = row_bg;
                        }
                        cell.attrs = row_attrs;
                        frame.buffer.set_fast(col, y, cell);
                        col = col.saturating_add(w as u16);
                        desc_used_width += w;
                    }

                    if desc_needs_ellipsis
                        && col < area.right()
                        && scissor.contains(col, y)
                        && let Some(cell) = frame.buffer.get_mut(col, y)
                    {
                        cell.content = CellContent::from_char('\u{2026}');
                        if apply_styling {
                            cell.fg = desc_fg;
                            cell.bg = row_bg;
                        }
                        cell.attrs = row_attrs;
                    }
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod widget_tests {
    use super::*;
    use ftui_a11y::tree::{A11yTree, A11yTreeBuilder, AnnouncementReason, ScreenReaderPolicy};
    use ftui_render::grapheme_pool::GraphemePool;

    fn render_palette_a11y(palette: &CommandPalette, area: Rect) -> A11yTree {
        let mut builder = A11yTreeBuilder::new();
        {
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(100, 40, &mut pool);
            frame.set_a11y(&mut builder);
            palette.render(area, &mut frame);
            frame.finish_a11y();
        }
        builder.build()
    }

    #[test]
    fn palette_accessibility_exposes_dialog_query_menu_and_selection() {
        let mut palette = CommandPalette::new().with_accessibility_id(6001);
        palette.register_action(
            ActionItem::new("open", "Open File")
                .with_description("Open a file from disk")
                .with_category("File"),
        );
        palette.register_action(ActionItem::new("save", "Save File"));
        palette.open();

        let tree = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        assert_eq!(tree.root_id(), Some(6001));
        let root = tree.root().unwrap();
        assert_eq!(root.role, A11yRole::Dialog);
        assert_eq!(root.name.as_deref(), Some("Command Palette"));
        assert_eq!(root.children.len(), 3);

        let query = tree.focused().expect("query focus");
        assert_eq!(query.role, A11yRole::TextInput);
        assert_eq!(query.name.as_deref(), Some("Search commands"));
        assert_eq!(query.state.value_text.as_deref(), Some(""));

        let menu = root
            .children
            .iter()
            .filter_map(|id| tree.node(*id))
            .find(|node| node.role == A11yRole::Menu)
            .unwrap();
        assert_eq!(menu.children.len(), 2);
        assert!(tree.node(menu.children[0]).unwrap().state.selected);
        assert_eq!(
            tree.node(menu.children[0]).unwrap().description.as_deref(),
            Some("File. Open a file from disk")
        );
    }

    #[test]
    fn palette_typing_stays_quiet_when_selected_command_does_not_change() {
        let mut palette = CommandPalette::new().with_accessibility_id(6002);
        palette.register("Open File", None, &["file"]);
        palette.register("Save File", None, &["file"]);
        palette.open();
        let before = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));

        palette.set_query("O");
        let after = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        assert_eq!(after.focused_id(), before.focused_id());
        let batch = after.screen_reader_announcements_since(&before, ScreenReaderPolicy::default());
        assert!(
            batch.announcements.is_empty(),
            "query edits should not reread the palette when the selected command is unchanged"
        );
    }

    #[test]
    fn palette_arrow_selection_announces_one_polite_status_update() {
        let mut palette = CommandPalette::new().with_accessibility_id(6003);
        palette.register("Alpha", Some("First command"), &[]);
        palette.register("Beta", Some("Second command"), &[]);
        palette.open();
        let before = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));

        assert!(
            palette
                .handle_event(&Event::Key(KeyEvent {
                    code: KeyCode::Down,
                    modifiers: Modifiers::empty(),
                    kind: KeyEventKind::Press,
                }))
                .is_none(),
            "arrow navigation moves the selection without emitting an action"
        );
        assert_eq!(palette.selected_index(), 1, "Down should move to index 1");
        // Not "Beta". An empty query is scored purely by title length -
        // `FuzzyScorer::score_empty_query` prefers shorter titles - so the
        // open palette lists "Beta" (4) above "Alpha" (5) regardless of
        // registration order, and result 2 is "Alpha".
        assert_eq!(
            palette.selected_action().map(|a| a.title.as_str()),
            Some("Alpha")
        );
        let after = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        assert_eq!(after.focused_id(), before.focused_id());
        let batch = after.screen_reader_announcements_since(&before, ScreenReaderPolicy::default());
        assert_eq!(batch.announcements.len(), 1);
        assert_eq!(batch.dropped_count, 0);
        assert_eq!(
            batch.announcements[0].reason,
            AnnouncementReason::LiveContentChanged
        );
        assert_eq!(batch.announcements[0].urgency, LiveRegion::Polite);
        let spoken = &batch.announcements[0].text;
        assert!(spoken.contains("Alpha. Result 2"), "announced: {spoken:?}");
        assert!(spoken.contains("First command"), "announced: {spoken:?}");
    }

    #[test]
    fn palette_no_results_announces_once_and_closing_removes_semantics_silently() {
        let mut palette = CommandPalette::new().with_accessibility_id(6004);
        palette.register("Alpha", None, &[]);
        palette.open();
        let before = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        palette.set_query("zzz");
        let empty = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        let batch = empty.screen_reader_announcements_since(&before, ScreenReaderPolicy::default());
        assert_eq!(batch.announcements.len(), 1);
        assert!(batch.announcements[0].text.contains("No matching commands"));

        palette.close();
        let closed = render_palette_a11y(&palette, Rect::new(0, 0, 80, 24));
        assert!(closed.is_empty());
        assert!(
            closed
                .screen_reader_announcements_since(&empty, ScreenReaderPolicy::default())
                .announcements
                .is_empty()
        );
    }

    #[test]
    fn palette_accessibility_ids_survive_resize_and_scrolling() {
        let mut palette = CommandPalette::new()
            .with_accessibility_id(6005)
            .with_max_visible(2);
        for title in ["Alpha", "Beta", "Gamma", "Delta"] {
            palette.register(title, None, &[]);
        }
        palette.open();
        let before = render_palette_a11y(&palette, Rect::new(0, 0, 80, 20));

        assert!(
            palette
                .handle_event(&Event::Key(KeyEvent {
                    code: KeyCode::End,
                    modifiers: Modifiers::empty(),
                    kind: KeyEventKind::Press,
                }))
                .is_none(),
            "jumping to the last entry moves the selection without emitting an action"
        );
        let after = render_palette_a11y(&palette, Rect::new(4, 3, 90, 30));
        assert_eq!(before.root_id(), after.root_id());
        assert_eq!(before.focused_id(), after.focused_id());
        assert_eq!(
            after.focused().unwrap().name.as_deref(),
            Some("Search commands")
        );
    }

    #[test]
    fn new_palette_is_hidden() {
        let palette = CommandPalette::new();
        assert!(!palette.is_visible());
        assert_eq!(palette.action_count(), 0);
    }

    #[test]
    fn register_actions() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", Some("Open a file"), &["file"]);
        palette.register("Save File", None, &[]);
        assert_eq!(palette.action_count(), 2);
    }

    #[test]
    fn open_shows_all_actions() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.register("Save File", None, &[]);
        palette.register("Close Tab", None, &[]);
        palette.open();
        assert!(palette.is_visible());
        assert_eq!(palette.result_count(), 3);
    }

    #[test]
    fn close_hides_palette() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert!(palette.is_visible());
        palette.close();
        assert!(!palette.is_visible());
    }

    #[test]
    fn toggle_visibility() {
        let mut palette = CommandPalette::new();
        palette.toggle();
        assert!(palette.is_visible());
        palette.toggle();
        assert!(!palette.is_visible());
    }

    #[test]
    fn typing_filters_results() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.register("Save File", None, &[]);
        palette.register("Git: Commit", None, &[]);
        palette.open();
        assert_eq!(palette.result_count(), 3);

        // Type "git"
        let g = Event::Key(KeyEvent {
            code: KeyCode::Char('g'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let i = Event::Key(KeyEvent {
            code: KeyCode::Char('i'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let t = Event::Key(KeyEvent {
            code: KeyCode::Char('t'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let _ = palette.handle_event(&g);
        let _ = palette.handle_event(&i);
        let _ = palette.handle_event(&t);

        assert_eq!(palette.query(), "git");
        // Only "Git: Commit" should match well
        assert!(palette.result_count() >= 1);
    }

    #[test]
    fn backspace_removes_character() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.open();

        let o = Event::Key(KeyEvent {
            code: KeyCode::Char('o'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let bs = Event::Key(KeyEvent {
            code: KeyCode::Backspace,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let _ = palette.handle_event(&o);
        assert_eq!(palette.query(), "o");
        let _ = palette.handle_event(&bs);
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn esc_dismisses_palette() {
        let mut palette = CommandPalette::new();
        palette.open();

        let esc = Event::Key(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let result = palette.handle_event(&esc);
        assert_eq!(result, Some(PaletteAction::Dismiss));
        assert!(!palette.is_visible());
    }

    #[test]
    fn enter_executes_selected() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.open();

        let enter = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let result = palette.handle_event(&enter);
        assert_eq!(result, Some(PaletteAction::Execute("open_file".into())));
    }

    #[test]
    fn arrow_keys_navigate() {
        let mut palette = CommandPalette::new();
        palette.register("A", None, &[]);
        palette.register("B", None, &[]);
        palette.register("C", None, &[]);
        palette.open();

        assert_eq!(palette.selected_index(), 0);

        let down = Event::Key(KeyEvent {
            code: KeyCode::Down,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let up = Event::Key(KeyEvent {
            code: KeyCode::Up,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let _ = palette.handle_event(&down);
        assert_eq!(palette.selected_index(), 1);
        let _ = palette.handle_event(&down);
        assert_eq!(palette.selected_index(), 2);
        // Can't go past end
        let _ = palette.handle_event(&down);
        assert_eq!(palette.selected_index(), 2);

        let _ = palette.handle_event(&up);
        assert_eq!(palette.selected_index(), 1);
        let _ = palette.handle_event(&up);
        assert_eq!(palette.selected_index(), 0);
        // Can't go below 0
        let _ = palette.handle_event(&up);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn home_end_navigation() {
        let mut palette = CommandPalette::new();
        for i in 0..20 {
            palette.register(format!("Action {}", i), None, &[]);
        }
        palette.open();

        let end = Event::Key(KeyEvent {
            code: KeyCode::End,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let home = Event::Key(KeyEvent {
            code: KeyCode::Home,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });

        let _ = palette.handle_event(&end);
        assert_eq!(palette.selected_index(), 19);

        let _ = palette.handle_event(&home);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn ctrl_u_clears_query() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.open();

        let o = Event::Key(KeyEvent {
            code: KeyCode::Char('o'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&o);
        assert_eq!(palette.query(), "o");

        let ctrl_u = Event::Key(KeyEvent {
            code: KeyCode::Char('u'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&ctrl_u);
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn ctrl_p_opens_palette() {
        let mut palette = CommandPalette::new();
        assert!(!palette.is_visible());

        let ctrl_p = Event::Key(KeyEvent {
            code: KeyCode::Char('p'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&ctrl_p);
        assert!(palette.is_visible());
    }

    #[test]
    fn selected_action_returns_correct_item() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();

        let action = palette.selected_action().unwrap();
        // With empty query, all items shown — first by score (neutral, so first registered)
        assert!(!action.title.is_empty());
    }

    #[test]
    fn register_action_item_directly() {
        let mut palette = CommandPalette::new();
        let item = ActionItem::new("custom_id", "Custom Action")
            .with_description("A custom action")
            .with_tags(&["custom", "test"])
            .with_category("Testing");

        palette.register_action(item);
        assert_eq!(palette.action_count(), 1);
    }

    #[test]
    fn register_refreshes_visible_filtered_results() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("Beta");
        assert!(palette.selected_action().is_none());

        palette.register("Beta", None, &[]);

        assert_eq!(palette.result_count(), 1);
        assert_eq!(
            palette
                .selected_action()
                .map(|action| action.title.as_str()),
            Some("Beta")
        );
    }

    #[test]
    fn register_action_refreshes_visible_filtered_results() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("Beta");
        assert!(palette.selected_action().is_none());

        palette.register_action(ActionItem::new("beta", "Beta"));

        assert_eq!(palette.result_count(), 1);
        assert_eq!(
            palette
                .selected_action()
                .map(|action| action.title.as_str()),
            Some("Beta")
        );
    }

    #[test]
    fn replace_actions_refreshes_results() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();
        palette.set_query("Beta");
        assert_eq!(
            palette.selected_action().map(|a| a.title.as_str()),
            Some("Beta")
        );

        let actions = vec![
            ActionItem::new("gamma", "Gamma"),
            ActionItem::new("delta", "Delta"),
        ];
        palette.replace_actions(actions);
        palette.set_query("Delta");
        assert_eq!(
            palette.selected_action().map(|a| a.title.as_str()),
            Some("Delta")
        );
    }

    #[test]
    fn clear_actions_resets_results() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();
        palette.set_query("Alpha");
        assert!(palette.selected_action().is_some());

        palette.clear_actions();
        assert_eq!(palette.action_count(), 0);
        assert!(palette.selected_action().is_none());
    }

    #[test]
    fn set_query_refilters() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();
        palette.set_query("Alpha");
        assert_eq!(palette.query(), "Alpha");
        assert_eq!(
            palette.selected_action().map(|a| a.title.as_str()),
            Some("Alpha")
        );
        palette.set_query("Beta");
        assert_eq!(palette.query(), "Beta");
        assert_eq!(
            palette.selected_action().map(|a| a.title.as_str()),
            Some("Beta")
        );
    }

    #[test]
    fn events_ignored_when_hidden() {
        let mut palette = CommandPalette::new();
        // Not Ctrl+P, so should be ignored
        let a = Event::Key(KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        assert!(palette.handle_event(&a).is_none());
        assert!(!palette.is_visible());
    }

    // -----------------------------------------------------------------------
    // Accessibility / UX tests (bd-39y4.10)
    // -----------------------------------------------------------------------

    #[test]
    fn selected_row_has_bold_attribute() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();

        let area = Rect::from_size(60, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);

        // The selected row (first result) should have bold cells.
        // Results start at y=2 inside the palette (after border + query).
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;

        // Check that at least one cell in the first result row is bold
        let mut found_bold = false;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.attrs.flags().contains(CellStyleFlags::BOLD)
            {
                found_bold = true;
                break;
            }
        }
        assert!(
            found_bold,
            "Selected row should have bold attribute for accessibility"
        );
    }

    #[test]
    fn selection_marker_visible() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        let area = Rect::from_size(60, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);

        // Find the '>' selection marker in the results area
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_marker = false;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('>')
            {
                found_marker = true;
                break;
            }
        }
        assert!(
            found_marker,
            "Selection marker '>' should be visible (color-independent indicator)"
        );
    }

    #[test]
    fn long_title_truncated_with_ellipsis() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new().with_max_visible(5);
        palette.register(
            "This Is A Very Long Action Title That Should Be Truncated With Ellipsis",
            None,
            &[],
        );
        palette.open();

        // Render in a narrow area
        let area = Rect::from_size(40, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 10, &mut pool);
        palette.render(area, &mut frame);

        // Find the ellipsis character '…' in the results area
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_ellipsis = false;
        for x in 0..40u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('\u{2026}')
            {
                found_ellipsis = true;
                break;
            }
        }
        assert!(
            found_ellipsis,
            "Long titles should be truncated with '…' ellipsis"
        );
    }

    #[test]
    fn keyboard_only_flow_end_to_end() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", Some("Open a file from disk"), &["file"]);
        palette.register("Save File", Some("Save current file"), &["file"]);
        palette.register("Git: Commit", Some("Commit changes"), &["git"]);

        // Step 1: Open with Ctrl+P
        let ctrl_p = Event::Key(KeyEvent {
            code: KeyCode::Char('p'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&ctrl_p);
        assert!(palette.is_visible());
        assert_eq!(palette.result_count(), 3);

        // Step 2: Type query to filter
        for ch in "git".chars() {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::empty(),
                kind: KeyEventKind::Press,
            });
            let _ = palette.handle_event(&event);
        }
        assert!(palette.result_count() >= 1);

        // Step 3: Navigate down (in case selected isn't the right one)
        let down = Event::Key(KeyEvent {
            code: KeyCode::Down,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&down);

        // Step 4: Navigate back up
        let up = Event::Key(KeyEvent {
            code: KeyCode::Up,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&up);
        assert_eq!(palette.selected_index(), 0);

        // Step 5: Execute with Enter
        let enter = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let result = palette.handle_event(&enter);
        assert!(matches!(result, Some(PaletteAction::Execute(_))));
        assert!(!palette.is_visible());
    }

    #[test]
    fn no_focus_trap_esc_always_dismisses() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        // Type some query
        for ch in "xyz".chars() {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::empty(),
                kind: KeyEventKind::Press,
            });
            let _ = palette.handle_event(&event);
        }
        assert_eq!(palette.result_count(), 0); // no matches

        // Esc should still dismiss even with no results
        let esc = Event::Key(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let result = palette.handle_event(&esc);
        assert_eq!(result, Some(PaletteAction::Dismiss));
        assert!(!palette.is_visible());
    }

    #[test]
    fn unicode_query_renders_correctly() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Café Menu", None, &["food"]);
        palette.open();
        palette.set_query("café");

        assert_eq!(palette.query(), "café");

        let area = Rect::from_size(60, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);

        // The query "café" should be visible in the input area
        // palette_y ≈ 1 (10/6), query line is at palette_y + 1 = 2
        let palette_y = area.y + area.height / 6;
        let input_y = palette_y + 1;

        // Find the query characters in the input row
        let mut found_query_chars = 0;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, input_y)
                && let Some(ch) = cell.content.as_char()
                && "café".contains(ch)
            {
                found_query_chars += 1;
            }
        }
        // Should find at least 3 of the 4 characters (c, a, f, é may be grapheme)
        assert!(
            found_query_chars >= 3,
            "Unicode query should render (found {} chars)",
            found_query_chars
        );
    }

    #[test]
    fn wide_char_query_renders_correctly() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("日本語メニュー", None, &["japanese"]);
        palette.open();
        palette.set_query("日本");

        assert_eq!(palette.query(), "日本");

        let area = Rect::from_size(60, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);

        // Wide characters should be rendered (each takes 2 columns)
        let palette_y = area.y + area.height / 6;
        let input_y = palette_y + 1;

        // Find grapheme cells in the input row
        let mut found_grapheme = false;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, input_y)
                && cell.content.is_grapheme()
            {
                found_grapheme = true;
                break;
            }
        }
        assert!(
            found_grapheme,
            "Wide character query should render as graphemes"
        );
    }

    #[test]
    fn wcag_aa_contrast_ratios() {
        // Verify the default style colors meet WCAG AA contrast requirements.
        // WCAG AA requires >= 4.5:1 for normal text.
        let style = PaletteStyle::default();
        let bg = PackedRgba::rgb(30, 30, 40);

        // Helper: relative luminance per WCAG 2.0
        fn relative_luminance(color: PackedRgba) -> f64 {
            fn linearize(c: u8) -> f64 {
                let v = c as f64 / 255.0;
                if v <= 0.04045 {
                    v / 12.92
                } else {
                    ((v + 0.055) / 1.055).powf(2.4)
                }
            }
            let r = linearize(color.r());
            let g = linearize(color.g());
            let b = linearize(color.b());
            0.2126 * r + 0.7152 * g + 0.0722 * b
        }

        fn contrast_ratio(fg: PackedRgba, bg: PackedRgba) -> f64 {
            let l1 = relative_luminance(fg);
            let l2 = relative_luminance(bg);
            let (lighter, darker) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
            (lighter + 0.05) / (darker + 0.05)
        }

        // Item text on palette background
        let item_fg = style.item.fg.unwrap();
        let item_ratio = contrast_ratio(item_fg, bg);
        assert!(
            item_ratio >= 4.5,
            "Item text contrast {:.1}:1 < 4.5:1 (WCAG AA)",
            item_ratio
        );

        // Selected text on selected background
        let sel_fg = style.item_selected.fg.unwrap();
        let sel_bg = style.item_selected.bg.unwrap();
        let sel_ratio = contrast_ratio(sel_fg, sel_bg);
        assert!(
            sel_ratio >= 4.5,
            "Selected text contrast {:.1}:1 < 4.5:1 (WCAG AA)",
            sel_ratio
        );

        // Match highlight on palette background
        let hl_fg = style.match_highlight.fg.unwrap();
        let hl_ratio = contrast_ratio(hl_fg, bg);
        assert!(
            hl_ratio >= 4.5,
            "Highlight text contrast {:.1}:1 < 4.5:1 (WCAG AA)",
            hl_ratio
        );

        // Description text on palette background
        let desc_fg = style.description.fg.unwrap();
        let desc_ratio = contrast_ratio(desc_fg, bg);
        assert!(
            desc_ratio >= 4.5,
            "Description text contrast {:.1}:1 < 4.5:1 (WCAG AA)",
            desc_ratio
        );
    }

    #[test]
    fn action_item_builder_fields() {
        let item = ActionItem::new("my_id", "My Action")
            .with_description("A description")
            .with_tags(&["tag1", "tag2"])
            .with_category("Category");

        assert_eq!(item.id, "my_id");
        assert_eq!(item.title, "My Action");
        assert_eq!(item.description.as_deref(), Some("A description"));
        assert_eq!(item.tags, vec!["tag1", "tag2"]);
        assert_eq!(item.category.as_deref(), Some("Category"));
    }

    #[test]
    fn action_item_defaults_none() {
        let item = ActionItem::new("id", "title");
        assert!(item.description.is_none());
        assert!(item.tags.is_empty());
        assert!(item.category.is_none());
    }

    #[test]
    fn palette_action_equality() {
        assert_eq!(PaletteAction::Dismiss, PaletteAction::Dismiss);
        assert_eq!(
            PaletteAction::Execute("x".into()),
            PaletteAction::Execute("x".into())
        );
        assert_ne!(PaletteAction::Dismiss, PaletteAction::Execute("x".into()));
    }

    #[test]
    fn match_filter_allows_all() {
        assert!(MatchFilter::All.allows(MatchType::Exact));
        assert!(MatchFilter::All.allows(MatchType::Prefix));
        assert!(MatchFilter::All.allows(MatchType::WordStart));
        assert!(MatchFilter::All.allows(MatchType::Substring));
        assert!(MatchFilter::All.allows(MatchType::Fuzzy));
    }

    #[test]
    fn match_filter_specific_types() {
        assert!(MatchFilter::Exact.allows(MatchType::Exact));
        assert!(!MatchFilter::Exact.allows(MatchType::Fuzzy));
        assert!(MatchFilter::Fuzzy.allows(MatchType::Fuzzy));
        assert!(!MatchFilter::Fuzzy.allows(MatchType::Exact));
    }

    #[test]
    fn palette_default_trait() {
        let palette = CommandPalette::default();
        assert!(!palette.is_visible());
        assert_eq!(palette.action_count(), 0);
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn with_max_visible_builder() {
        let palette = CommandPalette::new().with_max_visible(5);
        // Verify by registering more than 5 items and checking rendering doesn't panic
        let mut palette = palette;
        for i in 0..10 {
            palette.register(format!("Action {i}"), None, &[]);
        }
        palette.open();
        assert_eq!(palette.result_count(), 10);
    }

    #[test]
    fn scorer_stats_accessible() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("a");
        let stats = palette.scorer_stats();
        assert!(stats.full_scans + stats.incremental_scans >= 1);
    }

    #[test]
    fn selected_match_returns_match() {
        let mut palette = CommandPalette::new();
        palette.register("Hello World", None, &[]);
        palette.open();
        palette.set_query("hello");
        let m = palette.selected_match();
        assert!(m.is_some());
        assert_eq!(m.unwrap().action.title, "Hello World");
    }

    #[test]
    fn results_iterator_returns_matches() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();
        let count = palette.results().count();
        assert_eq!(count, 2);
    }

    #[test]
    fn set_match_filter_narrows_results() {
        let mut palette = CommandPalette::new();
        palette.register("Open File", None, &[]);
        palette.register("Save File", None, &[]);
        palette.open();
        palette.set_query("open");
        let before = palette.result_count();

        // Setting to Exact should narrow or keep results
        palette.set_match_filter(MatchFilter::Exact);
        let after = palette.result_count();
        assert!(after <= before);
    }

    #[test]
    fn prefix_filter_uses_art_candidate_set() {
        let mut palette = CommandPalette::new();
        for idx in 0..40 {
            palette.register_action(ActionItem::new(
                format!("file-{idx:02}"),
                format!("File Command {idx:02}"),
            ));
        }
        for idx in 0..80 {
            palette.register_action(ActionItem::new(
                format!("edit-{idx:02}"),
                format!("Edit Command {idx:02}"),
            ));
        }

        palette.open();
        palette.set_match_filter(MatchFilter::Prefix);

        let before = palette.scorer_stats().total_evaluated;
        palette.set_query("file");
        let evaluated_for_query = palette.scorer_stats().total_evaluated - before;

        assert_eq!(palette.result_count(), 40);
        assert_eq!(evaluated_for_query, 40);
    }

    #[test]
    fn prefix_filter_preserves_duplicate_titles() {
        let mut palette = CommandPalette::new();
        palette.register_action(ActionItem::new("open-file-a", "Open File"));
        palette.register_action(ActionItem::new("open-file-b", "Open File"));
        palette.register_action(ActionItem::new("open-folder", "Open Folder"));

        palette.open();
        palette.set_match_filter(MatchFilter::Prefix);
        palette.set_query("open f");

        let ids: Vec<&str> = palette.results().map(|m| m.action.id.as_str()).collect();
        assert_eq!(ids.len(), 3);
        assert!(ids.contains(&"open-file-a"));
        assert!(ids.contains(&"open-file-b"));
        assert!(ids.contains(&"open-folder"));
    }

    #[test]
    fn prefix_filter_does_not_poison_all_match_cache() {
        let mut palette = CommandPalette::new();
        palette.register("Open Preferences", None, &[]);
        palette.register("Preferences: Open", None, &[]);

        palette.open();
        palette.set_match_filter(MatchFilter::Prefix);
        palette.set_query("pref");
        assert_eq!(palette.result_count(), 1);

        palette.set_match_filter(MatchFilter::All);
        let titles: Vec<&str> = palette.results().map(|m| m.action.title.as_str()).collect();
        assert!(titles.contains(&"Open Preferences"));
        assert!(titles.contains(&"Preferences: Open"));
    }

    #[test]
    fn replace_actions_rebuilds_prefix_index() {
        let mut palette = CommandPalette::new();
        palette.register_action(ActionItem::new("open-file", "Open File"));

        palette.open();
        palette.set_match_filter(MatchFilter::Prefix);
        palette.set_query("open");
        assert_eq!(palette.result_count(), 1);

        palette.replace_actions(vec![ActionItem::new("save-file", "Save File")]);
        assert_eq!(palette.result_count(), 0);

        palette.set_query("save");
        assert_eq!(palette.result_count(), 1);
        assert_eq!(
            palette.selected_action().map(|action| action.id.as_str()),
            Some("save-file")
        );
    }

    #[test]
    fn enter_with_no_results_returns_none() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("zzzznotfound");
        assert_eq!(palette.result_count(), 0);

        let enter = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let result = palette.handle_event(&enter);
        assert!(result.is_none());
    }

    #[cfg(feature = "tracing")]
    #[test]
    fn telemetry_emits_in_order() {
        use std::sync::{Arc, Mutex};
        use tracing::Subscriber;
        use tracing_subscriber::Layer;
        use tracing_subscriber::filter::Targets;
        use tracing_subscriber::layer::{Context, SubscriberExt};

        #[derive(Default)]
        struct EventCapture {
            events: Arc<Mutex<Vec<String>>>,
        }

        impl<S> Layer<S> for EventCapture
        where
            S: Subscriber,
        {
            fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
                use tracing::field::{Field, Visit};

                struct EventVisitor {
                    name: Option<String>,
                }

                impl Visit for EventVisitor {
                    fn record_str(&mut self, field: &Field, value: &str) {
                        if field.name() == "event" {
                            self.name = Some(value.to_string());
                        }
                    }

                    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
                        if field.name() == "event" {
                            let raw = format!("{value:?}");
                            let normalized = raw.trim_matches('\"').to_string();
                            self.name = Some(normalized);
                        }
                    }
                }

                let mut visitor = EventVisitor { name: None };
                event.record(&mut visitor);
                if let Some(name) = visitor.name {
                    self.events
                        .lock()
                        .expect("lock telemetry events")
                        .push(name);
                }
            }
        }

        let events = Arc::new(Mutex::new(Vec::new()));
        let capture = EventCapture {
            events: Arc::clone(&events),
        };
        let _trace_test_guard = crate::tracing_test_support::acquire();

        let subscriber = tracing_subscriber::registry()
            .with(capture)
            .with(Targets::new().with_target(TELEMETRY_TARGET, tracing::Level::INFO));
        let _guard = tracing::subscriber::set_default(subscriber);

        // Rebuild interest cache before each step that emits tracing events.
        // Parallel workspace tests can poison the global callsite interest
        // cache between our operations, causing `info!` macros to short-circuit.
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        tracing::callsite::rebuild_interest_cache();
        palette.open();

        let a = Event::Key(KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        tracing::callsite::rebuild_interest_cache();
        let _ = palette.handle_event(&a);

        let enter = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        tracing::callsite::rebuild_interest_cache();
        let _ = palette.handle_event(&enter);
        tracing::callsite::rebuild_interest_cache();
        palette.close();

        let events = events.lock().expect("lock telemetry events");
        let open_idx = events
            .iter()
            .position(|e| e == "palette_opened")
            .expect("palette_opened missing");
        let query_idx = events
            .iter()
            .position(|e| e == "palette_query_updated")
            .expect("palette_query_updated missing");
        let exec_idx = events
            .iter()
            .position(|e| e == "palette_action_executed")
            .expect("palette_action_executed missing");
        let close_idx = events
            .iter()
            .position(|e| e == "palette_closed")
            .expect("palette_closed missing");

        assert!(open_idx < query_idx);
        assert!(query_idx < exec_idx);
        assert!(exec_idx < close_idx);
    }

    // -----------------------------------------------------------------------
    // Edge-case tests (bd-2svld)
    // -----------------------------------------------------------------------

    #[test]
    fn compute_word_starts_empty() {
        let starts = compute_word_starts("");
        assert!(starts.is_empty());
    }

    #[test]
    fn compute_word_starts_single_word() {
        let starts = compute_word_starts("hello");
        assert_eq!(starts, vec![0]);
    }

    #[test]
    fn compute_word_starts_spaces() {
        let starts = compute_word_starts("open file now");
        assert_eq!(starts, vec![0, 5, 10]);
    }

    #[test]
    fn compute_word_starts_hyphen_underscore() {
        let starts = compute_word_starts("git-commit_push");
        // Positions: g=0, c=4, p=11
        assert_eq!(starts, vec![0, 4, 11]);
    }

    #[test]
    fn compute_word_starts_all_separators() {
        let starts = compute_word_starts("- _");
        // '-' at 0 is word start (i==0), ' ' at 1 follows '-' so word start,
        // '_' at 2 follows ' ' so word start
        assert_eq!(starts, vec![0, 1, 2]);
    }

    #[test]
    fn backspace_on_empty_query_is_noop() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        assert_eq!(palette.query(), "");

        let bs = Event::Key(KeyEvent {
            code: KeyCode::Backspace,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&bs);
        assert_eq!(palette.query(), "");
        // Results should still show all items
        assert_eq!(palette.result_count(), 1);
    }

    #[test]
    fn ctrl_a_moves_cursor_to_start() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        // Type "abc"
        for ch in "abc".chars() {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::empty(),
                kind: KeyEventKind::Press,
            });
            let _ = palette.handle_event(&event);
        }
        assert_eq!(palette.query(), "abc");

        let ctrl_a = Event::Key(KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&ctrl_a);
        // Cursor should move to 0 but query unchanged
        assert_eq!(palette.query(), "abc");
    }

    #[test]
    fn key_release_events_ignored() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        let release = Event::Key(KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Release,
        });
        let result = palette.handle_event(&release);
        assert!(result.is_none());
        assert_eq!(palette.query(), "");
    }

    #[test]
    fn resize_event_ignored() {
        let mut palette = CommandPalette::new();
        palette.open();

        let resize = Event::Resize {
            width: 80,
            height: 24,
        };
        let result = palette.handle_event(&resize);
        assert!(result.is_none());
    }

    #[test]
    fn is_essential_returns_true() {
        let palette = CommandPalette::new();
        assert!(palette.is_essential());
    }

    #[test]
    fn render_too_small_area_noop() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        // Width < 10
        let area = Rect::new(0, 0, 9, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 20, &mut pool);
        palette.render(area, &mut frame);
        // Should not panic, cursor not set
        assert!(frame.cursor_position.is_none());
    }

    #[test]
    fn render_too_short_area_noop() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        // Height < 5
        let area = Rect::new(0, 0, 60, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);
        assert!(frame.cursor_position.is_none());
    }

    #[test]
    fn render_hidden_palette_noop() {
        use ftui_render::grapheme_pool::GraphemePool;

        let palette = CommandPalette::new();
        assert!(!palette.is_visible());

        let area = Rect::from_size(60, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 10, &mut pool);
        palette.render(area, &mut frame);
        assert!(frame.cursor_position.is_none());
    }

    #[test]
    fn render_empty_palette_shows_no_actions_hint() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        // No actions registered
        palette.open();

        let area = Rect::from_size(60, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 15, &mut pool);
        palette.render(area, &mut frame);

        // Should show "No actions registered" somewhere in the results area
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_n = false;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('N')
            {
                found_n = true;
                break;
            }
        }
        assert!(found_n, "Should render 'No actions registered' hint");
    }

    #[test]
    fn render_query_no_results_shows_hint() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("zzzznotfound");
        assert_eq!(palette.result_count(), 0);

        let area = Rect::from_size(60, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 15, &mut pool);
        palette.render(area, &mut frame);

        // Should show "No results"
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_n = false;
        for x in 0..60u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('N')
            {
                found_n = true;
                break;
            }
        }
        assert!(found_n, "Should render 'No results' hint");
    }

    #[test]
    fn render_with_category_badge() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        let item = ActionItem::new("git_commit", "Commit Changes").with_category("Git");
        palette.register_action(item);
        palette.open();

        let area = Rect::from_size(80, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 15, &mut pool);
        palette.render(area, &mut frame);

        // Should render "[Git] " badge - look for '[' in results area
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_bracket = false;
        for x in 0..80u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('[')
            {
                found_bracket = true;
                break;
            }
        }
        assert!(found_bracket, "Should render category badge '[Git]'");
    }

    #[test]
    fn render_with_description_text() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Open File", Some("Opens a file from disk"), &[]);
        palette.open();

        let area = Rect::from_size(80, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 15, &mut pool);
        palette.render(area, &mut frame);

        // Description text should appear after the title
        let palette_y = area.y + area.height / 6;
        let result_y = palette_y + 2;
        let mut found_desc_char = false;
        // Description starts with 'O' in "Opens..."
        for x in 20..80u16 {
            if let Some(cell) = frame.buffer.get(x, result_y)
                && cell.content.as_char() == Some('O')
            {
                found_desc_char = true;
                break;
            }
        }
        assert!(found_desc_char, "Description text should be rendered");
    }

    #[test]
    fn open_resets_previous_state() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.register("Beta", None, &[]);
        palette.open();
        palette.set_query("Alpha");

        // Navigate down
        let down = Event::Key(KeyEvent {
            code: KeyCode::Down,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&down);

        // Re-open should reset everything
        palette.open();
        assert_eq!(palette.query(), "");
        assert_eq!(palette.selected_index(), 0);
        assert_eq!(palette.result_count(), 2);
    }

    #[test]
    fn set_match_filter_same_value_is_noop() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("alpha");

        palette.set_match_filter(MatchFilter::All);
        let count1 = palette.result_count();
        // Setting same filter again — should not change anything
        palette.set_match_filter(MatchFilter::All);
        assert_eq!(palette.result_count(), count1);
    }

    #[test]
    fn generation_increments_on_register() {
        let mut palette = CommandPalette::new();
        palette.register("A", None, &[]);
        palette.register("B", None, &[]);
        // Can't read generation directly, but replace_actions also bumps it
        // and invalidates scorer — verify it doesn't panic
        palette.replace_actions(vec![ActionItem::new("c", "C")]);
        palette.open();
        assert_eq!(palette.action_count(), 1);
    }

    #[test]
    fn enable_evidence_tracking_toggle() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        palette.enable_evidence_tracking(true);
        palette.set_query("alpha");
        assert!(palette.result_count() >= 1);

        palette.enable_evidence_tracking(false);
        palette.set_query("alpha");
        assert!(palette.result_count() >= 1);
    }

    #[test]
    fn register_chaining() {
        let mut palette = CommandPalette::new();
        palette
            .register("A", None, &[])
            .register("B", None, &[])
            .register("C", Some("desc"), &["tag"]);
        assert_eq!(palette.action_count(), 3);
    }

    #[test]
    fn register_action_chaining() {
        let mut palette = CommandPalette::new();
        palette
            .register_action(ActionItem::new("a", "A"))
            .register_action(ActionItem::new("b", "B"));
        assert_eq!(palette.action_count(), 2);
    }

    #[test]
    fn page_up_down_navigation() {
        let mut palette = CommandPalette::new().with_max_visible(3);
        for i in 0..10 {
            palette.register(format!("Action {i}"), None, &[]);
        }
        palette.open();
        assert_eq!(palette.selected_index(), 0);

        let pgdn = Event::Key(KeyEvent {
            code: KeyCode::PageDown,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&pgdn);
        assert_eq!(palette.selected_index(), 3); // 0 + max_visible

        let _ = palette.handle_event(&pgdn);
        assert_eq!(palette.selected_index(), 6);

        let _ = palette.handle_event(&pgdn);
        assert_eq!(palette.selected_index(), 9); // clamped to last

        let pgup = Event::Key(KeyEvent {
            code: KeyCode::PageUp,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&pgup);
        assert_eq!(palette.selected_index(), 6); // 9 - 3

        let _ = palette.handle_event(&pgup);
        assert_eq!(palette.selected_index(), 3);

        let _ = palette.handle_event(&pgup);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn page_down_empty_results_is_noop() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert_eq!(palette.result_count(), 0);

        let pgdn = Event::Key(KeyEvent {
            code: KeyCode::PageDown,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&pgdn);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn end_empty_results_is_noop() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert_eq!(palette.result_count(), 0);

        let end = Event::Key(KeyEvent {
            code: KeyCode::End,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&end);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn down_empty_results_is_noop() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert_eq!(palette.result_count(), 0);

        let down = Event::Key(KeyEvent {
            code: KeyCode::Down,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&down);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn selected_action_none_when_empty() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert!(palette.selected_action().is_none());
        assert!(palette.selected_match().is_none());
    }

    #[test]
    fn results_iterator_empty() {
        let mut palette = CommandPalette::new();
        palette.open();
        assert_eq!(palette.results().count(), 0);
    }

    #[test]
    fn scroll_adjust_keeps_selection_visible() {
        let mut palette = CommandPalette::new().with_max_visible(3);
        for i in 0..10 {
            palette.register(format!("Action {i}"), None, &[]);
        }
        palette.open();

        let end = Event::Key(KeyEvent {
            code: KeyCode::End,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&end);
        assert_eq!(palette.selected_index(), 9);
        // scroll_offset should have adjusted so item 9 is visible
        // (scroll_offset = selected + 1 - max_visible = 9 + 1 - 3 = 7)

        let home = Event::Key(KeyEvent {
            code: KeyCode::Home,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&home);
        assert_eq!(palette.selected_index(), 0);
    }

    #[test]
    fn update_filtered_clamps_scroll_offset_after_results_shrink() {
        let mut palette = CommandPalette::new().with_max_visible(3);
        for i in 0..10 {
            palette.register(format!("Action {i}"), None, &[]);
        }
        palette.open();

        let end = Event::Key(KeyEvent {
            code: KeyCode::End,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&end);
        assert!(palette.scroll_offset > 0);

        palette.actions.truncate(1);
        palette.rebuild_title_cache();
        palette.generation = palette.generation.wrapping_add(1);
        palette.update_filtered(false);

        assert_eq!(palette.result_count(), 1);
        assert_eq!(palette.selected, 0);
        assert_eq!(palette.scroll_offset, 0);
        assert_eq!(
            palette
                .selected_action()
                .map(|action| action.title.as_str()),
            Some("Action 0")
        );
    }

    #[test]
    fn action_item_clone() {
        let item = ActionItem::new("id", "Title")
            .with_description("Desc")
            .with_tags(&["a", "b"])
            .with_category("Cat");
        let cloned = item.clone();
        assert_eq!(cloned.id, "id");
        assert_eq!(cloned.title, "Title");
        assert_eq!(cloned.description.as_deref(), Some("Desc"));
        assert_eq!(cloned.tags, vec!["a", "b"]);
        assert_eq!(cloned.category.as_deref(), Some("Cat"));
    }

    #[test]
    fn action_item_debug() {
        let item = ActionItem::new("id", "Title");
        let debug = format!("{:?}", item);
        assert!(debug.contains("ActionItem"));
        assert!(debug.contains("Title"));
    }

    #[test]
    fn palette_action_clone_and_debug() {
        let exec = PaletteAction::Execute("test".into());
        let cloned = exec.clone();
        assert_eq!(exec, cloned);

        let dismiss = PaletteAction::Dismiss;
        let debug = format!("{:?}", dismiss);
        assert!(debug.contains("Dismiss"));
    }

    #[test]
    fn match_filter_traits() {
        // Debug
        let f = MatchFilter::Fuzzy;
        let debug = format!("{:?}", f);
        assert!(debug.contains("Fuzzy"));

        // Clone + Copy
        let f2 = f;
        assert_eq!(f, f2);

        // PartialEq
        assert_eq!(MatchFilter::All, MatchFilter::All);
        assert_ne!(MatchFilter::Exact, MatchFilter::Prefix);
    }

    #[test]
    fn match_filter_specific_allows() {
        assert!(MatchFilter::Prefix.allows(MatchType::Prefix));
        assert!(!MatchFilter::Prefix.allows(MatchType::Exact));
        assert!(!MatchFilter::Prefix.allows(MatchType::Substring));

        assert!(MatchFilter::WordStart.allows(MatchType::WordStart));
        assert!(!MatchFilter::WordStart.allows(MatchType::Fuzzy));

        assert!(MatchFilter::Substring.allows(MatchType::Substring));
        assert!(!MatchFilter::Substring.allows(MatchType::WordStart));
    }

    #[test]
    fn palette_style_default_has_all_colors() {
        let style = PaletteStyle::default();
        assert!(style.border.fg.is_some());
        assert!(style.input.fg.is_some());
        assert!(style.item.fg.is_some());
        assert!(style.item_selected.fg.is_some());
        assert!(style.item_selected.bg.is_some());
        assert!(style.match_highlight.fg.is_some());
        assert!(style.description.fg.is_some());
        assert!(style.category.fg.is_some());
        assert!(style.hint.fg.is_some());
    }

    #[test]
    fn palette_style_debug_and_clone() {
        let style = PaletteStyle::default();
        let debug = format!("{:?}", style);
        assert!(debug.contains("PaletteStyle"));

        let cloned = style.clone();
        // Verify cloned fields match
        assert_eq!(cloned.border.fg, style.border.fg);
    }

    #[test]
    fn with_style_builder() {
        let style = PaletteStyle::default();
        let palette = CommandPalette::new().with_style(style);
        // Should not panic — style applied
        assert!(!palette.is_visible());
    }

    #[test]
    fn command_palette_debug() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        let debug = format!("{:?}", palette);
        assert!(debug.contains("CommandPalette"));
    }

    #[test]
    fn unrecognized_key_returns_none() {
        let mut palette = CommandPalette::new();
        palette.open();

        let tab = Event::Key(KeyEvent {
            code: KeyCode::Tab,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let result = palette.handle_event(&tab);
        assert!(result.is_none());
    }

    #[test]
    fn ctrl_p_when_visible_does_not_reopen() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("test");

        // Ctrl+P while visible should be treated as Ctrl+Char('p')
        let ctrl_p = Event::Key(KeyEvent {
            code: KeyCode::Char('p'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&ctrl_p);
        // The visible palette handles Ctrl+P as a Ctrl char, not toggling
        assert!(palette.is_visible());
    }

    #[test]
    fn close_clears_query_and_results() {
        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();
        palette.set_query("alpha");
        assert!(!palette.query().is_empty());
        assert!(palette.result_count() > 0);

        palette.close();
        assert!(!palette.is_visible());
        assert_eq!(palette.query(), "");
        assert_eq!(palette.result_count(), 0);
    }

    #[test]
    fn render_cursor_position_set() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        let area = Rect::from_size(60, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 15, &mut pool);
        palette.render(area, &mut frame);

        assert!(frame.cursor_position.is_some());
        assert!(frame.cursor_visible);
    }

    #[test]
    fn render_uses_rounded_corners_for_overlay_border() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new();
        palette.register("Alpha", None, &[]);
        palette.open();

        let area = Rect::from_size(60, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 15, &mut pool);
        palette.render(area, &mut frame);

        let palette_width = (area.width * 3 / 5).max(30).min(area.width - 2);
        let result_rows = palette.result_count().min(palette.max_visible);
        let palette_height = (result_rows as u16 + 3)
            .max(5)
            .min(area.height.saturating_sub(2));
        let palette_x = area.x + (area.width.saturating_sub(palette_width)) / 2;
        let palette_y = area.y + area.height / 6;
        let right = palette_x + palette_width - 1;
        let bottom = palette_y + palette_height - 1;

        assert_eq!(
            frame
                .buffer
                .get(palette_x, palette_y)
                .and_then(|c| c.content.as_char()),
            Some('╭')
        );
        assert_eq!(
            frame
                .buffer
                .get(right, palette_y)
                .and_then(|c| c.content.as_char()),
            Some('╮')
        );
        assert_eq!(
            frame
                .buffer
                .get(palette_x, bottom)
                .and_then(|c| c.content.as_char()),
            Some('╰')
        );
        assert_eq!(
            frame
                .buffer
                .get(right, bottom)
                .and_then(|c| c.content.as_char()),
            Some('╯')
        );
    }

    #[test]
    fn render_tall_palette_keeps_bottom_border_inside_area() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new().with_max_visible(25);
        for i in 0..25 {
            palette.register(format!("Command {i}"), None, &[]);
        }
        palette.open();

        let area = Rect::new(0, 0, 80, 24);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        palette.render(area, &mut frame);

        // Bottom border must land inside row 23 (never clipped past area.bottom()).
        let mut found_bottom_left = false;
        let mut found_bottom_right = false;
        for x in area.x..area.right() {
            match frame
                .buffer
                .get(x, area.bottom() - 1)
                .and_then(|c| c.content.as_char())
            {
                Some('╰') => found_bottom_left = true,
                Some('╯') => found_bottom_right = true,
                _ => {}
            }
        }
        assert!(found_bottom_left && found_bottom_right);
    }

    #[test]
    fn render_many_items_with_scroll() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut palette = CommandPalette::new().with_max_visible(3);
        for i in 0..20 {
            palette.register(format!("Action {i}"), None, &[]);
        }
        palette.open();

        // Scroll to bottom
        let end = Event::Key(KeyEvent {
            code: KeyCode::End,
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = palette.handle_event(&end);

        let area = Rect::from_size(60, 15);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 15, &mut pool);
        // Should render without panic even when scrolled
        palette.render(area, &mut frame);
        assert!(frame.cursor_position.is_some());
    }

    /// `register(title, description, tags)` and `ActionItem::with_tags` both
    /// take tags "for boosting search relevance", and the scorer implements
    /// that boost, but the palette never passed tags to it: search ranked by
    /// title alone. "Open Alpha" and "Open Bravo" score identically for
    /// "open", so without tags registration order puts Alpha first; Bravo's
    /// tag must lift it.
    #[test]
    fn tags_boost_an_action_whose_title_already_matches() {
        for filter in [MatchFilter::All, MatchFilter::Prefix] {
            let mut palette = CommandPalette::new();
            palette.register("Open Alpha", None, &[]);
            palette.register("Open Bravo", None, &["opener"]);
            palette.set_match_filter(filter);
            palette.open();
            palette.set_query("open");

            let ranked: Vec<&str> = palette
                .results()
                .map(|found| found.action.title.as_str())
                .collect();
            assert_eq!(ranked, ["Open Bravo", "Open Alpha"], "{filter:?}");
        }
    }

    /// A tag never creates a match on its own, and an empty query - the
    /// unfiltered list - is not reordered by which actions carry tags.
    #[test]
    fn tags_neither_create_matches_nor_reorder_the_empty_query() {
        let mut palette = CommandPalette::new();
        palette.register("Save File", None, &[]);
        palette.register("Close Tab", None, &["save"]);
        palette.open();

        palette.set_query("save");
        let ranked: Vec<&str> = palette
            .results()
            .map(|found| found.action.title.as_str())
            .collect();
        assert_eq!(ranked, ["Save File"], "a tag alone must not match");

        palette.set_query("");
        let ranked: Vec<&str> = palette
            .results()
            .map(|found| found.action.title.as_str())
            .collect();
        assert_eq!(ranked, ["Save File", "Close Tab"], "registration order");
    }

    #[test]
    fn empty_results_in_height_5_area_do_not_overwrite_bottom_border() {
        let mut palette = CommandPalette::new();
        palette.open();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 5, &mut pool);
        Widget::render(&palette, Rect::new(0, 0, 40, 5), &mut frame);
        // Bottom border of the 3-row palette sits at y=3 and must not contain "No actions".
        let row3: String = (0..40)
            .filter_map(|x| frame.buffer.get(x, 3).and_then(|c| c.content.as_char()))
            .collect();
        assert!(
            !row3.contains("No actions"),
            "empty results must not overwrite bottom border: {row3:?}"
        );
    }

    #[test]
    fn paste_and_mouse_scroll_click_and_backdrop_dismiss() {
        let mut palette = CommandPalette::new().with_hit_id(HitId::new(77));
        palette.register("Open File", Some("Open from disk"), &["file"]);
        palette.register("Save File", Some("Save to disk"), &["file"]);
        palette.register("Quit App", Some("Exit"), &["app"]);
        palette.open();

        // Paste inserts single-line sanitized query and filters results.
        let paste = Event::Paste(ftui_core::event::PasteEvent::bracketed("File\n\x07"));
        assert_eq!(palette.handle_event(&paste), None);
        assert_eq!(palette.query(), "File ");
        palette.set_query("File");
        assert_eq!(palette.result_count(), 2);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(80, 24, &mut pool);
        let area = Rect::new(0, 0, 80, 24);
        Widget::render(&palette, area, &mut frame);

        let results_area = palette.last_results_area.get();
        let palette_area = palette.last_palette_area.get();
        assert!(!results_area.is_empty());
        assert_eq!(
            frame.hit_test(results_area.x + 2, results_area.y + 1),
            Some((HitId::new(77), HitRegion::Content, 1))
        );
        assert_eq!(
            frame.hit_test(0, 0),
            Some((HitId::new(77), HitRegion::Content, PALETTE_HIT_BACKDROP))
        );

        // ScrollDown / ScrollUp navigate results.
        assert_eq!(palette.selected_index(), 0);
        let scroll_down = Event::Mouse(MouseEvent::new(
            MouseEventKind::ScrollDown,
            results_area.x + 1,
            results_area.y,
        ));
        assert_eq!(palette.handle_event(&scroll_down), None);
        assert_eq!(palette.selected_index(), 1);
        let scroll_up = Event::Mouse(MouseEvent::new(
            MouseEventKind::ScrollUp,
            results_area.x + 1,
            results_area.y,
        ));
        assert_eq!(palette.handle_event(&scroll_up), None);
        assert_eq!(palette.selected_index(), 0);

        // Clicking row 1 executes that action.
        let expected_second = palette.results().nth(1).unwrap().action.id.clone();
        let click_row1 = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            results_area.x + 2,
            results_area.y + 1,
        ));
        assert_eq!(
            palette.handle_event(&click_row1),
            Some(PaletteAction::Execute(expected_second))
        );
        assert!(!palette.is_visible());

        // Reopen, render, click outside palette -> dismiss.
        palette.open();
        Widget::render(&palette, area, &mut frame);
        assert!(palette_area.x > 0);
        let click_outside = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            0,
            0,
        ));
        assert_eq!(
            palette.handle_event(&click_outside),
            Some(PaletteAction::Dismiss)
        );
        assert!(!palette.is_visible());
    }

    #[test]
    fn degradation_uses_ascii_border_and_rtl_places_prompt_and_marker_on_right() {
        let mut palette = CommandPalette::new().with_fill_area(true);
        palette.register("Alpha", Some("First"), &[]);
        palette.open();

        // SimpleBorders -> ASCII border.
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 8, &mut pool);
        frame.buffer.degradation = ftui_render::budget::DegradationLevel::SimpleBorders;
        Widget::render(&palette, Rect::new(0, 0, 30, 8), &mut frame);
        assert_eq!(frame.buffer.get(0, 0).unwrap().content.as_char(), Some('+'));

        // RTL -> `<` prompt on right of input and `<` selection marker on right of result row.
        let mut rtl_frame = Frame::new(30, 8, &mut pool);
        rtl_frame.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        Widget::render(&palette, Rect::new(0, 0, 30, 8), &mut rtl_frame);
        assert_eq!(
            rtl_frame.buffer.get(28, 1).unwrap().content.as_char(),
            Some('<')
        );
        assert_eq!(
            rtl_frame.buffer.get(28, 2).unwrap().content.as_char(),
            Some('<')
        );

        // Non-empty query in RTL must keep hardware cursor inside input_area (not on '<' at x=28).
        palette.set_query("ab");
        Widget::render(&palette, Rect::new(0, 0, 30, 8), &mut rtl_frame);
        let (cx, cy) = rtl_frame.cursor_position.expect("RTL cursor position");
        assert_eq!(cy, 1);
        assert!(
            cx < 28,
            "RTL cursor must not overlap '<' prompt at col 28, got {cx}"
        );
    }

    #[test]
    fn command_palette_respects_scissor_clipping() {
        let mut palette = CommandPalette::new().with_fill_area(true);
        palette.register("Alpha", Some("First"), &[]);
        palette.open();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 8, &mut pool);
        frame.buffer.set(0, 0, Cell::from_char('K'));
        frame.buffer.set(1, 2, Cell::from_char('M'));
        // Scissor covers only the right half (x >= 15); prior stale cursor must be cleared.
        frame.cursor_position = Some((2, 2));
        frame.cursor_visible = true;
        frame.buffer.push_scissor(Rect::new(15, 0, 15, 8));
        Widget::render(&palette, Rect::new(0, 0, 30, 8), &mut frame);
        frame.buffer.pop_scissor();

        assert_eq!(frame.buffer.get(0, 0).unwrap().content.as_char(), Some('K'));
        assert_eq!(frame.buffer.get(1, 2).unwrap().content.as_char(), Some('M'));
        assert_eq!(
            frame.cursor_position, None,
            "cursor at x=3 must clear stale cursor when clipped by scissor x>=15"
        );
        assert!(!frame.cursor_visible);
    }
}
mod property_tests;
