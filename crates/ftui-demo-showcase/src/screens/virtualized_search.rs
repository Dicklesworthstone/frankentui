#![forbid(unsafe_code)]

//! Virtualized List + Fuzzy Search demo screen.
//!
//! Demonstrates:
//! - `VirtualizedList` with large datasets (10k+ items)
//! - Fuzzy search with incremental filtering
//! - Match highlighting and scoring
//! - Keyboard navigation (J/K, /, Esc, G/Shift+G)
//!
//! Part of bd-2zbk: Demo Showcase: Virtualized List + Fuzzy Search
//!
//! # Telemetry and Diagnostics (bd-2zbk.5)
//!
//! This module provides rich diagnostic logging and telemetry hooks:
//! - JSONL diagnostic output via `DiagnosticLog`
//! - Observable hooks for search, navigation, and filter events
//! - Deterministic mode for reproducible testing
//!
//! ## Environment Variables
//!
//! - `FTUI_VSEARCH_DIAGNOSTICS=true` - Enable verbose diagnostic output
//! - `FTUI_VSEARCH_DETERMINISTIC=true` - Enable deterministic mode

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use web_time::Instant;

use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_layout::{Constraint, Flex};
use ftui_render::cell::PackedRgba;
use ftui_render::frame::Frame;
use ftui_runtime::Cmd;
use ftui_style::Style;
use ftui_text::{Span, Text, display_width};
use ftui_widgets::block::{Alignment, Block};
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::height_predictor::PredictorConfig;
use ftui_widgets::input::TextInput;
use ftui_widgets::paragraph::Paragraph;
use ftui_widgets::virtualized::{
    BetaPosterior, RemeasurePolicy, RenderItem, VirtualizedList, VirtualizedListState,
};
use ftui_widgets::{StatefulWidget, Widget};
use std::cell::{Cell, RefCell};

use super::{HelpEntry, Screen};
use crate::determinism;
use crate::theme;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const TOTAL_ITEMS: usize = 10_000;
const VSEARCH_LIST_HIT_ID: u32 = 4201;

/// Match highlight color (bright yellow/gold).
const MATCH_HIGHLIGHT: PackedRgba = PackedRgba::rgb(255, 215, 0);

// =============================================================================
// Diagnostic Logging (bd-2zbk.5)
// =============================================================================

/// Global diagnostic enable flag (checked once at startup).
static VSEARCH_DIAGNOSTICS_ENABLED: AtomicBool = AtomicBool::new(false);
/// Global monotonic event counter for deterministic ordering.
static VSEARCH_EVENT_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Initialize diagnostic settings from environment.
pub fn init_diagnostics() {
    let enabled = std::env::var("FTUI_VSEARCH_DIAGNOSTICS")
        .map(|v| v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    VSEARCH_DIAGNOSTICS_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Check if diagnostics are enabled.
#[inline]
pub fn diagnostics_enabled() -> bool {
    VSEARCH_DIAGNOSTICS_ENABLED.load(Ordering::Relaxed)
}

/// Set diagnostics enabled state (for testing).
pub fn set_diagnostics_enabled(enabled: bool) {
    VSEARCH_DIAGNOSTICS_ENABLED.store(enabled, Ordering::Relaxed);
}

/// Get next monotonic event sequence number.
#[inline]
fn next_event_seq() -> u64 {
    VSEARCH_EVENT_COUNTER.fetch_add(1, Ordering::Relaxed)
}

/// Reset event counter (for testing determinism).
pub fn reset_event_counter() {
    VSEARCH_EVENT_COUNTER.store(0, Ordering::Relaxed);
}

/// Check if deterministic mode is enabled.
pub fn is_deterministic_mode() -> bool {
    determinism::env_flag("FTUI_VSEARCH_DETERMINISTIC") || determinism::is_demo_deterministic()
}

/// Diagnostic event types for JSONL logging.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiagnosticEventKind {
    /// Search query changed.
    QueryChange,
    /// Filter updated with results.
    FilterUpdate,
    /// Selection moved.
    Navigate,
    /// Focus changed between search and list.
    FocusChange,
    /// Page scroll (up/down).
    PageScroll,
    /// Jump to first/last.
    JumpToEdge,
    /// Fuzzy match performed.
    FuzzyMatch,
    /// Render pass.
    Render,
    /// Tick processed.
    Tick,
}

impl DiagnosticEventKind {
    /// Get the JSONL event type string.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::QueryChange => "query_change",
            Self::FilterUpdate => "filter_update",
            Self::Navigate => "navigate",
            Self::FocusChange => "focus_change",
            Self::PageScroll => "page_scroll",
            Self::JumpToEdge => "jump_to_edge",
            Self::FuzzyMatch => "fuzzy_match",
            Self::Render => "render",
            Self::Tick => "tick",
        }
    }
}

/// JSONL diagnostic log entry.
#[derive(Debug, Clone)]
pub struct DiagnosticEntry {
    /// Monotonic sequence number.
    pub seq: u64,
    /// Timestamp in microseconds.
    pub timestamp_us: u64,
    /// Event kind.
    pub kind: DiagnosticEventKind,
    /// Current query string.
    pub query: Option<String>,
    /// Number of filtered results.
    pub filtered_count: Option<usize>,
    /// Current selection index.
    pub selected: Option<usize>,
    /// Scroll offset.
    pub scroll_offset: Option<usize>,
    /// Focus state (true = search, false = list).
    pub focus_search: Option<bool>,
    /// Navigation direction ("up", "down", "first", "last", etc.).
    pub direction: Option<String>,
    /// Match score (for fuzzy match events).
    pub match_score: Option<i32>,
    /// Current tick count.
    pub tick: u64,
    /// Additional context.
    pub context: Option<String>,
    /// Checksum for determinism verification.
    pub checksum: u64,
}

impl DiagnosticEntry {
    /// Create a new diagnostic entry with current timestamp.
    pub fn new(kind: DiagnosticEventKind, tick: u64) -> Self {
        let timestamp_us = if is_deterministic_mode() {
            tick * 1000
        } else {
            static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
            let start = START.get_or_init(Instant::now);
            start.elapsed().as_micros() as u64
        };

        Self {
            seq: next_event_seq(),
            timestamp_us,
            kind,
            query: None,
            filtered_count: None,
            selected: None,
            scroll_offset: None,
            focus_search: None,
            direction: None,
            match_score: None,
            tick,
            context: None,
            checksum: 0,
        }
    }

    /// Set query.
    #[must_use]
    pub fn with_query(mut self, query: impl Into<String>) -> Self {
        self.query = Some(query.into());
        self
    }

    /// Set filtered count.
    #[must_use]
    pub fn with_filtered_count(mut self, count: usize) -> Self {
        self.filtered_count = Some(count);
        self
    }

    /// Set selection.
    #[must_use]
    pub fn with_selection(mut self, selected: usize, scroll_offset: usize) -> Self {
        self.selected = Some(selected);
        self.scroll_offset = Some(scroll_offset);
        self
    }

    /// Set focus state.
    #[must_use]
    pub fn with_focus(mut self, is_search: bool) -> Self {
        self.focus_search = Some(is_search);
        self
    }

    /// Set navigation direction.
    #[must_use]
    pub fn with_direction(mut self, direction: impl Into<String>) -> Self {
        self.direction = Some(direction.into());
        self
    }

    /// Set match score.
    #[must_use]
    pub fn with_match_score(mut self, score: i32) -> Self {
        self.match_score = Some(score);
        self
    }

    /// Set context.
    #[must_use]
    pub fn with_context(mut self, context: impl Into<String>) -> Self {
        self.context = Some(context.into());
        self
    }

    /// Compute and set checksum.
    #[must_use]
    pub fn with_checksum(mut self) -> Self {
        self.checksum = self.compute_checksum();
        self
    }

    /// Compute FNV-1a hash of entry fields.
    fn compute_checksum(&self) -> u64 {
        let mut hash: u64 = 0xcbf29ce484222325;
        let payload = format!(
            "{:?}{}{}{}{}{}{}{}",
            self.kind,
            self.query.as_deref().unwrap_or(""),
            self.filtered_count.unwrap_or(0),
            self.selected.unwrap_or(0),
            self.scroll_offset.unwrap_or(0),
            self.focus_search.map_or(0, |b| b as u32),
            self.tick,
            self.context.as_deref().unwrap_or("")
        );
        for &b in payload.as_bytes() {
            hash ^= b as u64;
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }

    /// Format as JSONL string.
    pub fn to_jsonl(&self) -> String {
        let mut parts = vec![
            format!("\"seq\":{}", self.seq),
            format!("\"ts_us\":{}", self.timestamp_us),
            format!("\"kind\":\"{}\"", self.kind.as_str()),
            format!("\"tick\":{}", self.tick),
        ];

        if let Some(ref q) = self.query {
            let escaped = q.replace('\\', "\\\\").replace('"', "\\\"");
            parts.push(format!("\"query\":\"{escaped}\""));
        }
        if let Some(c) = self.filtered_count {
            parts.push(format!("\"filtered_count\":{c}"));
        }
        if let Some(s) = self.selected {
            parts.push(format!("\"selected\":{s}"));
        }
        if let Some(o) = self.scroll_offset {
            parts.push(format!("\"scroll_offset\":{o}"));
        }
        if let Some(f) = self.focus_search {
            parts.push(format!("\"focus_search\":{f}"));
        }
        if let Some(ref d) = self.direction {
            parts.push(format!("\"direction\":\"{d}\""));
        }
        if let Some(s) = self.match_score {
            parts.push(format!("\"match_score\":{s}"));
        }
        if let Some(ref ctx) = self.context {
            let escaped = ctx.replace('\\', "\\\\").replace('"', "\\\"");
            parts.push(format!("\"context\":\"{escaped}\""));
        }
        parts.push(format!("\"checksum\":\"{:016x}\"", self.checksum));

        format!("{{{}}}", parts.join(","))
    }
}

/// Diagnostic log collector.
#[derive(Debug, Default)]
pub struct DiagnosticLog {
    entries: Vec<DiagnosticEntry>,
    max_entries: usize,
    write_stderr: bool,
}

impl DiagnosticLog {
    /// Create a new diagnostic log.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            max_entries: 10000,
            write_stderr: false,
        }
    }

    /// Create a log that writes to stderr.
    #[must_use]
    pub fn with_stderr(mut self) -> Self {
        self.write_stderr = true;
        self
    }

    /// Set maximum entries to keep.
    #[must_use]
    pub fn with_max_entries(mut self, max: usize) -> Self {
        self.max_entries = max;
        self
    }

    /// Record a diagnostic entry.
    pub fn record(&mut self, entry: DiagnosticEntry) {
        if self.write_stderr {
            let _ = writeln!(std::io::stderr(), "{}", entry.to_jsonl());
        }
        if self.max_entries > 0 && self.entries.len() >= self.max_entries {
            self.entries.remove(0);
        }
        self.entries.push(entry);
    }

    /// Get all entries.
    pub fn entries(&self) -> &[DiagnosticEntry] {
        &self.entries
    }

    /// Get entries of a specific kind.
    pub fn entries_of_kind(&self, kind: DiagnosticEventKind) -> Vec<&DiagnosticEntry> {
        self.entries.iter().filter(|e| e.kind == kind).collect()
    }

    /// Clear all entries.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Export all entries as JSONL string.
    pub fn to_jsonl(&self) -> String {
        self.entries
            .iter()
            .map(DiagnosticEntry::to_jsonl)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Get summary statistics.
    pub fn summary(&self) -> DiagnosticSummary {
        let mut summary = DiagnosticSummary::default();
        for entry in &self.entries {
            match entry.kind {
                DiagnosticEventKind::QueryChange => summary.query_change_count += 1,
                DiagnosticEventKind::FilterUpdate => summary.filter_update_count += 1,
                DiagnosticEventKind::Navigate => summary.navigate_count += 1,
                DiagnosticEventKind::FocusChange => summary.focus_change_count += 1,
                DiagnosticEventKind::PageScroll => summary.page_scroll_count += 1,
                DiagnosticEventKind::JumpToEdge => summary.jump_to_edge_count += 1,
                DiagnosticEventKind::FuzzyMatch => summary.fuzzy_match_count += 1,
                DiagnosticEventKind::Tick => summary.tick_count += 1,
                DiagnosticEventKind::Render => summary.render_count += 1,
            }
        }
        summary.total_entries = self.entries.len();
        summary
    }
}

/// Summary statistics from a diagnostic log.
#[derive(Debug, Default, Clone)]
pub struct DiagnosticSummary {
    pub total_entries: usize,
    pub query_change_count: usize,
    pub filter_update_count: usize,
    pub navigate_count: usize,
    pub focus_change_count: usize,
    pub page_scroll_count: usize,
    pub jump_to_edge_count: usize,
    pub fuzzy_match_count: usize,
    pub render_count: usize,
    pub tick_count: usize,
}

impl DiagnosticSummary {
    /// Format as JSONL.
    pub fn to_jsonl(&self) -> String {
        format!(
            "{{\"summary\":true,\"total\":{},\"query_change\":{},\"filter_update\":{},\
             \"navigate\":{},\"focus_change\":{},\"page_scroll\":{},\"jump_to_edge\":{},\
             \"fuzzy_match\":{},\"render\":{},\"tick\":{}}}",
            self.total_entries,
            self.query_change_count,
            self.filter_update_count,
            self.navigate_count,
            self.focus_change_count,
            self.page_scroll_count,
            self.jump_to_edge_count,
            self.fuzzy_match_count,
            self.render_count,
            self.tick_count
        )
    }
}

/// Callback type for telemetry hooks.
pub type TelemetryCallback = Box<dyn Fn(&DiagnosticEntry) + Send + Sync>;

/// Telemetry hooks for observing virtualized search events.
#[derive(Default)]
pub struct TelemetryHooks {
    on_query_change: Option<TelemetryCallback>,
    on_filter_update: Option<TelemetryCallback>,
    on_navigate: Option<TelemetryCallback>,
    on_any_event: Option<TelemetryCallback>,
}

impl TelemetryHooks {
    /// Create new empty hooks.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set query change callback.
    #[must_use]
    pub fn on_query_change(mut self, f: impl Fn(&DiagnosticEntry) + Send + Sync + 'static) -> Self {
        self.on_query_change = Some(Box::new(f));
        self
    }

    /// Set filter update callback.
    #[must_use]
    pub fn on_filter_update(
        mut self,
        f: impl Fn(&DiagnosticEntry) + Send + Sync + 'static,
    ) -> Self {
        self.on_filter_update = Some(Box::new(f));
        self
    }

    /// Set navigate callback.
    #[must_use]
    pub fn on_navigate(mut self, f: impl Fn(&DiagnosticEntry) + Send + Sync + 'static) -> Self {
        self.on_navigate = Some(Box::new(f));
        self
    }

    /// Set catch-all callback.
    #[must_use]
    pub fn on_any(mut self, f: impl Fn(&DiagnosticEntry) + Send + Sync + 'static) -> Self {
        self.on_any_event = Some(Box::new(f));
        self
    }

    /// Dispatch an entry to relevant hooks.
    fn dispatch(&self, entry: &DiagnosticEntry) {
        if let Some(ref cb) = self.on_any_event {
            cb(entry);
        }

        match entry.kind {
            DiagnosticEventKind::QueryChange => {
                if let Some(ref cb) = self.on_query_change {
                    cb(entry);
                }
            }
            DiagnosticEventKind::FilterUpdate => {
                if let Some(ref cb) = self.on_filter_update {
                    cb(entry);
                }
            }
            DiagnosticEventKind::Navigate
            | DiagnosticEventKind::PageScroll
            | DiagnosticEventKind::JumpToEdge => {
                if let Some(ref cb) = self.on_navigate {
                    cb(entry);
                }
            }
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Fuzzy Matching
// ---------------------------------------------------------------------------

/// A fuzzy match result with score and match positions.
#[derive(Debug, Clone)]
struct FuzzyMatch {
    /// Index into the original items list.
    index: usize,
    /// Match score (higher = better match).
    score: i32,
    /// Positions of matched characters in the item text.
    positions: Vec<usize>,
}

/// Simple fzy-style fuzzy matching.
///
/// Algorithm: Sequential character matching with gap penalties.
/// - Consecutive matches: +10 bonus
/// - Word boundary matches: +5 bonus
/// - Gap penalty: -1 per skipped character
fn fuzzy_match(query: &str, target: &str) -> Option<FuzzyMatch> {
    if query.is_empty() {
        return None;
    }

    let query_lower: Vec<char> = query.to_lowercase().chars().collect();
    let target_lower: Vec<char> = target.to_lowercase().chars().collect();

    let mut positions = Vec::with_capacity(query_lower.len());
    let mut score: i32 = 0;
    let mut query_idx = 0;
    let mut prev_match_pos: Option<usize> = None;

    for (i, c) in target_lower.iter().enumerate() {
        if query_idx < query_lower.len() && *c == query_lower[query_idx] {
            positions.push(i);

            // Consecutive match bonus
            if let Some(prev) = prev_match_pos {
                if i == prev + 1 {
                    score += 10;
                } else {
                    // Gap penalty
                    score -= (i - prev - 1).min(10) as i32;
                }
            }

            // Word boundary bonus (start of word)
            if i == 0
                || target_lower
                    .get(i.saturating_sub(1))
                    .is_none_or(|c| !c.is_alphanumeric())
            {
                score += 5;
            }

            // Base score for matching
            score += 1;
            prev_match_pos = Some(i);
            query_idx += 1;
        }
    }

    // All query chars must match
    if query_idx == query_lower.len() {
        Some(FuzzyMatch {
            index: 0, // Will be set by caller
            score,
            positions,
        })
    } else {
        None
    }
}

/// A rendered row in the virtualized search results list.
#[derive(Debug, Clone)]
pub struct SearchRow {
    /// Index into the original items list.
    pub index: usize,
    /// Primary item text.
    pub text: String,
    /// Optional preview lines displayed beneath the primary line.
    pub preview_lines: Vec<String>,
    /// Match score (higher = better match).
    pub score: i32,
    /// Positions of matched characters in the primary item text.
    pub positions: Vec<usize>,
}

impl SearchRow {
    /// Construct a new search row with explicit preview lines.
    #[must_use]
    pub fn new(
        index: usize,
        text: impl Into<String>,
        preview_lines: Vec<String>,
        score: i32,
        positions: Vec<usize>,
    ) -> Self {
        Self {
            index,
            text: text.into(),
            preview_lines,
            score,
            positions,
        }
    }

    /// Deterministic preview lines for corpus item `index`.
    #[must_use]
    pub fn preview_for_item(index: usize) -> Vec<String> {
        if index % 4 == 3 {
            vec![format!(
                "  ↳ trace_id=0x{:04x} latency={}ms",
                (index.wrapping_mul(31).wrapping_add(7)) & 0xffff,
                (index % 17) + 1
            )]
        } else {
            Vec::new()
        }
    }
}

impl RenderItem for SearchRow {
    fn render(&self, area: Rect, frame: &mut Frame, selected: bool, skip_rows: u16) {
        if area.is_empty() {
            return;
        }
        let mut row_y = area.y;
        let max_y = area.bottom();

        if skip_rows == 0 && row_y < max_y {
            let line_area = Rect::new(area.x, row_y, area.width, 1);
            render_highlighted_row_into(
                frame,
                line_area,
                &self.text,
                &self.positions,
                selected,
                self.score,
            );
            row_y = row_y.saturating_add(1);
        }

        let preview_skip = skip_rows.saturating_sub(1) as usize;
        let preview_style = if selected {
            Style::new()
                .fg(theme::fg::MUTED)
                .bg(theme::alpha::HIGHLIGHT)
        } else {
            Style::new().fg(theme::fg::MUTED)
        };
        for preview in self.preview_lines.iter().skip(preview_skip) {
            if row_y >= max_y {
                break;
            }
            let p_area = Rect::new(area.x, row_y, area.width, 1);
            Paragraph::new(preview.as_str())
                .style(preview_style)
                .render(p_area, frame);
            row_y = row_y.saturating_add(1);
        }
    }

    fn height(&self) -> u16 {
        (1 + self.preview_lines.len() as u16).max(1)
    }

    fn category(&self) -> usize {
        usize::from(!self.preview_lines.is_empty())
    }
}

fn render_highlighted_row_into(
    frame: &mut Frame,
    area: Rect,
    text: &str,
    positions: &[usize],
    is_selected: bool,
    score: i32,
) {
    let has_matches = !positions.is_empty();

    // Base row style: selection overrides everything, otherwise matched rows are promoted
    // to PRIMARY while non-matches remain SECONDARY.
    let base_style = if is_selected {
        Style::new()
            .fg(theme::fg::PRIMARY)
            .bg(theme::alpha::HIGHLIGHT)
    } else if has_matches {
        Style::new().fg(theme::fg::PRIMARY)
    } else {
        Style::new().fg(theme::fg::SECONDARY)
    };

    // Char-level match style. Background is handled by the paragraph base style; spans only
    // override foreground + attrs to avoid repeated BG compositing in Paragraph.
    let match_style = Style::new().fg(MATCH_HIGHLIGHT).bold();

    // Build spans with match segments highlighted at character indices in `positions`.
    // `positions` is produced by `fuzzy_match()` and is sorted in ascending order.
    let mut spans: Vec<Span<'static>> = Vec::new();
    let mut pos_idx = 0usize;
    let mut seg_is_match = false;
    let mut started = false;
    let mut seg = String::new();

    for (i, ch) in text.chars().enumerate() {
        let is_match = pos_idx < positions.len() && positions[pos_idx] == i;
        if is_match {
            pos_idx += 1;
        }

        if !started {
            seg_is_match = is_match;
            started = true;
        } else if is_match != seg_is_match {
            let flushed = std::mem::take(&mut seg);
            if seg_is_match {
                spans.push(Span::styled(flushed, match_style));
            } else {
                spans.push(Span::raw(flushed));
            }
            seg_is_match = is_match;
        }

        seg.push(ch);
    }

    if !seg.is_empty() || spans.is_empty() {
        if seg_is_match {
            spans.push(Span::styled(seg, match_style));
        } else {
            spans.push(Span::raw(seg));
        }
    }

    // Append score for matched rows (existing behavior), but keep it un-highlighted.
    if has_matches && score != 0 {
        spans.push(Span::styled(
            format!(" [{score}]"),
            Style::new().fg(theme::fg::MUTED),
        ));
    }

    Paragraph::new(Text::from_spans(spans))
        .style(base_style)
        .render(area, frame);
}

// ---------------------------------------------------------------------------
// Focus State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    List,
    Search,
}

// ---------------------------------------------------------------------------
// VirtualizedSearch Screen
// ---------------------------------------------------------------------------

pub struct VirtualizedSearch {
    /// All items in the list.
    items: Vec<String>,
    /// Filtered rows rendered by `VirtualizedList`.
    filtered_rows: Vec<SearchRow>,
    /// Variable-height Fenwick state for `VirtualizedList`.
    list_state: RefCell<VirtualizedListState>,
    /// Viewport height (cached from render, interior-mutable so `view(&self)` can update it).
    viewport_height: Cell<usize>,
    /// Search input widget.
    search_input: TextInput,
    /// Current search query.
    query: String,
    /// Which element has focus.
    focus: Focus,
    /// Tick counter for animation.
    tick_count: u64,
    /// Diagnostic log for telemetry (bd-2zbk.5).
    diagnostic_log: Option<DiagnosticLog>,
    /// Telemetry hooks for external observers (bd-2zbk.5).
    telemetry_hooks: Option<TelemetryHooks>,
    /// Cached list panel area for mouse hit-testing.
    last_list_area: Cell<Rect>,
    /// Cached search bar area for mouse hit-testing.
    last_search_area: Cell<Rect>,
}

impl Default for VirtualizedSearch {
    fn default() -> Self {
        Self::new()
    }
}

impl VirtualizedSearch {
    fn new_list_state(total_items: usize) -> VirtualizedListState {
        let mut state = VirtualizedListState::variable(1)
            .with_predictor(PredictorConfig::default())
            .with_remeasure_policy(RemeasurePolicy::new(BetaPosterior::new(1.0, 1.0), 0.001, 6));
        state.resize_heights(total_items);
        if total_items > 0 {
            state.select(Some(0));
        }
        state
    }

    pub fn new() -> Self {
        // Generate diverse test data
        let items: Vec<String> = (0..TOTAL_ITEMS)
            .map(|i| {
                let category = match i % 8 {
                    0 => "Configuration",
                    1 => "Authentication",
                    2 => "Database",
                    3 => "Network",
                    4 => "FileSystem",
                    5 => "Logging",
                    6 => "Security",
                    _ => "Performance",
                };
                let action = match (i / 8) % 6 {
                    0 => "initialized",
                    1 => "updated",
                    2 => "validated",
                    3 => "processed",
                    4 => "cached",
                    _ => "completed",
                };
                let component = match (i / 48) % 5 {
                    0 => "CoreService",
                    1 => "ApiGateway",
                    2 => "WorkerPool",
                    3 => "CacheManager",
                    _ => "EventBus",
                };
                format!(
                    "[{:05}] {} :: {} {} — payload_{}",
                    i,
                    category,
                    component,
                    action,
                    i % 1000
                )
            })
            .collect();

        let search_input = TextInput::new()
            .with_placeholder("Type to search...")
            .with_style(Style::new().fg(theme::fg::PRIMARY))
            .with_focused(false);

        // Enable diagnostic log if diagnostics are enabled
        let diagnostic_log = if diagnostics_enabled() {
            Some(DiagnosticLog::new())
        } else {
            None
        };

        let mut screen = Self {
            items,
            filtered_rows: Vec::new(),
            list_state: RefCell::new(Self::new_list_state(0)),
            viewport_height: Cell::new(20),
            search_input,
            query: String::new(),
            focus: Focus::List,
            tick_count: 0,
            diagnostic_log,
            telemetry_hooks: None,
            last_list_area: Cell::new(Rect::default()),
            last_search_area: Cell::new(Rect::default()),
        };

        // Initialize with all items (no filter)
        screen.update_filter();
        screen
    }

    /// Create with diagnostic log enabled (for testing).
    #[must_use]
    pub fn with_diagnostics(mut self) -> Self {
        self.diagnostic_log = Some(DiagnosticLog::new());
        self
    }

    /// Create with telemetry hooks.
    #[must_use]
    pub fn with_telemetry_hooks(mut self, hooks: TelemetryHooks) -> Self {
        self.telemetry_hooks = Some(hooks);
        self
    }

    /// Get the diagnostic log (for testing).
    pub fn diagnostic_log(&self) -> Option<&DiagnosticLog> {
        self.diagnostic_log.as_ref()
    }

    /// Get mutable diagnostic log (for testing).
    pub fn diagnostic_log_mut(&mut self) -> Option<&mut DiagnosticLog> {
        self.diagnostic_log.as_mut()
    }

    /// Record a diagnostic entry and dispatch to hooks.
    fn record_diagnostic(&mut self, entry: DiagnosticEntry) {
        let entry = entry.with_checksum();

        // Dispatch to hooks first
        if let Some(ref hooks) = self.telemetry_hooks {
            hooks.dispatch(&entry);
        }

        // Then record to log
        if let Some(ref mut log) = self.diagnostic_log {
            log.record(entry);
        }
    }

    // -------------------------------------------------------------------------
    // Public accessors for testing (bd-2zbk.5)
    // -------------------------------------------------------------------------

    /// Current search query.
    pub fn current_query(&self) -> &str {
        &self.query
    }

    /// Set the search query and rebuild the filtered rows.
    pub fn set_query(&mut self, query: impl Into<String>) {
        self.query = query.into();
        self.update_filter();
    }

    /// Number of filtered results.
    pub fn filtered_count(&self) -> usize {
        self.filtered_rows.len()
    }

    /// Current selection index.
    pub fn selected_index(&self) -> usize {
        self.list_state.borrow().selected().unwrap_or(0)
    }

    /// Current scroll offset.
    pub fn current_scroll_offset(&self) -> usize {
        self.list_state
            .borrow()
            .scroll_offset_clamped(self.filtered_rows.len())
    }

    /// Whether search is focused.
    pub fn is_search_focused(&self) -> bool {
        self.focus == Focus::Search
    }

    /// Total number of items.
    pub fn total_items(&self) -> usize {
        self.items.len()
    }

    /// Scroll to the end of the filtered results and select the last match.
    pub fn scroll_to_end(&mut self) {
        self.select_last();
    }

    /// Return the Fenwick row offset of item `idx` in the filtered list.
    pub fn offset_of_item(&self, idx: usize) -> u32 {
        self.list_state.borrow().offset_of_item(idx)
    }

    /// Update the filtered list based on current query.
    fn update_filter(&mut self) {
        self.filtered_rows.clear();

        if self.query.is_empty() {
            // No query: show all items with default ordering
            self.filtered_rows = self
                .items
                .iter()
                .enumerate()
                .map(|(i, text)| {
                    SearchRow::new(
                        i,
                        text.clone(),
                        SearchRow::preview_for_item(i),
                        0,
                        Vec::new(),
                    )
                })
                .collect();
        } else {
            // Fuzzy match against all items
            let mut matches = Vec::new();
            for (idx, item) in self.items.iter().enumerate() {
                if let Some(mut m) = fuzzy_match(&self.query, item) {
                    m.index = idx;
                    matches.push(m);
                }
            }

            // Sort by score (descending), then by index for stable tie-breaking
            matches.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.index.cmp(&b.index)));
            self.filtered_rows = matches
                .into_iter()
                .map(|m| {
                    SearchRow::new(
                        m.index,
                        self.items[m.index].clone(),
                        SearchRow::preview_for_item(m.index),
                        m.score,
                        m.positions,
                    )
                })
                .collect();
        }

        // Reset selection and scroll via VirtualizedListState
        let len = self.filtered_rows.len();
        *self.list_state.borrow_mut() = Self::new_list_state(len);

        // Record filter update diagnostic
        let top_score = self.filtered_rows.first().map_or(0, |m| m.score);
        let diag = DiagnosticEntry::new(DiagnosticEventKind::FilterUpdate, self.tick_count)
            .with_query(&self.query)
            .with_filtered_count(len)
            .with_selection(self.selected_index(), self.current_scroll_offset())
            .with_match_score(top_score);
        self.record_diagnostic(diag);
    }

    fn select_previous(&mut self) {
        let len = self.filtered_rows.len();
        if len > 0 && self.selected_index() > 0 {
            {
                let mut state = self.list_state.borrow_mut();
                state.select_previous(len);
                let sel = state.selected().unwrap_or(0);
                if sel < state.scroll_offset_clamped(len) {
                    state.scroll_to(sel, len);
                }
            }

            let diag = DiagnosticEntry::new(DiagnosticEventKind::Navigate, self.tick_count)
                .with_direction("up")
                .with_selection(self.selected_index(), self.current_scroll_offset())
                .with_filtered_count(len);
            self.record_diagnostic(diag);
        }
    }

    fn select_next(&mut self) {
        let len = self.filtered_rows.len();
        if len > 0 && self.selected_index() < len - 1 {
            {
                let mut state = self.list_state.borrow_mut();
                state.select_next(len);
                let sel = state.selected().unwrap_or(0);
                let vh = state.visible_count().max(self.viewport_height.get());
                let scroll = state.scroll_offset_clamped(len);
                if vh > 0 && sel >= scroll + vh {
                    state.scroll_to(sel.saturating_sub(vh - 1), len);
                }
            }

            let diag = DiagnosticEntry::new(DiagnosticEventKind::Navigate, self.tick_count)
                .with_direction("down")
                .with_selection(self.selected_index(), self.current_scroll_offset())
                .with_filtered_count(len);
            self.record_diagnostic(diag);
        }
    }

    fn select_first(&mut self) {
        let len = self.filtered_rows.len();
        let moved = self.selected_index() != 0 || self.current_scroll_offset() != 0;
        {
            let mut state = self.list_state.borrow_mut();
            state.select(if len == 0 { None } else { Some(0) });
            state.scroll_to_top();
        }

        if moved {
            let diag = DiagnosticEntry::new(DiagnosticEventKind::JumpToEdge, self.tick_count)
                .with_direction("first")
                .with_selection(self.selected_index(), self.current_scroll_offset())
                .with_filtered_count(len);
            self.record_diagnostic(diag);
        }
    }

    fn select_last(&mut self) {
        let len = self.filtered_rows.len();
        if len > 0 {
            let old_selected = self.selected_index();
            {
                let mut state = self.list_state.borrow_mut();
                state.select(Some(len - 1));
                state.scroll_to_bottom(len);
            }

            if old_selected != self.selected_index() {
                let diag = DiagnosticEntry::new(DiagnosticEventKind::JumpToEdge, self.tick_count)
                    .with_direction("last")
                    .with_selection(self.selected_index(), self.current_scroll_offset())
                    .with_filtered_count(len);
                self.record_diagnostic(diag);
            }
        }
    }

    fn page_up(&mut self) {
        let len = self.filtered_rows.len();
        let vh = self
            .list_state
            .borrow()
            .visible_count()
            .max(self.viewport_height.get());
        if vh > 0 && len > 0 {
            let old_selected = self.selected_index();
            let new_selected = old_selected.saturating_sub(vh);
            {
                let mut state = self.list_state.borrow_mut();
                state.select(Some(new_selected));
                state.page_up(len);
                if new_selected == 0 {
                    state.scroll_to_top();
                } else if new_selected < state.scroll_offset_clamped(len) {
                    state.scroll_to(new_selected, len);
                }
            }

            if old_selected != new_selected {
                let diag = DiagnosticEntry::new(DiagnosticEventKind::PageScroll, self.tick_count)
                    .with_direction("page_up")
                    .with_selection(self.selected_index(), self.current_scroll_offset())
                    .with_filtered_count(len)
                    .with_context(format!("moved {} items", old_selected - new_selected));
                self.record_diagnostic(diag);
            }
        }
    }

    fn page_down(&mut self) {
        let len = self.filtered_rows.len();
        let vh = self
            .list_state
            .borrow()
            .visible_count()
            .max(self.viewport_height.get());
        if len > 0 && vh > 0 {
            let old_selected = self.selected_index();
            let new_selected = (old_selected + vh).min(len - 1);
            {
                let mut state = self.list_state.borrow_mut();
                state.select(Some(new_selected));
                state.page_down(len);
                let scroll = state.scroll_offset_clamped(len);
                if new_selected >= scroll + vh {
                    state.scroll_to(new_selected.saturating_sub(vh - 1), len);
                }
            }

            if old_selected != new_selected {
                let diag = DiagnosticEntry::new(DiagnosticEventKind::PageScroll, self.tick_count)
                    .with_direction("page_down")
                    .with_selection(self.selected_index(), self.current_scroll_offset())
                    .with_filtered_count(len)
                    .with_context(format!("moved {} items", new_selected - old_selected));
                self.record_diagnostic(diag);
            }
        }
    }

    fn render_search_bar(&self, frame: &mut Frame, area: Rect) {
        let is_focused = self.focus == Focus::Search;
        let border_style = if is_focused {
            Style::new().fg(theme::accent::PRIMARY)
        } else {
            Style::new().fg(theme::fg::MUTED)
        };

        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(if is_focused {
                BorderType::Double
            } else {
                BorderType::Rounded
            })
            .title("Search (/ to focus, Esc to clear)")
            .title_alignment(Alignment::Left)
            .style(border_style);

        let inner = block.inner(area);
        block.render(area, frame);

        if !inner.is_empty() {
            // Create a focused version of the input for rendering
            let input = TextInput::new()
                .with_value(&self.query)
                .with_placeholder("Type to search...")
                .with_style(Style::new().fg(theme::fg::PRIMARY))
                .with_focused(is_focused);
            input.render(inner, frame);

            // Set cursor if focused
            if is_focused && !inner.is_empty() {
                let cursor_x =
                    inner.x + display_width(&self.query).min(inner.width as usize - 1) as u16;
                frame.set_cursor(Some((cursor_x, inner.y)));
            }
        }
    }

    fn render_list_panel(&self, frame: &mut Frame, area: Rect) {
        let is_focused = self.focus == Focus::List;
        let border_style = if is_focused {
            Style::new().fg(theme::screen_accent::PERFORMANCE)
        } else {
            Style::new().fg(theme::fg::MUTED)
        };

        let title = if self.query.is_empty() {
            format!("Items ({} total)", self.items.len())
        } else {
            format!(
                "Results ({} of {} match)",
                self.filtered_rows.len(),
                self.items.len()
            )
        };

        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title(&title)
            .title_alignment(Alignment::Center)
            .style(border_style);

        let inner = block.inner(area);
        block.render(area, frame);

        if inner.is_empty() {
            return;
        }

        if self.filtered_rows.is_empty() {
            let msg = if self.query.is_empty() {
                "No items"
            } else {
                "No matches found"
            };
            Paragraph::new(msg)
                .style(Style::new().fg(theme::fg::MUTED))
                .render(inner, frame);
            return;
        }

        let mut state = self.list_state.borrow_mut();
        VirtualizedList::new(&self.filtered_rows)
            .variable_heights()
            .style(Style::new().fg(theme::fg::SECONDARY))
            .highlight_style(
                Style::new()
                    .fg(theme::fg::PRIMARY)
                    .bg(theme::alpha::HIGHLIGHT),
            )
            .hit_id(ftui_render::frame::HitId::new(VSEARCH_LIST_HIT_ID))
            .render(inner, frame, &mut state);
    }

    #[cfg(test)]
    fn render_highlighted_row(
        &self,
        frame: &mut Frame,
        area: Rect,
        text: &str,
        positions: &[usize],
        is_selected: bool,
        score: i32,
    ) {
        render_highlighted_row_into(frame, area, text, positions, is_selected, score);
    }

    fn render_stats_panel(&self, frame: &mut Frame, area: Rect) {
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Stats")
            .title_alignment(Alignment::Center)
            .style(theme::content_border());

        let inner = block.inner(area);
        block.render(area, frame);

        if inner.is_empty() {
            return;
        }

        let top_score = self.filtered_rows.first().map_or(0, |m| m.score);
        let fenwick_line = if diagnostics_enabled() {
            let sel = self.selected_index();
            format!("Fenwick:  {}", self.offset_of_item(sel))
        } else {
            String::new()
        };

        let stats = [
            format!("Total:    {} items", self.items.len()),
            format!("Matches:  {}", self.filtered_rows.len()),
            format!(
                "Selected: {}",
                if self.filtered_rows.is_empty() {
                    0
                } else {
                    self.selected_index() + 1
                }
            ),
            format!("Query:    \"{}\"", self.query),
            format!("Top score: {}", top_score),
            fenwick_line,
            "Keybindings:".into(),
            "  /      Focus search".into(),
            "  Esc    Clear search".into(),
            "  j/k    Navigate".into(),
            "  g/G    Top/Bottom".into(),
            "  PgUp/Dn  Page scroll".into(),
        ];

        for (i, line) in stats.iter().enumerate() {
            if i >= inner.height as usize {
                break;
            }
            let style = if line.is_empty() || line.starts_with(' ') {
                Style::new().fg(theme::fg::MUTED)
            } else if line.starts_with("Keybindings") {
                Style::new().fg(theme::accent::PRIMARY)
            } else {
                Style::new().fg(theme::fg::SECONDARY)
            };
            let row_area = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
            Paragraph::new(line.as_str())
                .style(style)
                .render(row_area, frame);
        }
    }

    /// Handle mouse events: click to select/focus, scroll to navigate.
    fn handle_mouse(&mut self, event: &Event) {
        if let Event::Mouse(mouse) = event {
            let list_area = self.last_list_area.get();
            let search_area = self.last_search_area.get();
            let len = self.filtered_rows.len();

            match mouse.kind {
                MouseEventKind::Down(MouseButton::Left) => {
                    if search_area.contains(mouse.x, mouse.y) {
                        // Click search bar: focus search
                        if self.focus != Focus::Search {
                            self.focus = Focus::Search;
                            self.search_input = TextInput::new()
                                .with_placeholder("Type to search...")
                                .with_style(Style::new().fg(theme::fg::PRIMARY))
                                .with_focused(true);
                        }
                    } else if list_area.contains(mouse.x, mouse.y) {
                        // Click list: select item based on y position in Fenwick index
                        if self.focus == Focus::Search {
                            self.focus = Focus::List;
                            self.search_input = TextInput::new()
                                .with_placeholder("Type to search...")
                                .with_style(Style::new().fg(theme::fg::PRIMARY))
                                .with_focused(false);
                        }
                        let inner_y = u32::from(mouse.y.saturating_sub(list_area.y + 1));
                        let target = {
                            let state = self.list_state.borrow();
                            let top_idx = state.scroll_offset_clamped(len);
                            let top_offset = state.offset_of_item(top_idx);
                            state.find_item_at_offset(top_offset.saturating_add(inner_y))
                        };
                        if target < len {
                            self.list_state.borrow_mut().select(Some(target));
                        }
                    }
                }
                MouseEventKind::ScrollUp if list_area.contains(mouse.x, mouse.y) && len > 0 => {
                    let target = self.selected_index().saturating_sub(3);
                    let mut state = self.list_state.borrow_mut();
                    state.select(Some(target));
                    if target < state.scroll_offset_clamped(len) {
                        state.scroll_to(target, len);
                    }
                }
                MouseEventKind::ScrollDown if list_area.contains(mouse.x, mouse.y) && len > 0 => {
                    let target = (self.selected_index() + 3).min(len - 1);
                    let vh = self
                        .list_state
                        .borrow()
                        .visible_count()
                        .max(self.viewport_height.get());
                    let mut state = self.list_state.borrow_mut();
                    state.select(Some(target));
                    let scroll = state.scroll_offset_clamped(len);
                    if vh > 0 && target >= scroll + vh {
                        state.scroll_to(target.saturating_sub(vh - 1), len);
                    }
                }
                _ => {}
            }
        }
    }
}

impl Screen for VirtualizedSearch {
    type Message = ();

    fn update(&mut self, event: &Event) -> Cmd<Self::Message> {
        if matches!(event, Event::Mouse(_)) {
            self.handle_mouse(event);
            tracing::debug!(
                target: crate::app::TARGET_VIRTUALIZED_SEARCH,
                query_len = self.query.len(),
                filtered = self.filtered_rows.len(),
                selected = self.selected_index(),
                scroll_offset = self.current_scroll_offset(),
                "virtualized_search mouse update"
            );
            return Cmd::none();
        }
        if let Event::Paste(paste) = event {
            if self.focus == Focus::Search {
                let clean: String = paste.text.chars().filter(|c| !c.is_control()).collect();
                if !clean.is_empty() {
                    self.query.push_str(&clean);
                    self.update_filter();
                    let diag =
                        DiagnosticEntry::new(DiagnosticEventKind::QueryChange, self.tick_count)
                            .with_query(&self.query)
                            .with_filtered_count(self.filtered_rows.len())
                            .with_context("pasted");
                    self.record_diagnostic(diag);
                }
            }
            return Cmd::none();
        }
        if let Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press | KeyEventKind::Repeat,
            ..
        }) = event
        {
            let shift = modifiers.contains(Modifiers::SHIFT);

            match self.focus {
                Focus::Search => match code {
                    KeyCode::Escape => {
                        // Clear search and return to list
                        let old_query = self.query.clone();
                        self.query.clear();
                        self.search_input = TextInput::new()
                            .with_placeholder("Type to search...")
                            .with_style(Style::new().fg(theme::fg::PRIMARY))
                            .with_focused(false);
                        self.focus = Focus::List;
                        self.update_filter();

                        // Record focus change
                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::FocusChange, self.tick_count)
                                .with_focus(false)
                                .with_context("search -> list (escape)");
                        self.record_diagnostic(diag);

                        // Record query clear if query was non-empty
                        if !old_query.is_empty() {
                            let diag = DiagnosticEntry::new(
                                DiagnosticEventKind::QueryChange,
                                self.tick_count,
                            )
                            .with_query("")
                            .with_filtered_count(self.filtered_rows.len())
                            .with_context("cleared via escape");
                            self.record_diagnostic(diag);
                        }
                    }
                    KeyCode::Enter => {
                        // Return to list with current filter
                        self.focus = Focus::List;

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::FocusChange, self.tick_count)
                                .with_focus(false)
                                .with_query(&self.query)
                                .with_context("search -> list (enter)");
                        self.record_diagnostic(diag);
                    }
                    KeyCode::Backspace if !self.query.is_empty() => {
                        self.query.pop();
                        self.update_filter();

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::QueryChange, self.tick_count)
                                .with_query(&self.query)
                                .with_filtered_count(self.filtered_rows.len())
                                .with_context("backspace");
                        self.record_diagnostic(diag);
                    }
                    KeyCode::Char(c) => {
                        self.query.push(*c);
                        self.update_filter();

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::QueryChange, self.tick_count)
                                .with_query(&self.query)
                                .with_filtered_count(self.filtered_rows.len())
                                .with_context(format!("typed '{c}'"));
                        self.record_diagnostic(diag);
                    }
                    _ => {}
                },
                Focus::List => match code {
                    KeyCode::Char('/') => {
                        self.focus = Focus::Search;

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::FocusChange, self.tick_count)
                                .with_focus(true)
                                .with_query(&self.query)
                                .with_context("list -> search");
                        self.record_diagnostic(diag);
                    }
                    KeyCode::Escape if !self.query.is_empty() => {
                        self.query.clear();
                        self.update_filter();

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::QueryChange, self.tick_count)
                                .with_query("")
                                .with_filtered_count(self.filtered_rows.len())
                                .with_context("cleared via escape (from list)");
                        self.record_diagnostic(diag);
                    }
                    KeyCode::Char('j') | KeyCode::Down => {
                        self.select_next();
                    }
                    KeyCode::Char('k') | KeyCode::Up => {
                        self.select_previous();
                    }
                    KeyCode::Char('g') if !shift => {
                        self.select_first();
                    }
                    // Legacy terminal input encodes uppercase G without a
                    // separate Shift modifier; enhanced protocols may send g+Shift.
                    KeyCode::Char('G') => {
                        self.select_last();
                    }
                    KeyCode::Char('g') if shift => {
                        self.select_last();
                    }
                    KeyCode::Home => {
                        self.select_first();
                    }
                    KeyCode::End => {
                        self.select_last();
                    }
                    KeyCode::PageUp => {
                        self.page_up();
                    }
                    KeyCode::PageDown => {
                        self.page_down();
                    }
                    // Auto-focus search when typing printable characters
                    KeyCode::Char(c) if c.is_alphanumeric() || c.is_ascii_punctuation() => {
                        self.focus = Focus::Search;
                        self.query.push(*c);
                        self.update_filter();

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::FocusChange, self.tick_count)
                                .with_focus(true)
                                .with_context("list -> search (auto)");
                        self.record_diagnostic(diag);

                        let diag =
                            DiagnosticEntry::new(DiagnosticEventKind::QueryChange, self.tick_count)
                                .with_query(&self.query)
                                .with_filtered_count(self.filtered_rows.len())
                                .with_context(format!("typed '{c}' (auto-focus)"));
                        self.record_diagnostic(diag);
                    }
                    _ => {}
                },
            }
        }
        tracing::debug!(
            target: crate::app::TARGET_VIRTUALIZED_SEARCH,
            query_len = self.query.len(),
            filtered = self.filtered_rows.len(),
            selected = self.selected_index(),
            scroll_offset = self.current_scroll_offset(),
            "virtualized_search update"
        );
        Cmd::none()
    }

    fn view(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }

        // Layout: search bar (3 rows) + main content
        let v_chunks = Flex::vertical()
            .constraints([Constraint::Fixed(3), Constraint::Fill])
            .split(area);
        let search_area = v_chunks[0];
        let content_area = v_chunks[1];

        self.last_search_area.set(search_area);
        self.render_search_bar(frame, search_area);

        // Main content: list (70%) + stats (30%)
        let h_chunks = Flex::horizontal()
            .constraints([Constraint::Percentage(70.0), Constraint::Percentage(30.0)])
            .split(content_area);
        let list_area = h_chunks[0];
        let stats_area = h_chunks[1];

        // Update viewport height from actual render area so navigation (page up/down,
        // ensure_visible) stays in sync after terminal resize.
        let vp = list_area.height.saturating_sub(2) as usize; // -2 for borders
        if vp > 0 {
            self.viewport_height.set(vp);
        }

        self.last_list_area.set(list_area);
        self.render_list_panel(frame, list_area);
        self.render_stats_panel(frame, stats_area);
    }

    fn tick(&mut self, tick_count: u64) {
        self.tick_count = tick_count;
    }

    fn consumes_text_input(&self) -> bool {
        // A focused search box takes text, `q` and `m` included.
        self.is_search_focused()
    }

    fn title(&self) -> &'static str {
        "Virtualized Search"
    }

    fn tab_label(&self) -> &'static str {
        "VirtSearch"
    }

    fn keybindings(&self) -> Vec<HelpEntry> {
        vec![
            HelpEntry {
                key: "/",
                action: "Focus search input",
            },
            HelpEntry {
                key: "Esc",
                action: "Clear search / unfocus",
            },
            HelpEntry {
                key: "j/↓",
                action: "Next item",
            },
            HelpEntry {
                key: "k/↑",
                action: "Previous item",
            },
            HelpEntry {
                key: "g/G",
                action: "First/Last item",
            },
            HelpEntry {
                key: "PgUp/Dn",
                action: "Page scroll",
            },
            HelpEntry {
                key: "Click",
                action: "Select item / focus search",
            },
            HelpEntry {
                key: "Scroll",
                action: "Navigate list",
            },
        ]
    }
}

// =============================================================================
// Unit Tests (bd-2zbk.5)
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // -------------------------------------------------------------------------
    // DiagnosticEventKind tests
    // -------------------------------------------------------------------------

    #[test]
    fn diagnostic_event_kind_as_str() {
        assert_eq!(DiagnosticEventKind::QueryChange.as_str(), "query_change");
        assert_eq!(DiagnosticEventKind::FilterUpdate.as_str(), "filter_update");
        assert_eq!(DiagnosticEventKind::Navigate.as_str(), "navigate");
        assert_eq!(DiagnosticEventKind::FocusChange.as_str(), "focus_change");
        assert_eq!(DiagnosticEventKind::PageScroll.as_str(), "page_scroll");
        assert_eq!(DiagnosticEventKind::JumpToEdge.as_str(), "jump_to_edge");
        assert_eq!(DiagnosticEventKind::FuzzyMatch.as_str(), "fuzzy_match");
        assert_eq!(DiagnosticEventKind::Render.as_str(), "render");
        assert_eq!(DiagnosticEventKind::Tick.as_str(), "tick");
    }

    // -------------------------------------------------------------------------
    // DiagnosticEntry tests
    // -------------------------------------------------------------------------

    #[test]
    fn diagnostic_entry_basic_creation() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42);
        assert_eq!(entry.kind, DiagnosticEventKind::Navigate);
        assert_eq!(entry.tick, 42);
        assert!(entry.query.is_none());
        assert!(entry.selected.is_none());
    }

    #[test]
    fn diagnostic_entry_builder_chain() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::FilterUpdate, 10)
            .with_query("test")
            .with_filtered_count(100)
            .with_selection(5, 0)
            .with_match_score(42)
            .with_context("test context");

        assert_eq!(entry.query.as_deref(), Some("test"));
        assert_eq!(entry.filtered_count, Some(100));
        assert_eq!(entry.selected, Some(5));
        assert_eq!(entry.scroll_offset, Some(0));
        assert_eq!(entry.match_score, Some(42));
        assert_eq!(entry.context.as_deref(), Some("test context"));
    }

    #[test]
    fn diagnostic_entry_with_focus() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::FocusChange, 1).with_focus(true);
        assert_eq!(entry.focus_search, Some(true));

        let entry2 = DiagnosticEntry::new(DiagnosticEventKind::FocusChange, 2).with_focus(false);
        assert_eq!(entry2.focus_search, Some(false));
    }

    #[test]
    fn diagnostic_entry_with_direction() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 5).with_direction("up");
        assert_eq!(entry.direction.as_deref(), Some("up"));
    }

    #[test]
    fn diagnostic_entry_checksum_deterministic() {
        let entry1 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42)
            .with_query("test")
            .with_selection(5, 0)
            .with_checksum();

        let entry2 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42)
            .with_query("test")
            .with_selection(5, 0)
            .with_checksum();

        assert_eq!(entry1.checksum, entry2.checksum);
        assert_ne!(entry1.checksum, 0);
    }

    #[test]
    fn diagnostic_entry_checksum_varies_with_content() {
        let entry1 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42)
            .with_query("test")
            .with_checksum();

        let entry2 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42)
            .with_query("different")
            .with_checksum();

        assert_ne!(entry1.checksum, entry2.checksum);
    }

    #[test]
    fn diagnostic_entry_to_jsonl_basic() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 42).with_checksum();
        let jsonl = entry.to_jsonl();

        assert!(jsonl.starts_with('{'));
        assert!(jsonl.ends_with('}'));
        assert!(jsonl.contains("\"kind\":\"navigate\""));
        assert!(jsonl.contains("\"tick\":42"));
        assert!(jsonl.contains("\"checksum\":"));
    }

    #[test]
    fn diagnostic_entry_to_jsonl_with_query() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 10)
            .with_query("hello world")
            .with_filtered_count(50)
            .with_checksum();
        let jsonl = entry.to_jsonl();

        assert!(jsonl.contains("\"query\":\"hello world\""));
        assert!(jsonl.contains("\"filtered_count\":50"));
    }

    #[test]
    fn diagnostic_entry_to_jsonl_escapes_quotes() {
        let entry = DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 1)
            .with_query("test \"quoted\"")
            .with_checksum();
        let jsonl = entry.to_jsonl();

        assert!(jsonl.contains("\"query\":\"test \\\"quoted\\\"\""));
    }

    // -------------------------------------------------------------------------
    // DiagnosticLog tests
    // -------------------------------------------------------------------------

    #[test]
    fn diagnostic_log_new_empty() {
        let log = DiagnosticLog::new();
        assert!(log.entries().is_empty());
    }

    #[test]
    fn diagnostic_log_record_entry() {
        let mut log = DiagnosticLog::new();
        let entry = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum();
        log.record(entry);

        assert_eq!(log.entries().len(), 1);
        assert_eq!(log.entries()[0].kind, DiagnosticEventKind::Navigate);
    }

    #[test]
    fn diagnostic_log_max_entries() {
        let mut log = DiagnosticLog::new().with_max_entries(5);

        for i in 0..10 {
            let entry = DiagnosticEntry::new(DiagnosticEventKind::Tick, i).with_checksum();
            log.record(entry);
        }

        assert_eq!(log.entries().len(), 5);
        // Should have kept the last 5 entries
        assert_eq!(log.entries()[0].tick, 5);
        assert_eq!(log.entries()[4].tick, 9);
    }

    #[test]
    fn diagnostic_log_clear() {
        let mut log = DiagnosticLog::new();
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 2).with_checksum());

        assert_eq!(log.entries().len(), 2);
        log.clear();
        assert!(log.entries().is_empty());
    }

    #[test]
    fn diagnostic_log_entries_of_kind() {
        let mut log = DiagnosticLog::new();
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 2).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 3).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::FocusChange, 4).with_checksum());

        let nav_entries = log.entries_of_kind(DiagnosticEventKind::Navigate);
        assert_eq!(nav_entries.len(), 2);
        assert_eq!(nav_entries[0].tick, 1);
        assert_eq!(nav_entries[1].tick, 3);

        let query_entries = log.entries_of_kind(DiagnosticEventKind::QueryChange);
        assert_eq!(query_entries.len(), 1);
    }

    #[test]
    fn diagnostic_log_to_jsonl() {
        let mut log = DiagnosticLog::new();
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 2).with_checksum());

        let jsonl = log.to_jsonl();
        let lines: Vec<&str> = jsonl.lines().collect();

        assert_eq!(lines.len(), 2);
        assert!(lines[0].contains("\"tick\":1"));
        assert!(lines[1].contains("\"tick\":2"));
    }

    // -------------------------------------------------------------------------
    // DiagnosticSummary tests
    // -------------------------------------------------------------------------

    #[test]
    fn diagnostic_summary_default() {
        let summary = DiagnosticSummary::default();
        assert_eq!(summary.total_entries, 0);
        assert_eq!(summary.navigate_count, 0);
        assert_eq!(summary.query_change_count, 0);
    }

    #[test]
    fn diagnostic_log_summary() {
        let mut log = DiagnosticLog::new();
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::Navigate, 2).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 3).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::FilterUpdate, 4).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::FocusChange, 5).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::PageScroll, 6).with_checksum());
        log.record(DiagnosticEntry::new(DiagnosticEventKind::JumpToEdge, 7).with_checksum());

        let summary = log.summary();
        assert_eq!(summary.total_entries, 7);
        assert_eq!(summary.navigate_count, 2);
        assert_eq!(summary.query_change_count, 1);
        assert_eq!(summary.filter_update_count, 1);
        assert_eq!(summary.focus_change_count, 1);
        assert_eq!(summary.page_scroll_count, 1);
        assert_eq!(summary.jump_to_edge_count, 1);
    }

    #[test]
    fn diagnostic_summary_to_jsonl() {
        let summary = DiagnosticSummary {
            total_entries: 10,
            navigate_count: 5,
            query_change_count: 2,
            ..Default::default()
        };

        let jsonl = summary.to_jsonl();
        assert!(jsonl.contains("\"summary\":true"));
        assert!(jsonl.contains("\"total\":10"));
        assert!(jsonl.contains("\"navigate\":5"));
        assert!(jsonl.contains("\"query_change\":2"));
    }

    // -------------------------------------------------------------------------
    // TelemetryHooks tests
    // -------------------------------------------------------------------------

    #[test]
    fn telemetry_hooks_default() {
        let hooks = TelemetryHooks::new();
        // Just verify it can be created
        assert!(hooks.on_query_change.is_none());
        assert!(hooks.on_filter_update.is_none());
        assert!(hooks.on_navigate.is_none());
        assert!(hooks.on_any_event.is_none());
    }

    #[test]
    fn telemetry_hooks_on_any_event() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        let hooks = TelemetryHooks::new().on_any(move |_| {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });

        let entry = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum();
        hooks.dispatch(&entry);

        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn telemetry_hooks_on_navigate() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        let hooks = TelemetryHooks::new().on_navigate(move |_| {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });

        // Navigate event should trigger
        let entry1 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 1).with_checksum();
        hooks.dispatch(&entry1);
        assert_eq!(counter.load(Ordering::Relaxed), 1);

        // PageScroll should also trigger on_navigate
        let entry2 = DiagnosticEntry::new(DiagnosticEventKind::PageScroll, 2).with_checksum();
        hooks.dispatch(&entry2);
        assert_eq!(counter.load(Ordering::Relaxed), 2);

        // JumpToEdge should also trigger on_navigate
        let entry3 = DiagnosticEntry::new(DiagnosticEventKind::JumpToEdge, 3).with_checksum();
        hooks.dispatch(&entry3);
        assert_eq!(counter.load(Ordering::Relaxed), 3);

        // QueryChange should NOT trigger on_navigate
        let entry4 = DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 4).with_checksum();
        hooks.dispatch(&entry4);
        assert_eq!(counter.load(Ordering::Relaxed), 3);
    }

    #[test]
    fn telemetry_hooks_on_query_change() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        let counter = Arc::new(AtomicUsize::new(0));
        let counter_clone = counter.clone();

        let hooks = TelemetryHooks::new().on_query_change(move |_| {
            counter_clone.fetch_add(1, Ordering::Relaxed);
        });

        let entry = DiagnosticEntry::new(DiagnosticEventKind::QueryChange, 1).with_checksum();
        hooks.dispatch(&entry);

        assert_eq!(counter.load(Ordering::Relaxed), 1);

        // Navigate should NOT trigger on_query_change
        let entry2 = DiagnosticEntry::new(DiagnosticEventKind::Navigate, 2).with_checksum();
        hooks.dispatch(&entry2);
        assert_eq!(counter.load(Ordering::Relaxed), 1);
    }

    // -------------------------------------------------------------------------
    // Global state tests
    // -------------------------------------------------------------------------

    #[test]
    fn diagnostics_enabled_default_false() {
        // Note: This test may be flaky if run after other tests that enable diagnostics
        // In practice, each test should manage the global state
        set_diagnostics_enabled(false);
        assert!(!diagnostics_enabled());
    }

    #[test]
    fn diagnostics_enabled_toggle() {
        set_diagnostics_enabled(true);
        assert!(diagnostics_enabled());
        set_diagnostics_enabled(false);
        assert!(!diagnostics_enabled());
    }

    #[test]
    fn event_counter_increments() {
        reset_event_counter();
        let seq1 = next_event_seq();
        let seq2 = next_event_seq();
        let seq3 = next_event_seq();

        assert_eq!(seq1, 0);
        assert_eq!(seq2, 1);
        assert_eq!(seq3, 2);
    }

    // -------------------------------------------------------------------------
    // VirtualizedSearch diagnostic integration tests
    // -------------------------------------------------------------------------

    #[test]
    fn virtualized_search_with_diagnostics() {
        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();
        assert!(screen.diagnostic_log().is_some());

        // Note: The initial FilterUpdate from new() is not captured because
        // with_diagnostics() is called after new(). To verify diagnostics work,
        // we trigger a new filter update.
        screen.select_next();

        let log = screen.diagnostic_log().unwrap();
        assert!(!log.entries().is_empty());
        assert!(
            !log.entries_of_kind(DiagnosticEventKind::Navigate)
                .is_empty()
        );
    }

    #[test]
    fn virtualized_search_accessors() {
        let screen = VirtualizedSearch::new();

        assert_eq!(screen.current_query(), "");
        assert_eq!(screen.filtered_count(), TOTAL_ITEMS);
        assert_eq!(screen.selected_index(), 0);
        assert_eq!(screen.current_scroll_offset(), 0);
        assert!(!screen.is_search_focused());
        assert_eq!(screen.total_items(), TOTAL_ITEMS);
    }

    #[test]
    fn virtualized_search_navigation_emits_diagnostics() {
        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();

        // Clear initial diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Navigate down
        screen.select_next();

        let log = screen.diagnostic_log().unwrap();
        let nav_entries = log.entries_of_kind(DiagnosticEventKind::Navigate);
        assert_eq!(nav_entries.len(), 1);
        assert_eq!(nav_entries[0].direction.as_deref(), Some("down"));
        assert_eq!(nav_entries[0].selected, Some(1));
    }

    #[test]
    fn virtualized_search_edge_keys_preserve_list_focus() {
        let mut screen = VirtualizedSearch::new();
        let last = TOTAL_ITEMS - 1;
        for (code, modifiers, expected) in [
            (KeyCode::Char('G'), Modifiers::NONE, last),
            (KeyCode::Char('G'), Modifiers::SHIFT, last),
            (KeyCode::Char('g'), Modifiers::SHIFT, last),
            (KeyCode::Char('g'), Modifiers::NONE, 0),
            (KeyCode::Home, Modifiers::NONE, 0),
            (KeyCode::End, Modifiers::NONE, last),
        ] {
            screen.list_state.borrow_mut().select(Some(TOTAL_ITEMS / 2));
            screen.update(&Event::Key(KeyEvent::new(code).with_modifiers(modifiers)));
            assert_eq!(
                screen.selected_index(),
                expected,
                "edge navigation for {code:?} with {modifiers:?}"
            );
            assert!(!screen.is_search_focused());
            assert!(screen.current_query().is_empty());
            assert_eq!(screen.filtered_count(), TOTAL_ITEMS);
        }
    }

    #[test]
    fn virtualized_search_jump_emits_diagnostics() {
        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();

        // Move to a non-zero position first
        screen.select_next();
        screen.select_next();

        // Clear diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Jump to first
        screen.select_first();

        let log = screen.diagnostic_log().unwrap();
        let jump_entries = log.entries_of_kind(DiagnosticEventKind::JumpToEdge);
        assert_eq!(jump_entries.len(), 1);
        assert_eq!(jump_entries[0].direction.as_deref(), Some("first"));
    }

    #[test]
    fn virtualized_search_page_scroll_emits_diagnostics() {
        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();

        // Set a reasonable viewport height
        screen.viewport_height.set(20);

        // Clear diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Page down
        screen.page_down();

        let log = screen.diagnostic_log().unwrap();
        let scroll_entries = log.entries_of_kind(DiagnosticEventKind::PageScroll);
        assert_eq!(scroll_entries.len(), 1);
        assert_eq!(scroll_entries[0].direction.as_deref(), Some("page_down"));
        assert!(scroll_entries[0].context.is_some());
    }

    #[test]
    fn virtualized_search_focus_change_via_event() {
        use ftui_core::event::{Event, KeyCode, KeyEvent, KeyEventKind, Modifiers};

        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();

        // Clear initial diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Send '/' key to focus search
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('/'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = screen.update(&event);

        let log = screen.diagnostic_log().unwrap();
        let focus_entries = log.entries_of_kind(DiagnosticEventKind::FocusChange);
        assert_eq!(focus_entries.len(), 1);
        assert_eq!(focus_entries[0].focus_search, Some(true));
    }

    #[test]
    fn virtualized_search_query_change_via_event() {
        use ftui_core::event::{Event, KeyCode, KeyEvent, KeyEventKind, Modifiers};

        reset_event_counter();
        let mut screen = VirtualizedSearch::new().with_diagnostics();

        // Focus search first
        screen.focus = Focus::Search;

        // Clear initial diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Type 'a'
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('a'),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        });
        let _ = screen.update(&event);

        assert_eq!(screen.current_query(), "a");

        let log = screen.diagnostic_log().unwrap();
        let query_entries = log.entries_of_kind(DiagnosticEventKind::QueryChange);
        assert!(!query_entries.is_empty());
        assert_eq!(query_entries.last().unwrap().query.as_deref(), Some("a"));
    }

    #[test]
    fn virtualized_search_with_telemetry_hooks() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        reset_event_counter();

        let nav_count = Arc::new(AtomicUsize::new(0));
        let nav_count_clone = nav_count.clone();

        let hooks = TelemetryHooks::new().on_navigate(move |_| {
            nav_count_clone.fetch_add(1, Ordering::Relaxed);
        });

        let mut screen = VirtualizedSearch::new()
            .with_diagnostics()
            .with_telemetry_hooks(hooks);

        // Clear initial diagnostics
        screen.diagnostic_log_mut().unwrap().clear();

        // Navigate
        screen.select_next();
        screen.select_next();
        screen.select_previous();

        // Hooks should have been called
        assert_eq!(nav_count.load(Ordering::Relaxed), 3);
    }

    // -------------------------------------------------------------------------
    // Fuzzy match tests
    // -------------------------------------------------------------------------

    #[test]
    fn fuzzy_match_basic() {
        let result = fuzzy_match("abc", "abcdef");
        assert!(result.is_some());

        let m = result.unwrap();
        assert_eq!(m.positions, vec![0, 1, 2]);
        assert!(m.score > 0);
    }

    #[test]
    fn fuzzy_match_non_consecutive() {
        let result = fuzzy_match("adf", "abcdef");
        assert!(result.is_some());

        let m = result.unwrap();
        assert_eq!(m.positions, vec![0, 3, 5]);
    }

    #[test]
    fn fuzzy_match_case_insensitive() {
        let result = fuzzy_match("ABC", "abcdef");
        assert!(result.is_some());

        let result2 = fuzzy_match("abc", "ABCDEF");
        assert!(result2.is_some());
    }

    #[test]
    fn fuzzy_match_no_match() {
        let result = fuzzy_match("xyz", "abcdef");
        assert!(result.is_none());
    }

    #[test]
    fn fuzzy_match_empty_query() {
        let result = fuzzy_match("", "abcdef");
        assert!(result.is_none());
    }

    #[test]
    fn fuzzy_match_word_boundary_bonus() {
        // Match at word start should score higher
        let result1 = fuzzy_match("cat", "category");
        let result2 = fuzzy_match("cat", "concatenate");

        assert!(result1.is_some());
        assert!(result2.is_some());

        // "cat" at start of "category" should score higher than "cat" in "concatenate"
        assert!(result1.unwrap().score > result2.unwrap().score);
    }

    #[test]
    fn virtualized_search_row_highlights_matching_characters() {
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(32, 1, &mut pool);
        let area = Rect::new(0, 0, 32, 1);

        render_highlighted_row_into(&mut frame, area, "abcdef", &[0, 3, 5], false, 123);

        let fg = |x: u16| frame.buffer.get(x, 0).unwrap().fg;

        // Matched characters (a, d, f) should be highlighted.
        assert_eq!(fg(0), MATCH_HIGHLIGHT);
        assert_eq!(fg(3), MATCH_HIGHLIGHT);
        assert_eq!(fg(5), MATCH_HIGHLIGHT);

        // Non-matched characters in a matched row use PRIMARY fg.
        assert_eq!(fg(1), theme::fg::PRIMARY.into());

        // Score suffix is muted (not match-highlighted).
        // "abcdef [123]" → '[' at x=7
        assert_eq!(fg(7), theme::fg::MUTED.into());
    }

    #[test]
    fn mouse_click_list_selects_item() {
        use crate::screens::Screen;
        let mut screen = VirtualizedSearch::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 120, 40));

        let list_area = screen.last_list_area.get();
        let event = Event::Mouse(ftui_core::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            x: list_area.x + 2,
            y: list_area.y + 3,
            pixel: None,
            modifiers: Modifiers::NONE,
        });
        screen.update(&event);
        assert_eq!(
            screen.selected_index(),
            2,
            "click should select item at row"
        );
    }

    #[test]
    fn mouse_click_search_focuses() {
        use crate::screens::Screen;
        let mut screen = VirtualizedSearch::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 120, 40));

        assert!(matches!(screen.focus, Focus::List));
        let search_area = screen.last_search_area.get();
        let event = Event::Mouse(ftui_core::event::MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            x: search_area.x + 2,
            y: search_area.y + 1,
            pixel: None,
            modifiers: Modifiers::NONE,
        });
        screen.update(&event);
        assert!(
            matches!(screen.focus, Focus::Search),
            "click should focus search"
        );
    }

    #[test]
    fn mouse_scroll_navigates_list() {
        use crate::screens::Screen;
        let mut screen = VirtualizedSearch::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 120, 40));

        let list_area = screen.last_list_area.get();
        let scroll_down = Event::Mouse(ftui_core::event::MouseEvent {
            kind: MouseEventKind::ScrollDown,
            x: list_area.x + 2,
            y: list_area.y + 2,
            pixel: None,
            modifiers: Modifiers::NONE,
        });
        screen.update(&scroll_down);
        assert_eq!(
            screen.selected_index(),
            3,
            "scroll down should advance 3 items"
        );
    }

    #[test]
    fn keybindings_includes_mouse() {
        use crate::screens::Screen;
        let screen = VirtualizedSearch::new();
        let bindings = screen.keybindings();
        assert!(
            bindings.iter().any(|h| h.key == "Click"),
            "missing Click keybinding"
        );
        assert!(
            bindings.iter().any(|h| h.key == "Scroll"),
            "missing Scroll keybinding"
        );
    }

    #[test]
    fn filter_then_scroll_to_end_selects_last_match() {
        use crate::screens::Screen;
        let mut screen = VirtualizedSearch::new();
        // Set query to filter items down to ~20 results
        screen.items = (0..20)
            .map(|i| format!("[00{i:02}] match_target_{i}"))
            .collect();
        screen.query = "match_target".to_string();
        screen.update_filter();
        assert_eq!(screen.filtered_count(), 20);

        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(80, 16, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 80, 16));

        // Press End in List focus
        screen.focus = Focus::List;
        screen.update(&Event::Key(KeyEvent::new(KeyCode::End)));
        screen.view(&mut frame, Rect::new(0, 0, 80, 16));

        assert_eq!(screen.selected_index(), 19);
        let item_offset = screen.offset_of_item(19) as usize;
        let scroll_offset = screen.offset_of_item(screen.current_scroll_offset()) as usize;
        let vp_height = screen.viewport_height.get();
        assert!(
            item_offset >= scroll_offset && item_offset < scroll_offset + vp_height,
            "item_offset {item_offset} must be within [{scroll_offset}, {})",
            scroll_offset + vp_height
        );
    }

    #[test]
    fn search_rows_report_category_by_preview_lines() {
        let row_no_preview = SearchRow {
            index: 0,
            text: "[0000] Configuration::validate_token".to_string(),
            preview_lines: Vec::new(),
            score: 10,
            positions: vec![0, 1],
        };
        assert_eq!(row_no_preview.category(), 0);
        assert_eq!(row_no_preview.height(), 1);

        let row_with_preview = SearchRow {
            index: 3,
            text: "[0003] Network::parse_header".to_string(),
            preview_lines: vec!["      ↳ context: row #0003 detail preview".to_string()],
            score: 20,
            positions: vec![0, 1],
        };
        assert_eq!(row_with_preview.category(), 1);
        assert_eq!(row_with_preview.height(), 2);
    }
}
