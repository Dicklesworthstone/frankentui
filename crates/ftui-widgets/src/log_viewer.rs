#![forbid(unsafe_code)]

//! A scrolling log viewer widget optimized for streaming append-only content.
//!
//! `LogViewer` is THE essential widget for agent harness UIs. It displays streaming
//! logs with scrollback while maintaining UI chrome and handles:
//!
//! - High-frequency log line additions without flicker
//! - Auto-scroll behavior for "follow" mode
//! - Manual scrolling to inspect history
//! - Memory bounds via circular buffer eviction
//! - Substring filtering for log lines
//! - Text search with next/prev match navigation
//!
//! # Architecture
//!
//! LogViewer delegates storage and scroll state to [`Virtualized<Text>`], gaining
//! momentum scrolling, overscan, and page navigation for free. LogViewer adds
//! capacity management (eviction), wrapping, filtering, and search on top.
//!
//! # Example
//! ```ignore
//! use ftui_widgets::log_viewer::{LogViewer, LogViewerState, LogWrapMode};
//! use ftui_text::Text;
//!
//! // Create a viewer with 10,000 line capacity
//! let mut viewer = LogViewer::new(10_000);
//!
//! // Push log lines (styled or plain)
//! viewer.push("Starting process...");
//! viewer.push(Text::styled("ERROR: failed", Style::new().fg(Color::Red)));
//!
//! // Render with state
//! let mut state = LogViewerState::default();
//! viewer.render(area, frame, &mut state);
//! ```

use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
use ftui_core::geometry::Rect;
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::normalization::NormForm;
use ftui_text::search::{
    SearchPolicy, search_ascii_case_insensitive, search_exact, search_normalized,
    search_with_policy,
};
use ftui_text::{
    Line, Span, Text as FtuiText, WrapMode, WrapOptions, display_width, wrap_with_options,
};

use crate::mouse::MouseResult;
use crate::virtualized::{RenderItem, Virtualized, VirtualizedList, VirtualizedListState};
use crate::{StatefulWidget, clear_text_area, draw_text_span, draw_text_span_with_link};
use std::cell::Cell;

/// Hit region for the bottom "N lines below" jump-to-bottom indicator.
pub const LOG_VIEWER_HIT_BOTTOM: HitRegion = HitRegion::Custom(1);

type Text = FtuiText<'static>;

fn text_into_owned(text: FtuiText<'_>) -> FtuiText<'static> {
    FtuiText::from_lines(
        text.into_iter()
            .map(|line| Line::from_spans(line.into_iter().map(Span::into_owned))),
    )
}

/// Line wrapping mode for log lines.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LogWrapMode {
    /// No wrapping, truncate long lines.
    #[default]
    NoWrap,
    /// Wrap at any character boundary.
    CharWrap,
    /// Wrap at word boundaries (Unicode-aware).
    WordWrap,
}

impl From<LogWrapMode> for WrapMode {
    fn from(mode: LogWrapMode) -> Self {
        match mode {
            LogWrapMode::NoWrap => WrapMode::None,
            LogWrapMode::CharWrap => WrapMode::Char,
            LogWrapMode::WordWrap => WrapMode::Word,
        }
    }
}

/// Search mode for log search.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchMode {
    /// Plain substring matching.
    #[default]
    Literal,
    /// Regular expression matching (requires `regex-search` feature).
    Regex,
}

/// Search configuration.
#[derive(Clone, Debug)]
pub struct SearchConfig {
    /// Search mode (literal or regex).
    pub mode: SearchMode,
    /// Whether the search is case-sensitive.
    pub case_sensitive: bool,
    /// Number of context lines around matches (0 = only matching lines).
    pub context_lines: usize,
}

impl Default for SearchConfig {
    fn default() -> Self {
        Self {
            mode: SearchMode::Literal,
            case_sensitive: true,
            context_lines: 0,
        }
    }
}

/// Search state for text search within the log.
#[derive(Debug, Clone)]
struct SearchState {
    /// The search query string (retained for re-search after eviction).
    query: String,
    /// Lowercase query for case-insensitive search optimization.
    query_lower: Option<String>,
    /// Current search configuration.
    config: SearchConfig,
    /// Indices of matching lines.
    matches: Vec<usize>,
    /// Current match index within the matches vector.
    current: usize,
    /// Per-match-line byte ranges for highlighting. Indexed by position in `matches`.
    highlight_ranges: Vec<Vec<(usize, usize)>>,
    /// Compiled regex pattern (behind feature gate).
    #[cfg(feature = "regex-search")]
    compiled_regex: Option<regex::Regex>,
    /// Indices including context lines around matches (sorted, deduped).
    /// `None` when `config.context_lines == 0`.
    context_expanded: Option<Vec<usize>>,
}

/// Statistics tracking incremental vs full-rescan filter/search operations.
///
/// Useful for monitoring the efficiency of the streaming update path.
/// Reset with [`FilterStats::reset`].
#[derive(Debug, Clone, Default)]
pub struct FilterStats {
    /// Lines checked incrementally (O(1) per push).
    pub incremental_checks: u64,
    /// Lines that matched during incremental checks.
    pub incremental_matches: u64,
    /// Full rescans triggered (e.g., by `set_filter` or `search`).
    pub full_rescans: u64,
    /// Total lines scanned during full rescans.
    pub full_rescan_lines: u64,
    /// Search matches added incrementally on push.
    pub incremental_search_matches: u64,
    /// Lines checked incrementally for search matches.
    pub incremental_search_checks: u64,
}

impl FilterStats {
    /// Reset all counters to zero.
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// A scrolling log viewer optimized for streaming append-only content.
///
/// Internally uses [`Virtualized<Text>`] for storage and scroll management,
/// adding capacity enforcement, wrapping, filtering, and search on top.
///
/// # Design Rationale
/// - Virtualized handles scroll offset, follow mode, momentum, page navigation
/// - LogViewer adds max_lines eviction (Virtualized has no built-in capacity limit)
/// - Separate scroll semantics: Virtualized uses "offset from top"; LogViewer
///   exposes "follow mode" (newest at bottom) as the default behavior
/// - wrap_mode configurable per-instance for different use cases
/// - Stateful widget pattern for scroll state preservation across renders
#[derive(Debug, Clone)]
pub struct LogViewer {
    /// Virtualized storage with scroll state management.
    virt: Virtualized<Text>,
    /// Maximum lines to retain (memory bound).
    max_lines: usize,
    /// Optional trailing line count whose span links are retained.
    link_retention_lines: Option<usize>,
    /// Line wrapping mode.
    wrap_mode: LogWrapMode,
    /// Width used for wrapped line height measurements into the Fenwick index.
    last_wrap_width: Cell<u16>,
    /// Default style for lines.
    style: Style,
    /// Highlight style for selected/focused line.
    highlight_style: Option<Style>,
    /// Highlight style for search matches within a line.
    search_highlight_style: Option<Style>,
    /// Active filter pattern (plain substring match).
    filter: Option<String>,
    /// Indices of lines matching the filter (None = show all).
    filtered_indices: Option<Vec<usize>>,
    /// Scroll offset within the filtered set (top index of filtered list).
    filtered_scroll_offset: usize,
    /// Active search state.
    search: Option<SearchState>,
    /// Incremental filter/search statistics.
    filter_stats: FilterStats,
    /// Optional hit ID for mouse row selection and scroll-indicator clicks.
    hit_id: Option<HitId>,
}

/// Separate state for StatefulWidget pattern.
#[derive(Debug, Clone)]
pub struct LogViewerState {
    /// Viewport height from last render (for page up/down).
    pub last_viewport_height: u16,
    /// Total visible line count from last render.
    pub last_visible_lines: usize,
    /// Selected line index (for copy/selection features).
    pub selected_line: Option<usize>,
    /// Variable-height Fenwick state for rendered lines.
    pub list_state: VirtualizedListState,
}

impl Default for LogViewerState {
    fn default() -> Self {
        Self {
            last_viewport_height: 0,
            last_visible_lines: 0,
            selected_line: None,
            list_state: VirtualizedListState::variable(1),
        }
    }
}

impl LogViewerState {
    /// Return the Fenwick row offset of display item `idx`.
    #[must_use]
    pub fn offset_of_item(&self, idx: usize) -> u32 {
        self.list_state.offset_of_item(idx)
    }
}

impl LogViewer {
    /// Create a new LogViewer with specified max line capacity.
    ///
    /// # Arguments
    /// * `max_lines` - Maximum lines to retain. When exceeded, oldest lines
    ///   are evicted. Recommend 10,000-100,000 for typical agent use cases.
    #[must_use]
    pub fn new(max_lines: usize) -> Self {
        Self {
            virt: Virtualized::new(max_lines).with_follow(true),
            max_lines,
            link_retention_lines: None,
            wrap_mode: LogWrapMode::NoWrap,
            last_wrap_width: Cell::new(40),
            style: Style::default(),
            highlight_style: None,
            search_highlight_style: None,
            filter: None,
            filtered_indices: None,
            filtered_scroll_offset: 0,
            search: None,
            filter_stats: FilterStats::default(),
            hit_id: None,
        }
    }

    /// Set a hit ID to enable mouse hit testing for visible log lines and the
    /// jump-to-bottom indicator.
    #[must_use]
    pub fn hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    /// Handle a mouse event for this log viewer.
    ///
    /// - Left-click on a rendered log line (`HitRegion::Content`) selects it
    ///   (or returns [`MouseResult::Activated`] when clicking the already-selected line).
    /// - Left-click on the bottom scroll indicator ([`LOG_VIEWER_HIT_BOTTOM`])
    ///   jumps to the bottom and re-enables follow mode.
    /// - Mouse wheel scrolls up/down by 3 lines (unless `hit` targets a
    ///   different widget ID).
    pub fn handle_mouse(
        &mut self,
        event: &MouseEvent,
        hit: Option<(HitId, HitRegion, u64)>,
        state: &mut LogViewerState,
    ) -> MouseResult {
        match event.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if let (Some(expected), Some((id, region, data))) = (self.hit_id, hit)
                    && id == expected
                {
                    if region == LOG_VIEWER_HIT_BOTTOM {
                        self.scroll_to_bottom();
                        return MouseResult::Scrolled;
                    }
                    if region == HitRegion::Content
                        && let Ok(line_idx) = usize::try_from(data)
                        && line_idx < self.len()
                    {
                        if state.selected_line == Some(line_idx) {
                            return MouseResult::Activated(line_idx);
                        }
                        state.selected_line = Some(line_idx);
                        return MouseResult::Selected(line_idx);
                    }
                }
                MouseResult::Ignored
            }
            MouseEventKind::ScrollUp => {
                if let (Some(expected), Some((id, _, _))) = (self.hit_id, hit)
                    && id != expected
                {
                    return MouseResult::Ignored;
                }
                self.scroll_up(3);
                MouseResult::Scrolled
            }
            MouseEventKind::ScrollDown => {
                if let (Some(expected), Some((id, _, _))) = (self.hit_id, hit)
                    && id != expected
                {
                    return MouseResult::Ignored;
                }
                self.scroll_down(3);
                MouseResult::Scrolled
            }
            _ => MouseResult::Ignored,
        }
    }

    /// Set the wrap mode.
    #[must_use]
    pub fn wrap_mode(mut self, mode: LogWrapMode) -> Self {
        self.set_wrap_mode(mode);
        self
    }

    /// Return the current wrap mode.
    #[must_use]
    pub const fn current_wrap_mode(&self) -> LogWrapMode {
        self.wrap_mode
    }

    /// Update the wrap mode in place and re-measure heights when wrapping is enabled.
    pub fn set_wrap_mode(&mut self, mode: LogWrapMode) {
        self.wrap_mode = mode;
        if matches!(mode, LogWrapMode::NoWrap) {
            let virt = std::mem::replace(&mut self.virt, Virtualized::new(0));
            self.virt = virt.with_fixed_height(1);
        } else {
            let virt = std::mem::replace(&mut self.virt, Virtualized::new(0));
            self.virt = virt.with_variable_heights(1);
            let w = self.last_wrap_width.get().max(1);
            self.measure_heights(w);
        }
    }

    /// Measure wrapped heights of all stored lines at `width` into the Fenwick index.
    pub fn measure_heights(&mut self, width: u16) {
        let w = width.max(1);
        self.last_wrap_width.set(w);
        if matches!(self.wrap_mode, LogWrapMode::NoWrap) {
            return;
        }
        if matches!(
            self.virt.item_height(),
            crate::virtualized::ItemHeight::Fixed(_)
        ) {
            let virt = std::mem::replace(&mut self.virt, Virtualized::new(0));
            self.virt = virt.with_variable_heights(1);
        }
        for idx in 0..self.virt.len() {
            if let Some(line) = self.virt.get(idx) {
                let h = self.wrapped_rows(line, idx, w);
                self.virt.observe_height(idx, h);
            }
        }
    }

    /// Return the Fenwick row offset of line `idx` (sum of heights of lines `< idx`).
    #[must_use]
    pub fn offset_of_item(&self, idx: usize) -> u32 {
        self.virt.offset_of_item(idx)
    }

    /// Keep hyperlink metadata only on the newest `lines` retained records.
    ///
    /// Older records keep their text and styling, but their spans lose link
    /// targets. This applies immediately to existing records and after each
    /// appended line, including lines within a multi-line push. Zero strips all
    /// links. By default, links remain for the full text retention period.
    /// Increasing this limit cannot restore targets already removed.
    #[must_use]
    pub fn retain_links_for_last_lines(mut self, lines: usize) -> Self {
        self.link_retention_lines = Some(lines);
        for index in 0..self.virt.len().saturating_sub(lines) {
            self.strip_line_links(index);
        }
        self
    }

    fn strip_line_links(&mut self, index: usize) {
        let Some(text) = self.virt.get_mut(index) else {
            return;
        };
        if !text
            .lines()
            .iter()
            .flat_map(|line| line.spans())
            .any(|span| span.link.is_some())
        {
            return;
        }
        *text = Text::from_lines(std::mem::take(text).into_iter().map(|line| {
            Line::from_spans(line.into_iter().map(|mut span| {
                span.link = None;
                span
            }))
        }));
    }

    /// Set the default style for lines.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the highlight style for selected lines.
    #[must_use]
    pub fn highlight_style(mut self, style: Style) -> Self {
        self.highlight_style = Some(style);
        self
    }

    /// Set the highlight style for search matches within lines.
    #[must_use]
    pub fn search_highlight_style(mut self, style: Style) -> Self {
        self.search_highlight_style = Some(style);
        self
    }

    /// Returns the total number of log lines.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.virt.len()
    }

    /// Returns true if there are no log lines.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.virt.is_empty()
    }

    /// Append a single log line.
    ///
    /// # Performance
    /// - O(1) amortized for append
    /// - O(1) for eviction when at capacity
    ///
    /// # Auto-scroll Behavior
    /// If follow mode is enabled, view stays at bottom after push.
    pub fn push<'a>(&mut self, line: impl Into<FtuiText<'a>>) {
        let follow_filtered = self.filtered_indices.as_ref().is_some_and(|indices| {
            self.is_filtered_at_bottom(indices.len(), self.virt.visible_count())
        });
        let text: Text = text_into_owned(line.into());

        // Split multi-line text into individual items for smooth scrolling
        for line in text.into_iter() {
            let item = Text::from_line(line);
            let plain = item.to_plain_text();

            // Incremental filter check: test new line against active filter.
            let filter_matched = if let Some(filter) = self.filter.as_ref() {
                self.filter_stats.incremental_checks += 1;
                let matched = plain.contains(filter.as_str());
                if matched {
                    if let Some(indices) = self.filtered_indices.as_mut() {
                        let idx = self.virt.len();
                        indices.push(idx);
                    }
                    self.filter_stats.incremental_matches += 1;
                }
                matched
            } else {
                false
            };

            // Incremental search check: test new line against active search query.
            // Only add to search matches if (a) there is no filter or (b) the
            // line passed the filter, because search results respect the filter.
            let mut search_matched_new = false;
            if let Some(ref mut search) = self.search {
                let should_check = self.filter.is_none() || filter_matched;
                if should_check {
                    self.filter_stats.incremental_search_checks += 1;
                    let ranges = find_match_ranges(
                        &plain,
                        &search.query,
                        search.query_lower.as_deref(),
                        &search.config,
                        #[cfg(feature = "regex-search")]
                        search.compiled_regex.as_ref(),
                    );
                    if !ranges.is_empty() {
                        let idx = self.virt.len();
                        search.matches.push(idx);
                        search.highlight_ranges.push(ranges);
                        self.filter_stats.incremental_search_matches += 1;
                        search_matched_new = true;
                    }
                }
            }

            self.virt.push(item);
            if !matches!(self.wrap_mode, LogWrapMode::NoWrap) {
                let idx = self.virt.len().saturating_sub(1);
                let w = self.last_wrap_width.get().max(1);
                if let Some(added) = self.virt.get(idx) {
                    let h = self.wrapped_rows(added, idx, w);
                    self.virt.observe_height(idx, h);
                }
            }

            // Only one record crosses the metadata boundary per appended line.
            if let Some(lines) = self.link_retention_lines
                && let Some(index) = self
                    .virt
                    .len()
                    .checked_sub(lines)
                    .and_then(|n| n.checked_sub(1))
            {
                self.strip_line_links(index);
            }

            // Enforce capacity
            if self.virt.len() > self.max_lines {
                let removed = self.virt.trim_front(self.max_lines);

                // Adjust filtered indices
                if let Some(ref mut indices) = self.filtered_indices {
                    let mut filtered_removed = 0usize;
                    indices.retain_mut(|idx| {
                        if *idx < removed {
                            filtered_removed += 1;
                            false
                        } else {
                            *idx -= removed;
                            true
                        }
                    });
                    if filtered_removed > 0 {
                        self.filtered_scroll_offset =
                            self.filtered_scroll_offset.saturating_sub(filtered_removed);
                    }
                    if indices.is_empty() {
                        self.filtered_scroll_offset = 0;
                    }
                }

                // Adjust search match indices and corresponding highlight_ranges
                if let Some(ref mut search) = self.search {
                    let mut keep = Vec::with_capacity(search.matches.len());
                    let mut new_highlights = Vec::with_capacity(search.highlight_ranges.len());
                    let mut evicted_matches = 0;
                    for (i, idx) in search.matches.iter_mut().enumerate() {
                        if *idx < removed {
                            evicted_matches += 1;
                        } else {
                            *idx -= removed;
                            keep.push(*idx);
                            if i < search.highlight_ranges.len() {
                                new_highlights
                                    .push(std::mem::take(&mut search.highlight_ranges[i]));
                            }
                        }
                    }
                    search.matches = keep;
                    search.highlight_ranges = new_highlights;
                    search.current = search.current.saturating_sub(evicted_matches);
                    // Clamp current to valid range
                    if !search.matches.is_empty() {
                        search.current = search.current.min(search.matches.len() - 1);
                    } else {
                        search.current = 0;
                    }
                    // Recompute context expansion if needed
                    if search.config.context_lines > 0 {
                        search.context_expanded = Some(expand_context(
                            &search.matches,
                            search.config.context_lines,
                            self.virt.len(),
                        ));
                    }
                }
            } else if let Some(ref mut search) = self.search
                && search.config.context_lines > 0
            {
                let new_idx = self.virt.len().saturating_sub(1);
                let extends_trailing_context = search
                    .matches
                    .last()
                    .is_some_and(|&m| new_idx.saturating_sub(m) <= search.config.context_lines);
                if search_matched_new || extends_trailing_context {
                    search.context_expanded = Some(expand_context(
                        &search.matches,
                        search.config.context_lines,
                        self.virt.len(),
                    ));
                }
            }

            if follow_filtered
                && let Some(indices) = self.filtered_indices.as_ref()
                && !indices.is_empty()
            {
                self.filtered_scroll_offset = indices.len().saturating_sub(1);
            }
        }
    }

    /// Append multiple lines efficiently.
    pub fn push_many<'a>(&mut self, lines: impl IntoIterator<Item = impl Into<FtuiText<'a>>>) {
        for line in lines {
            self.push(line);
        }
    }

    /// Scroll up by N lines. Disables follow mode.
    pub fn scroll_up(&mut self, lines: usize) {
        if self.filtered_indices.is_some() {
            // Clamp usize::MAX sentinel (set by scroll_to_bottom when viewport unknown)
            if let Some(filtered_total) = self.filtered_indices.as_ref().map(Vec::len) {
                let max = filtered_total.saturating_sub(1);
                if self.filtered_scroll_offset > max {
                    self.filtered_scroll_offset = max;
                }
            }
            self.filtered_scroll_offset = self.filtered_scroll_offset.saturating_sub(lines);
            self.virt.set_follow(false);
        } else {
            let delta = i32::try_from(lines).unwrap_or(i32::MAX);
            self.virt.scroll(-delta);
        }
    }

    /// Scroll down by N lines. Re-enables follow mode if at bottom.
    pub fn scroll_down(&mut self, lines: usize) {
        if let Some(filtered_total) = self.filtered_indices.as_ref().map(Vec::len) {
            if filtered_total == 0 {
                self.filtered_scroll_offset = 0;
            } else {
                // Clamp usize::MAX sentinel before arithmetic
                let visible_count = self.virt.visible_count();
                let max_offset = filtered_total.saturating_sub(visible_count.max(1));
                if self.filtered_scroll_offset > max_offset {
                    self.filtered_scroll_offset = max_offset;
                }
                self.filtered_scroll_offset = self.filtered_scroll_offset.saturating_add(lines);
                if self.filtered_scroll_offset > max_offset {
                    self.filtered_scroll_offset = max_offset;
                }
            }
            // Re-enable follow if we scrolled to the bottom of the filtered set.
            let vc = self.virt.visible_count();
            if self.is_filtered_at_bottom(filtered_total, vc) {
                self.virt.set_follow(true);
            }
        } else {
            let delta = i32::try_from(lines).unwrap_or(i32::MAX);
            self.virt.scroll(delta);
            if self.virt.is_at_bottom() {
                self.virt.set_follow(true);
            }
        }
    }

    /// Jump to top of log history. Disables follow mode.
    pub fn scroll_to_top(&mut self) {
        if self.filtered_indices.is_some() {
            self.filtered_scroll_offset = 0;
            self.virt.set_follow(false);
        } else {
            self.virt.scroll_to_top();
        }
    }

    /// Jump to bottom and re-enable follow mode.
    pub fn scroll_to_bottom(&mut self) {
        if let Some(filtered_total) = self.filtered_indices.as_ref().map(Vec::len) {
            if filtered_total == 0 {
                self.filtered_scroll_offset = 0;
            } else {
                let visible_count = self.virt.visible_count();
                if visible_count == 0 {
                    // Viewport unknown; keep sentinel and clamp during render.
                    self.filtered_scroll_offset = usize::MAX;
                } else {
                    self.filtered_scroll_offset = filtered_total.saturating_sub(visible_count);
                }
            }
            self.virt.set_follow(true);
        } else {
            self.virt.scroll_to_end();
        }
    }

    /// Page up (scroll by viewport height).
    ///
    /// Uses the visible count tracked by the Virtualized container.
    /// The `state` parameter is accepted for API compatibility.
    pub fn page_up(&mut self, _state: &LogViewerState) {
        if self.filtered_indices.is_some() {
            let lines = _state.last_viewport_height as usize;
            if lines > 0 {
                self.scroll_up(lines);
            }
        } else {
            self.virt.page_up();
        }
    }

    /// Page down (scroll by viewport height).
    ///
    /// Uses the visible count tracked by the Virtualized container.
    /// The `state` parameter is accepted for API compatibility.
    pub fn page_down(&mut self, _state: &LogViewerState) {
        if self.filtered_indices.is_some() {
            let lines = _state.last_viewport_height as usize;
            if lines > 0 {
                self.scroll_down(lines);
            }
        } else {
            self.virt.page_down();
            if self.virt.is_at_bottom() {
                self.virt.set_follow(true);
            }
        }
    }

    /// Check if currently scrolled to the bottom.
    ///
    /// Returns `true` when follow mode is active (even before first render
    /// when the viewport size is unknown).
    #[must_use]
    pub fn is_at_bottom(&self) -> bool {
        if let Some(indices) = self.filtered_indices.as_ref() {
            self.is_filtered_at_bottom(indices.len(), self.virt.visible_count())
        } else {
            self.virt.follow_mode() || self.virt.is_at_bottom()
        }
    }

    /// Total line count in buffer.
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.virt.len()
    }

    /// Current top scroll offset in lines.
    #[must_use]
    pub fn scroll_offset(&self) -> usize {
        if let Some(indices) = self.filtered_indices.as_ref() {
            self.filtered_scroll_offset
                .min(indices.len().saturating_sub(1))
        } else {
            self.virt.scroll_offset()
        }
    }

    /// Check if follow mode (auto-scroll) is enabled.
    #[must_use]
    pub fn auto_scroll_enabled(&self) -> bool {
        self.virt.follow_mode()
    }

    /// Set follow mode (auto-scroll) state.
    pub fn set_auto_scroll(&mut self, enabled: bool) {
        self.virt.set_follow(enabled);
    }

    /// Toggle follow mode on/off.
    pub fn toggle_follow(&mut self) {
        let current = self.virt.follow_mode();
        self.virt.set_follow(!current);
    }

    /// Clear all lines.
    pub fn clear(&mut self) {
        self.virt.clear();
        self.filtered_indices = self.filter.as_ref().map(|_| Vec::new());
        self.filtered_scroll_offset = 0;
        self.search = None;
        self.filter_stats.reset();
    }

    /// Get a reference to the incremental filter/search statistics.
    ///
    /// Use this to monitor how often the streaming incremental path is used
    /// versus full rescans.
    #[must_use]
    pub fn filter_stats(&self) -> &FilterStats {
        &self.filter_stats
    }

    /// Get a mutable reference to the filter statistics (for resetting).
    pub fn filter_stats_mut(&mut self) -> &mut FilterStats {
        &mut self.filter_stats
    }

    /// Set a filter pattern (plain substring match).
    ///
    /// Only lines containing the pattern will be shown. Pass `None` to clear.
    pub fn set_filter(&mut self, pattern: Option<&str>) {
        match pattern {
            Some(pat) if !pat.is_empty() => {
                // Full rescan: rebuild filtered indices from all lines.
                self.filter_stats.full_rescans += 1;
                self.filter_stats.full_rescan_lines += self.virt.len() as u64;
                let mut indices = Vec::new();
                for idx in 0..self.virt.len() {
                    if let Some(item) = self.virt.get(idx)
                        && item.to_plain_text().contains(pat)
                    {
                        indices.push(idx);
                    }
                }
                self.filter = Some(pat.to_string());
                self.filtered_indices = Some(indices);
                self.filtered_scroll_offset = if let Some(indices) = self.filtered_indices.as_ref()
                {
                    if indices.is_empty() {
                        0
                    } else if self.virt.follow_mode() || self.virt.is_at_bottom() {
                        indices.len().saturating_sub(1)
                    } else {
                        let scroll_offset = self.virt.scroll_offset();
                        indices.partition_point(|&idx| idx < scroll_offset)
                    }
                } else {
                    0
                };
                self.search = None;
            }
            _ => {
                self.filter = None;
                self.filtered_indices = None;
                self.filtered_scroll_offset = 0;
                self.search = None;
            }
        }
    }

    /// Search for text and return match count.
    ///
    /// Convenience wrapper using default config (literal, case-sensitive, no context).
    /// Sets up search state for navigation with `next_match` / `prev_match`.
    pub fn search(&mut self, query: &str) -> usize {
        self.search_with_config(query, SearchConfig::default())
    }

    /// Search with full configuration (mode, case sensitivity, context lines).
    ///
    /// Returns match count. Sets up state for `next_match` / `prev_match`.
    pub fn search_with_config(&mut self, query: &str, config: SearchConfig) -> usize {
        if query.is_empty() {
            self.search = None;
            return 0;
        }

        // Compile regex if needed
        #[cfg(feature = "regex-search")]
        let compiled_regex = if config.mode == SearchMode::Regex {
            match compile_regex(query, &config) {
                Some(re) => Some(re),
                None => {
                    // Invalid regex — clear search and return 0
                    self.search = None;
                    return 0;
                }
            }
        } else {
            None
        };

        // Pre-compute lowercase query for optimization
        let query_lower = if !config.case_sensitive {
            Some(query.to_ascii_lowercase())
        } else {
            None
        };

        // Full rescan for search matches.
        self.filter_stats.full_rescans += 1;
        let mut matches = Vec::new();
        let mut highlight_ranges = Vec::new();

        let iter: Box<dyn Iterator<Item = usize>> =
            if let Some(indices) = self.filtered_indices.as_ref() {
                self.filter_stats.full_rescan_lines += indices.len() as u64;
                Box::new(indices.iter().copied())
            } else {
                self.filter_stats.full_rescan_lines += self.virt.len() as u64;
                Box::new(0..self.virt.len())
            };

        for idx in iter {
            if let Some(item) = self.virt.get(idx) {
                let plain = item.to_plain_text();
                let ranges = find_match_ranges(
                    &plain,
                    query,
                    query_lower.as_deref(),
                    &config,
                    #[cfg(feature = "regex-search")]
                    compiled_regex.as_ref(),
                );
                if !ranges.is_empty() {
                    matches.push(idx);
                    highlight_ranges.push(ranges);
                }
            }
        }

        let count = matches.len();

        let context_expanded = if config.context_lines > 0 {
            Some(expand_context(
                &matches,
                config.context_lines,
                self.virt.len(),
            ))
        } else {
            None
        };

        self.search = Some(SearchState {
            query: query.to_string(),
            query_lower,
            config,
            matches,
            current: 0,
            highlight_ranges,
            #[cfg(feature = "regex-search")]
            compiled_regex,
            context_expanded,
        });

        // Jump to first match
        if let Some(ref search) = self.search
            && let Some(&idx) = search.matches.first()
        {
            self.scroll_to_match(idx);
        }

        count
    }

    /// Jump to next search match.
    pub fn next_match(&mut self) {
        if let Some(ref mut search) = self.search
            && !search.matches.is_empty()
        {
            search.current = (search.current + 1) % search.matches.len();
            let idx = search.matches[search.current];
            self.scroll_to_match(idx);
        }
    }

    /// Jump to previous search match.
    pub fn prev_match(&mut self) {
        if let Some(ref mut search) = self.search
            && !search.matches.is_empty()
        {
            search.current = if search.current == 0 {
                search.matches.len() - 1
            } else {
                search.current - 1
            };
            let idx = search.matches[search.current];
            self.scroll_to_match(idx);
        }
    }

    /// Clear active search.
    pub fn clear_search(&mut self) {
        self.search = None;
    }

    /// Get current search match info: (current_match_1indexed, total_matches).
    #[must_use]
    pub fn search_info(&self) -> Option<(usize, usize)> {
        self.search.as_ref().and_then(|s| {
            if s.matches.is_empty() {
                None
            } else {
                Some((s.current + 1, s.matches.len()))
            }
        })
    }

    /// Get the highlight byte ranges for a given line index, if any.
    ///
    /// Returns `Some(&[(start, end)])` when the line is a search match.
    #[must_use]
    pub fn highlight_ranges_for_line(&self, line_idx: usize) -> Option<&[(usize, usize)]> {
        let search = self.search.as_ref()?;
        let pos = search.matches.iter().position(|&m| m == line_idx)?;
        search.highlight_ranges.get(pos).map(|v| v.as_slice())
    }

    /// Get the context-expanded line indices, if context lines are configured.
    ///
    /// Returns `None` when no search is active or `context_lines == 0`.
    #[must_use]
    pub fn context_line_indices(&self) -> Option<&[usize]> {
        self.search
            .as_ref()
            .and_then(|s| s.context_expanded.as_deref())
    }

    /// Returns the fraction of recent pushes that matched the active search.
    ///
    /// Useful for callers integrating with an `EProcessThrottle` to decide
    /// when to trigger a full UI refresh vs. deferring.
    /// Returns 0.0 when no search is active or no incremental checks occurred.
    #[must_use]
    pub fn search_match_rate_hint(&self) -> f64 {
        let stats = &self.filter_stats;
        if stats.incremental_search_checks == 0 {
            return 0.0;
        }
        stats.incremental_search_matches as f64 / stats.incremental_search_checks as f64
    }

    /// Rows `text` occupies at `width` under the current wrap mode; the same
    /// decision [`Self::render_line`] makes.
    fn wrapped_rows(&self, text: &Text, line_idx: usize, width: u16) -> u16 {
        if matches!(self.wrap_mode, LogWrapMode::NoWrap) {
            return 1;
        }
        let content = text.to_plain_text();
        if display_width(&content) <= width as usize {
            return 1;
        }
        let has_highlight = self
            .highlight_ranges_for_line(line_idx)
            .is_some_and(|r| !r.is_empty());
        if !has_highlight && let Some(styled_line) = text.lines().first() {
            return u16::try_from(
                styled_line
                    .wrap(width as usize, self.wrap_mode.into())
                    .len(),
            )
            .unwrap_or(u16::MAX)
            .max(1);
        }
        let options = WrapOptions::new(width as usize).mode(self.wrap_mode.into());
        u16::try_from(wrap_with_options(&content, &options).len())
            .unwrap_or(u16::MAX)
            .max(1)
    }

    /// Render a single line with optional wrapping and search highlighting.
    /// `skip_rows` drops that many leading wrapped rows (the entry is clipped
    /// at the top of the viewport); it has no effect on a one-row entry.
    #[allow(clippy::too_many_arguments)]
    fn render_line(
        &self,
        text: &Text,
        line_idx: usize,
        x: u16,
        y: u16,
        width: u16,
        max_y: u16,
        frame: &mut Frame,
        is_selected: bool,
        skip_rows: u16,
    ) -> u16 {
        let apply_styling = frame.buffer.degradation.apply_styling();
        let effective_style = if !apply_styling {
            if is_selected {
                Style::new().reverse()
            } else {
                Style::default()
            }
        } else if is_selected {
            self.highlight_style.unwrap_or(self.style)
        } else {
            self.style
        };

        let line = text.lines().first();
        let content = text.to_plain_text();
        let content_width = display_width(&content);
        let hl_ranges = self.highlight_ranges_for_line(line_idx);

        // Handle wrapping
        match self.wrap_mode {
            LogWrapMode::NoWrap => {
                if y < max_y {
                    if let Some(ranges) = hl_ranges.filter(|r| !r.is_empty()) {
                        self.draw_highlighted_line(
                            &content,
                            ranges,
                            x,
                            y,
                            x.saturating_add(width),
                            frame,
                            effective_style,
                        );
                    } else {
                        self.draw_text_line(
                            line,
                            &content,
                            x,
                            y,
                            x.saturating_add(width),
                            frame,
                            effective_style,
                        );
                    }
                }
                1
            }
            LogWrapMode::CharWrap | LogWrapMode::WordWrap => {
                if content_width <= width as usize {
                    if y < max_y {
                        if let Some(ranges) = hl_ranges.filter(|r| !r.is_empty()) {
                            self.draw_highlighted_line(
                                &content,
                                ranges,
                                x,
                                y,
                                x.saturating_add(width),
                                frame,
                                effective_style,
                            );
                        } else {
                            self.draw_text_line(
                                line,
                                &content,
                                x,
                                y,
                                x.saturating_add(width),
                                frame,
                                effective_style,
                            );
                        }
                    }
                    1
                } else {
                    let options = WrapOptions::new(width as usize).mode(self.wrap_mode.into());
                    let max_x = x.saturating_add(width);
                    let mut lines_rendered = 0u16;

                    if let Some(ranges) = hl_ranges.filter(|r| !r.is_empty()) {
                        let wrapped = wrap_with_options(&content, &options);
                        let mut search_offset = 0usize;
                        let mut part_spans = Vec::with_capacity(wrapped.len());
                        for part in wrapped {
                            let part_start = content[search_offset..]
                                .find(part.as_str())
                                .map_or(search_offset, |rel| search_offset + rel);
                            let part_end = part_start + part.len();
                            search_offset = part_end;
                            part_spans.push((part, part_start, part_end));
                        }
                        for (i, (part, part_start, part_end)) in
                            part_spans.into_iter().skip(skip_rows as usize).enumerate()
                        {
                            let line_y = y.saturating_add(i as u16);
                            if line_y >= max_y {
                                break;
                            }
                            let local_ranges: Vec<(usize, usize)> = ranges
                                .iter()
                                .filter_map(|&(s, e)| {
                                    let clamped_s = s.max(part_start);
                                    let clamped_e = e.min(part_end);
                                    if clamped_s < clamped_e {
                                        Some((clamped_s - part_start, clamped_e - part_start))
                                    } else {
                                        None
                                    }
                                })
                                .collect();
                            if local_ranges.is_empty() {
                                draw_text_span(frame, x, line_y, &part, effective_style, max_x);
                            } else {
                                self.draw_highlighted_line(
                                    &part,
                                    &local_ranges,
                                    x,
                                    line_y,
                                    max_x,
                                    frame,
                                    effective_style,
                                );
                            }
                            lines_rendered += 1;
                        }
                    } else if let Some(styled_line) = line {
                        let wrapped_lines = styled_line.wrap(width as usize, self.wrap_mode.into());
                        for (i, wrapped_line) in wrapped_lines
                            .into_iter()
                            .skip(skip_rows as usize)
                            .enumerate()
                        {
                            let line_y = y.saturating_add(i as u16);
                            if line_y >= max_y {
                                break;
                            }
                            let fallback = wrapped_line.to_plain_text();
                            self.draw_text_line(
                                Some(&wrapped_line),
                                &fallback,
                                x,
                                line_y,
                                max_x,
                                frame,
                                effective_style,
                            );
                            lines_rendered += 1;
                        }
                    } else {
                        let wrapped = wrap_with_options(&content, &options);
                        for (i, part) in wrapped.into_iter().skip(skip_rows as usize).enumerate() {
                            let line_y = y.saturating_add(i as u16);
                            if line_y >= max_y {
                                break;
                            }
                            draw_text_span(frame, x, line_y, &part, effective_style, max_x);
                            lines_rendered += 1;
                        }
                    }

                    lines_rendered.max(1)
                }
            }
        }
    }

    /// Draw a line with search match highlights.
    #[allow(clippy::too_many_arguments)]
    fn draw_highlighted_line(
        &self,
        content: &str,
        ranges: &[(usize, usize)],
        x: u16,
        y: u16,
        max_x: u16,
        frame: &mut Frame,
        base_style: Style,
    ) {
        let hl_style = if frame.buffer.degradation.apply_styling() {
            self.search_highlight_style
                .unwrap_or_else(|| Style::new().bold().reverse())
        } else {
            Style::new().reverse()
        };
        let mut cursor_x = x;
        let mut pos = 0;

        for &(start, end) in ranges {
            let start = start.min(content.len());
            let end = end.min(content.len());
            if start > pos {
                // Draw non-highlighted segment
                cursor_x =
                    draw_text_span(frame, cursor_x, y, &content[pos..start], base_style, max_x);
            }
            if start < end {
                // Draw highlighted segment
                cursor_x =
                    draw_text_span(frame, cursor_x, y, &content[start..end], hl_style, max_x);
            }
            pos = end;
        }
        // Draw trailing non-highlighted text
        if pos < content.len() {
            draw_text_span(frame, cursor_x, y, &content[pos..], base_style, max_x);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_line(
        &self,
        line: Option<&ftui_text::Line>,
        fallback: &str,
        x: u16,
        y: u16,
        max_x: u16,
        frame: &mut Frame,
        base_style: Style,
    ) {
        if let Some(line) = line {
            let apply_styling = frame.buffer.degradation.apply_styling();
            let mut cursor_x = x;
            for span in line.spans() {
                if cursor_x >= max_x {
                    break;
                }
                let span_style = if apply_styling {
                    span.style
                        .map_or(base_style, |style| style.merge(&base_style))
                } else {
                    base_style
                };
                cursor_x = draw_text_span_with_link(
                    frame,
                    cursor_x,
                    y,
                    span.as_str(),
                    span_style,
                    max_x,
                    span.link.as_deref(),
                );
            }
        } else {
            draw_text_span(frame, x, y, fallback, base_style, max_x);
        }
    }

    fn scroll_to_match(&mut self, idx: usize) {
        if let Some(indices) = self.filtered_indices.as_ref() {
            let position = indices.partition_point(|&v| v < idx);
            self.filtered_scroll_offset = position.min(indices.len().saturating_sub(1));
        } else {
            self.virt.scroll_to(idx);
        }
    }

    fn is_filtered_at_bottom(&self, total: usize, visible_count: usize) -> bool {
        if visible_count == 0 {
            return false;
        }
        if total == 0 {
            return true;
        }
        self.filtered_scroll_offset >= total.saturating_sub(visible_count)
    }
}

struct LogLineRenderItem<'a> {
    viewer: &'a LogViewer,
    text: &'a Text,
    line_idx: usize,
    height: u16,
    is_selected: bool,
    initial_skip_rows: u16,
}

impl RenderItem for LogLineRenderItem<'_> {
    fn render(&self, area: Rect, frame: &mut Frame, _selected: bool, skip_rows: u16) {
        let total_skip = self.initial_skip_rows.saturating_add(skip_rows);
        let _ = self.viewer.render_line(
            self.text,
            self.line_idx,
            area.x,
            area.y,
            area.width,
            area.bottom(),
            frame,
            self.is_selected,
            total_skip,
        );
    }

    fn height(&self) -> u16 {
        self.height.max(1)
    }

    fn accessible_label(&self) -> Option<String> {
        let plain = self.text.to_plain_text();
        let trimmed = plain.trim();
        if trimmed.is_empty() {
            return Some(format!("Line {} (empty)", self.line_idx + 1));
        }
        let mut chars = trimmed.chars();
        let truncated: String = chars.by_ref().take(200).collect();
        if chars.next().is_some() {
            Some(format!("{truncated}..."))
        } else {
            Some(truncated)
        }
    }

    fn accessible_index(&self, _default_idx: usize) -> usize {
        self.line_idx
    }

    fn hit_data(&self, _default_idx: usize) -> u64 {
        self.line_idx as u64
    }

    fn is_accessible_selected(&self, _list_selected: bool) -> bool {
        self.is_selected
    }
}

impl StatefulWidget for LogViewer {
    type State = LogViewerState;

    fn render(&self, area: Rect, frame: &mut Frame, state: &mut Self::State) {
        if area.width == 0 || area.height == 0 {
            return;
        }

        let deg = frame.buffer.degradation;
        if !deg.render_content() {
            return;
        }
        let base_style = if deg.apply_styling() {
            self.style
        } else {
            Style::default()
        };

        self.last_wrap_width.set(area.width.max(1));
        clear_text_area(frame, area, base_style);
        if let Some(id) = self.hit_id {
            frame.register_hit(area, id, HitRegion::Content, u64::MAX);
        }

        // Keep Virtualized's visible_count in sync even in filtered mode.
        let _ = self.virt.visible_range(area.height);

        // Update state with current viewport info
        state.last_viewport_height = area.height;

        let total_lines = self.virt.len();
        if total_lines == 0 {
            if frame.a11y_enabled() {
                let bounds = area.intersection(&frame.buffer.current_scissor());
                if !bounds.is_empty() {
                    let node = ftui_a11y::node::A11yNodeInfo::new(
                        ftui_a11y::node::A11yNodeInfo::stable_id_for(
                            ftui_a11y::node::A11yRole::List,
                            area,
                        ),
                        ftui_a11y::node::A11yRole::List,
                        bounds,
                    )
                    .with_name("LogViewer")
                    .with_description("0 lines");
                    frame.push_a11y(node);
                }
            }
            state.last_visible_lines = 0;
            state.list_state.resize_heights(0);
            return;
        }

        // Use filtered indices if a filter is active
        let render_indices: Option<&[usize]> = self.filtered_indices.as_deref();
        let display_total = render_indices.map_or(total_lines, <[usize]>::len);
        state.list_state.resize_heights(display_total);

        // Calculate visible range using Virtualized's scroll state
        let visible_count = area.height as usize;

        // Determine which lines to show
        let (mut start_idx, mut end_idx, anchored_to_bottom) = if let Some(indices) = render_indices
        {
            // Filtered mode: show lines matching the filter
            let filtered_total = indices.len();
            if filtered_total == 0 {
                if frame.a11y_enabled() {
                    let bounds = area.intersection(&frame.buffer.current_scissor());
                    if !bounds.is_empty() {
                        let node = ftui_a11y::node::A11yNodeInfo::new(
                            ftui_a11y::node::A11yNodeInfo::stable_id_for(
                                ftui_a11y::node::A11yRole::List,
                                area,
                            ),
                            ftui_a11y::node::A11yRole::List,
                            bounds,
                        )
                        .with_name("LogViewer")
                        .with_description(format!("0 of {total_lines} lines (filtered)"));
                        frame.push_a11y(node);
                    }
                }
                state.last_visible_lines = 0;
                return;
            }
            // Clamp scroll to filtered set
            let max_offset = filtered_total.saturating_sub(visible_count);
            let offset = self.filtered_scroll_offset.min(max_offset);
            let start = offset;
            let end = (offset + visible_count).min(filtered_total);
            let is_bottom = offset >= max_offset;
            (start, end, is_bottom)
        } else {
            // Unfiltered mode: use Virtualized's range directly
            let range = self.virt.visible_range(area.height);
            (range.start, range.end, self.virt.follow_mode())
        };

        // The ranges above count one row per entry. With wrapping an entry can
        // take several rows, so a range picked that way from the bottom runs
        // out of rows before its newest entries - a followed log hid exactly
        // the lines being tailed (bd-mbsre). Following, measure from the
        // newest entry back until the viewport is full instead, clipping the
        // top of the oldest one if it overflows.
        let mut skip_first_rows = 0u16;
        if anchored_to_bottom && !matches!(self.wrap_mode, LogWrapMode::NoWrap) {
            let mut rows = 0u32;
            let mut start = display_total;
            while start > 0 && rows < u32::from(area.height) {
                start -= 1;
                let line_idx = render_indices.map_or(start, |indices| indices[start]);
                if let Some(text) = self.virt.get(line_idx) {
                    let h = self.wrapped_rows(text, line_idx, area.width);
                    state.list_state.measure(start, h);
                    rows += u32::from(h);
                }
            }
            start_idx = start;
            end_idx = display_total;
            skip_first_rows =
                u16::try_from(rows.saturating_sub(u32::from(area.height))).unwrap_or(u16::MAX);
        }

        let mut y = area.y;
        let mut lines_rendered = 0;
        let mut last_rendered_index = None;
        let mut window_items = Vec::with_capacity(end_idx.saturating_sub(start_idx));

        for display_idx in start_idx..end_idx {
            if y >= area.bottom() {
                break;
            }

            // Resolve to actual line index
            let line_idx = if let Some(indices) = render_indices {
                indices[display_idx]
            } else {
                display_idx
            };

            let Some(line) = self.virt.get(line_idx) else {
                continue;
            };

            let is_selected = state.selected_line == Some(line_idx);

            let skip_rows = if display_idx == start_idx {
                skip_first_rows
            } else {
                0
            };
            let raw_h = self.wrapped_rows(line, line_idx, area.width);
            state.list_state.measure(display_idx, raw_h);
            let lines_used = raw_h
                .saturating_sub(skip_rows)
                .max(1)
                .min(area.bottom().saturating_sub(y));

            window_items.push(LogLineRenderItem {
                viewer: self,
                text: line,
                line_idx,
                height: lines_used,
                is_selected,
                initial_skip_rows: skip_rows,
            });

            y = y.saturating_add(lines_used);
            lines_rendered += 1;
            last_rendered_index = Some(display_idx);
        }

        let a11y_desc = if let Some(indices) = render_indices {
            format!("{} of {total_lines} lines (filtered)", indices.len())
        } else {
            format!("{total_lines} lines")
        };

        if !window_items.is_empty() {
            let mut window_state = VirtualizedListState::variable(1);
            let mut list = VirtualizedList::new(&window_items)
                .variable_heights()
                .style(base_style)
                .show_scrollbar(false)
                .accessible_name("LogViewer")
                .accessible_description(a11y_desc);
            if let Some(id) = self.hit_id {
                list = list.hit_id(id);
            }
            list.render(area, frame, &mut window_state);
        } else if frame.a11y_enabled() {
            let bounds = area.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let node = ftui_a11y::node::A11yNodeInfo::new(
                    ftui_a11y::node::A11yNodeInfo::stable_id_for(
                        ftui_a11y::node::A11yRole::List,
                        area,
                    ),
                    ftui_a11y::node::A11yRole::List,
                    bounds,
                )
                .with_name("LogViewer")
                .with_description(a11y_desc);
                frame.push_a11y(node);
            }
        }

        state.last_visible_lines = lines_rendered;

        // Correct visible count in Virtualized based on actual wrapped rendering
        self.virt.set_visible_count(lines_rendered);

        // Determine if we are truly at the bottom (rendered the last item)
        let at_bottom = if let Some(indices) = render_indices {
            if let Some(last) = last_rendered_index {
                last >= indices.len().saturating_sub(1)
            } else {
                false
            }
        } else if let Some(last) = last_rendered_index {
            last >= total_lines.saturating_sub(1)
        } else {
            false
        };

        let rtl = frame.text_direction.is_rtl();
        let ind_style = if deg.apply_styling() {
            Style::new().bold()
        } else {
            Style::default()
        };

        // Render scroll indicator if not at bottom
        let mut bottom_ind_len = 0u16;
        if !at_bottom && area.width >= 4 {
            let rendered_end = last_rendered_index.map_or(start_idx, |last| last + 1);
            let lines_below = if let Some(indices) = render_indices {
                indices.len().saturating_sub(rendered_end)
            } else {
                total_lines.saturating_sub(rendered_end)
            };
            let indicator = format!(" {} ", lines_below);
            let indicator_len = display_width(&indicator) as u16;
            if indicator_len < area.width {
                bottom_ind_len = indicator_len;
                let indicator_x = if rtl {
                    area.x
                } else {
                    area.right().saturating_sub(indicator_len)
                };
                let indicator_y = area.bottom().saturating_sub(1);
                draw_text_span(
                    frame,
                    indicator_x,
                    indicator_y,
                    &indicator,
                    ind_style,
                    indicator_x.saturating_add(indicator_len).min(area.right()),
                );
                if let Some(id) = self.hit_id {
                    frame.register_hit(
                        Rect::new(indicator_x, indicator_y, indicator_len, 1),
                        id,
                        LOG_VIEWER_HIT_BOTTOM,
                        0,
                    );
                }
            }
        }

        // Render search indicator if active and it does not collide with the jump indicator.
        if let Some((current, total)) = self.search_info()
            && area.width >= 10
        {
            let search_indicator = format!(" {}/{} ", current, total);
            let ind_len = display_width(&search_indicator) as u16;
            if ind_len < area.width && ind_len.saturating_add(bottom_ind_len) <= area.width {
                let ind_x = if rtl {
                    area.right().saturating_sub(ind_len)
                } else {
                    area.x
                };
                let ind_y = area.bottom().saturating_sub(1);
                draw_text_span(
                    frame,
                    ind_x,
                    ind_y,
                    &search_indicator,
                    ind_style,
                    ind_x.saturating_add(ind_len).min(area.right()),
                );
            }
        }
    }
}

/// Find match ranges using allocation-free case-insensitive search.
fn search_ascii_case_insensitive_ranges(haystack: &str, needle_lower: &str) -> Vec<(usize, usize)> {
    let mut results = Vec::new();
    if needle_lower.is_empty() {
        return results;
    }

    if !haystack.is_ascii() || !needle_lower.is_ascii() {
        return search_ascii_case_insensitive(haystack, needle_lower)
            .into_iter()
            .map(|r| (r.range.start, r.range.end))
            .collect();
    }

    let haystack_bytes = haystack.as_bytes();
    let needle_bytes = needle_lower.as_bytes();
    let needle_len = needle_bytes.len();

    if needle_len > haystack_bytes.len() {
        return results;
    }

    const MAX_WORK: usize = 4096;
    if haystack_bytes.len().saturating_mul(needle_len) > MAX_WORK {
        return search_ascii_case_insensitive(haystack, needle_lower)
            .into_iter()
            .map(|r| (r.range.start, r.range.end))
            .collect();
    }

    let mut i = 0;
    while i <= haystack_bytes.len() - needle_len {
        let mut match_found = true;
        for j in 0..needle_len {
            if haystack_bytes[i + j].to_ascii_lowercase() != needle_bytes[j] {
                match_found = false;
                break;
            }
        }
        if match_found {
            results.push((i, i + needle_len));
            i += needle_len;
        } else {
            i += 1;
        }
    }
    results
}

/// Find match byte ranges within a single line using the given config.
fn find_match_ranges(
    plain: &str,
    query: &str,
    query_lower: Option<&str>,
    config: &SearchConfig,
    #[cfg(feature = "regex-search")] compiled_regex: Option<&regex::Regex>,
) -> Vec<(usize, usize)> {
    match config.mode {
        SearchMode::Literal => {
            if !plain.is_ascii() || !query.is_ascii() {
                if config.case_sensitive {
                    search_normalized(plain, query, NormForm::Nfc)
                        .into_iter()
                        .map(|r| (r.range.start, r.range.end))
                        .collect()
                } else {
                    search_with_policy(plain, query, &SearchPolicy::STANDARD)
                        .into_iter()
                        .map(|r| (r.range.start, r.range.end))
                        .collect()
                }
            } else if config.case_sensitive {
                search_exact(plain, query)
                    .into_iter()
                    .map(|r| (r.range.start, r.range.end))
                    .collect()
            } else if let Some(lower) = query_lower {
                search_ascii_case_insensitive_ranges(plain, lower)
            } else {
                search_ascii_case_insensitive(plain, query)
                    .into_iter()
                    .map(|r| (r.range.start, r.range.end))
                    .collect()
            }
        }
        SearchMode::Regex => {
            #[cfg(feature = "regex-search")]
            {
                if let Some(re) = compiled_regex {
                    re.find_iter(plain).map(|m| (m.start(), m.end())).collect()
                } else {
                    Vec::new()
                }
            }
            #[cfg(not(feature = "regex-search"))]
            {
                // Without the feature, regex mode is a no-op.
                Vec::new()
            }
        }
    }
}

/// Compile a regex from the query, respecting case sensitivity.
#[cfg(feature = "regex-search")]
fn compile_regex(query: &str, config: &SearchConfig) -> Option<regex::Regex> {
    let pattern = if config.case_sensitive {
        query.to_string()
    } else {
        format!("(?i){}", query)
    };
    regex::Regex::new(&pattern).ok()
}

/// Expand match indices by ±N context lines, dedup and sort.
fn expand_context(matches: &[usize], context_lines: usize, total_lines: usize) -> Vec<usize> {
    let mut expanded = Vec::new();
    for &idx in matches {
        let start = idx.saturating_sub(context_lines);
        let end = idx
            .saturating_add(context_lines)
            .saturating_add(1)
            .min(total_lines);
        for i in start..end {
            expanded.push(i);
        }
    }
    expanded.sort_unstable();
    expanded.dedup();
    expanded
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::cell::StyleFlags as RenderStyleFlags;
    use ftui_render::grapheme_pool::GraphemePool;
    use ftui_style::StyleFlags as TextStyleFlags;

    fn line_text(frame: &Frame, y: u16, width: u16) -> String {
        let mut out = String::with_capacity(width as usize);
        for x in 0..width {
            let ch = frame
                .buffer
                .get(x, y)
                .and_then(|cell| cell.content.as_char())
                .unwrap_or(' ');
            out.push(ch);
        }
        out
    }

    // --- Wrapped entries and follow mode (bd-mbsre) ---

    fn render_rows(
        log: &LogViewer,
        state: &mut LogViewerState,
        w: u16,
        h: u16,
        frames: usize,
    ) -> Vec<String> {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(w, h, &mut pool);
        for _ in 0..frames {
            log.render(Rect::new(0, 0, w, h), &mut frame, state);
        }
        (0..h).map(|y| line_text(&frame, y, w)).collect()
    }

    #[test]
    fn wrapped_follow_mode_shows_the_newest_entry() {
        // Each entry is 18 cells, two rows at width 12, so a 4-row viewport
        // holds two entries. Following, those must be the newest two.
        let mut log = LogViewer::new(100).wrap_mode(LogWrapMode::CharWrap);
        for i in 0..5 {
            log.push(format!("entry-{i}-xxxxxxxx"));
        }
        let mut state = LogViewerState::default();
        for frames in [1, 3] {
            let rows = render_rows(&log, &mut state, 12, 4, frames);
            assert!(
                rows.iter().any(|r| r.contains("entry-4")),
                "{frames} frame(s): {rows:?}"
            );
            assert!(rows[0].contains("entry-3"), "{frames} frame(s): {rows:?}");
        }
    }

    #[test]
    fn wrapped_entry_taller_than_the_viewport_shows_its_last_rows_when_following() {
        // 40 cells at width 10 is four rows; a 3-row viewport shows rows 2-4.
        let mut log = LogViewer::new(10).wrap_mode(LogWrapMode::CharWrap);
        log.push("short");
        log.push("aaaaaaaaaabbbbbbbbbbccccccccccdddddddddd");
        let mut state = LogViewerState::default();
        let rows = render_rows(&log, &mut state, 10, 3, 2);
        assert_eq!(rows, ["bbbbbbbbbb", "cccccccccc", "dddddddddd"]);
    }

    #[test]
    fn wrapped_view_scrolled_to_the_top_stays_top_anchored() {
        let mut log = LogViewer::new(100).wrap_mode(LogWrapMode::CharWrap);
        for i in 0..5 {
            log.push(format!("entry-{i}-xxxxxxxx"));
        }
        log.scroll_to_top();
        let mut state = LogViewerState::default();
        let rows = render_rows(&log, &mut state, 12, 4, 2);
        assert!(rows[0].starts_with("entry-0"), "{rows:?}");
    }

    #[test]
    fn wrapped_filtered_view_at_the_bottom_shows_the_newest_match() {
        let mut log = LogViewer::new(100).wrap_mode(LogWrapMode::CharWrap);
        for i in 0..6 {
            log.push(format!(
                "{}-{i}-xxxxxxxxxx",
                if i % 2 == 0 { "keep" } else { "drop" }
            ));
        }
        log.set_filter(Some("keep"));
        let mut state = LogViewerState::default();
        let rows = render_rows(&log, &mut state, 10, 4, 2);
        assert!(rows.iter().any(|r| r.contains("keep-4")), "{rows:?}");
    }

    #[test]
    fn wrapped_short_log_is_drawn_from_the_top() {
        // Room to spare: entries start at row 0, nothing is clipped.
        let mut log = LogViewer::new(10).wrap_mode(LogWrapMode::CharWrap);
        log.push("one");
        log.push("two");
        let mut state = LogViewerState::default();
        let rows = render_rows(&log, &mut state, 10, 5, 1);
        assert!(
            rows[0].starts_with("one") && rows[1].starts_with("two"),
            "{rows:?}"
        );
    }

    #[test]
    fn test_push_appends_to_end() {
        let mut log = LogViewer::new(100);
        log.push("line 1");
        log.push("line 2");
        assert_eq!(log.line_count(), 2);
    }

    #[test]
    fn test_circular_buffer_eviction() {
        let mut log = LogViewer::new(3);
        log.push("line 1");
        log.push("line 2");
        log.push("line 3");
        log.push("line 4"); // Should evict "line 1"
        assert_eq!(log.line_count(), 3);
    }

    #[test]
    fn test_auto_scroll_stays_at_bottom() {
        let mut log = LogViewer::new(100);
        log.push("line 1");
        assert!(log.is_at_bottom());
        log.push("line 2");
        assert!(log.is_at_bottom());
    }

    #[test]
    fn test_manual_scroll_disables_auto_scroll() {
        let mut log = LogViewer::new(100);
        log.virt.set_visible_count(10);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }
        log.scroll_up(10);
        assert!(!log.auto_scroll_enabled());
        log.push("new line");
        assert!(!log.auto_scroll_enabled()); // Still scrolled up
    }

    #[test]
    fn test_scroll_to_bottom_reengages_auto_scroll() {
        let mut log = LogViewer::new(100);
        log.virt.set_visible_count(10);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }
        log.scroll_up(10);
        log.scroll_to_bottom();
        assert!(log.is_at_bottom());
        assert!(log.auto_scroll_enabled());
    }

    #[test]
    fn test_scroll_down_reengages_at_bottom() {
        let mut log = LogViewer::new(100);
        log.virt.set_visible_count(10);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }
        log.scroll_up(5);
        assert!(!log.auto_scroll_enabled());

        log.scroll_down(5);
        if log.is_at_bottom() {
            assert!(log.auto_scroll_enabled());
        }
    }

    #[test]
    fn test_scroll_to_top() {
        let mut log = LogViewer::new(100);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }
        log.scroll_to_top();
        assert!(!log.auto_scroll_enabled());
    }

    #[test]
    fn test_page_up_down() {
        let mut log = LogViewer::new(100);
        log.virt.set_visible_count(10);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }

        let state = LogViewerState {
            last_viewport_height: 10,
            ..Default::default()
        };

        assert!(log.is_at_bottom());

        log.page_up(&state);
        assert!(!log.is_at_bottom());

        log.page_down(&state);
        // After paging down from near-bottom, should be closer to bottom
    }

    #[test]
    fn test_clear() {
        let mut log = LogViewer::new(100);
        log.push("line 1");
        log.push("line 2");
        log.clear();
        assert_eq!(log.line_count(), 0);
    }

    #[test]
    fn test_push_many() {
        let mut log = LogViewer::new(100);
        log.push_many(["line 1", "line 2", "line 3"]);
        assert_eq!(log.line_count(), 3);
    }

    #[test]
    fn test_render_empty() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        let log = LogViewer::new(100);
        let mut state = LogViewerState::default();

        log.render(Rect::new(0, 0, 80, 24), &mut frame, &mut state);

        assert_eq!(state.last_visible_lines, 0);
    }

    #[test]
    fn test_render_empty_clears_stale_content() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 3, &mut pool);
        let mut log = LogViewer::new(100);
        let mut state = LogViewerState::default();
        let area = Rect::new(0, 0, 20, 3);

        log.push("first line");
        log.push("second line");
        log.render(area, &mut frame, &mut state);

        log.clear();
        log.render(area, &mut frame, &mut state);

        assert_eq!(state.last_visible_lines, 0);
        assert_eq!(line_text(&frame, 0, 20), " ".repeat(20));
        assert_eq!(line_text(&frame, 1, 20), " ".repeat(20));
        assert_eq!(line_text(&frame, 2, 20), " ".repeat(20));
    }

    #[test]
    fn test_render_some_lines() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 10, &mut pool);
        let mut log = LogViewer::new(100);

        for i in 0..5 {
            log.push(format!("Line {}", i));
        }

        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 80, 10), &mut frame, &mut state);

        assert_eq!(state.last_viewport_height, 10);
        assert_eq!(state.last_visible_lines, 5);
    }

    #[test]
    fn test_toggle_follow() {
        let mut log = LogViewer::new(100);
        assert!(log.auto_scroll_enabled());
        log.toggle_follow();
        assert!(!log.auto_scroll_enabled());
        log.toggle_follow();
        assert!(log.auto_scroll_enabled());
    }

    #[test]
    fn test_filter_shows_matching_lines() {
        let mut log = LogViewer::new(100);
        log.push("INFO: starting");
        log.push("ERROR: something failed");
        log.push("INFO: processing");
        log.push("ERROR: another failure");
        log.push("INFO: done");

        log.set_filter(Some("ERROR"));
        assert_eq!(log.filtered_indices.as_ref().unwrap().len(), 2);

        // Clear filter
        log.set_filter(None);
        assert!(log.filtered_indices.is_none());
    }

    #[test]
    fn test_render_filter_no_matches_clears_stale_content() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 3, &mut pool);
        let mut log = LogViewer::new(100);
        let mut state = LogViewerState::default();
        let area = Rect::new(0, 0, 20, 3);

        log.push("INFO: starting");
        log.push("ERROR: something failed");
        log.render(area, &mut frame, &mut state);

        log.set_filter(Some("MISSING"));
        log.render(area, &mut frame, &mut state);

        assert_eq!(state.last_visible_lines, 0);
        assert_eq!(line_text(&frame, 0, 20), " ".repeat(20));
        assert_eq!(line_text(&frame, 1, 20), " ".repeat(20));
        assert_eq!(line_text(&frame, 2, 20), " ".repeat(20));
    }

    #[test]
    fn test_search_finds_matches() {
        let mut log = LogViewer::new(100);
        log.push("hello world");
        log.push("goodbye world");
        log.push("hello again");

        let count = log.search("hello");
        assert_eq!(count, 2);
        assert_eq!(log.search_info(), Some((1, 2)));
    }

    #[test]
    fn test_search_respects_filter() {
        let mut log = LogViewer::new(100);
        log.push("INFO: ok");
        log.push("ERROR: first");
        log.push("WARN: mid");
        log.push("ERROR: second");

        log.set_filter(Some("ERROR"));
        assert_eq!(log.search("WARN"), 0);
        assert_eq!(log.search("ERROR"), 2);
    }

    #[test]
    fn test_filter_clears_search() {
        let mut log = LogViewer::new(100);
        log.push("alpha");
        log.search("alpha");
        assert!(log.search_info().is_some());

        log.set_filter(Some("alpha"));
        assert!(log.search_info().is_none());
    }

    #[test]
    fn test_search_sets_filtered_scroll_offset() {
        let mut log = LogViewer::new(100);
        log.push("match one");
        log.push("line two");
        log.push("match three");
        log.push("match four");

        log.set_filter(Some("match"));
        log.search("match");

        assert_eq!(log.filtered_scroll_offset, 0);
        log.next_match();
        assert_eq!(log.filtered_scroll_offset, 1);
    }

    #[test]
    fn test_search_next_prev() {
        let mut log = LogViewer::new(100);
        log.push("match A");
        log.push("nothing here");
        log.push("match B");
        log.push("match C");

        log.search("match");
        assert_eq!(log.search_info(), Some((1, 3)));

        log.next_match();
        assert_eq!(log.search_info(), Some((2, 3)));

        log.next_match();
        assert_eq!(log.search_info(), Some((3, 3)));

        log.next_match(); // wraps around
        assert_eq!(log.search_info(), Some((1, 3)));

        log.prev_match(); // wraps back
        assert_eq!(log.search_info(), Some((3, 3)));
    }

    #[test]
    fn test_clear_search() {
        let mut log = LogViewer::new(100);
        log.push("hello");
        log.search("hello");
        assert!(log.search_info().is_some());

        log.clear_search();
        assert!(log.search_info().is_none());
    }

    #[test]
    fn test_filter_with_push() {
        let mut log = LogViewer::new(100);
        log.set_filter(Some("ERROR"));
        log.push("INFO: ok");
        log.push("ERROR: bad");
        log.push("INFO: fine");

        assert_eq!(log.filtered_indices.as_ref().unwrap().len(), 1);
        assert_eq!(log.filtered_indices.as_ref().unwrap()[0], 1);
    }

    #[test]
    fn test_eviction_adjusts_filter_indices() {
        let mut log = LogViewer::new(3);
        log.set_filter(Some("x"));
        log.push("x1");
        log.push("y2");
        log.push("x3");
        // At capacity: indices [0, 2]
        assert_eq!(log.filtered_indices.as_ref().unwrap(), &[0, 2]);

        log.push("y4"); // evicts "x1", indices should adjust
        // After eviction of 1 item: "x3" was at 2, now at 1
        assert_eq!(log.filtered_indices.as_ref().unwrap(), &[1]);
    }

    #[test]
    fn test_filter_scroll_offset_tracks_unfiltered_position() {
        let mut log = LogViewer::new(100);
        for i in 0..20 {
            if i == 2 || i == 10 || i == 15 {
                log.push(format!("match {}", i));
            } else {
                log.push(format!("line {}", i));
            }
        }

        log.virt.scroll_to(12);
        log.set_filter(Some("match"));

        // Matches before index 12 are at 2 and 10 -> offset should be 2.
        assert_eq!(log.filtered_scroll_offset, 2);
    }

    #[test]
    fn test_filtered_scroll_down_moves_within_filtered_list() {
        let mut log = LogViewer::new(100);
        log.push("match one");
        log.push("line two");
        log.push("match three");
        log.push("line four");
        log.push("match five");

        log.set_filter(Some("match"));
        log.scroll_to_top();
        log.scroll_down(1);

        assert_eq!(log.filtered_scroll_offset, 1);
    }

    // -----------------------------------------------------------------------
    // Incremental filter/search tests (bd-1b5h.11)
    // -----------------------------------------------------------------------

    #[test]
    fn test_incremental_filter_on_push_tracks_stats() {
        let mut log = LogViewer::new(100);
        log.set_filter(Some("ERROR"));
        // set_filter triggers one full rescan (on empty log).
        assert_eq!(log.filter_stats().full_rescans, 1);

        log.push("INFO: ok");
        log.push("ERROR: bad");
        log.push("INFO: fine");
        log.push("ERROR: worse");

        // 4 lines pushed with filter active → 4 incremental checks.
        assert_eq!(log.filter_stats().incremental_checks, 4);
        // 2 matched.
        assert_eq!(log.filter_stats().incremental_matches, 2);
        // No additional full rescans.
        assert_eq!(log.filter_stats().full_rescans, 1);
    }

    #[test]
    fn test_incremental_search_on_push() {
        let mut log = LogViewer::new(100);
        log.push("hello world");
        log.push("goodbye world");

        // Full search scan.
        let count = log.search("hello");
        assert_eq!(count, 1);
        assert_eq!(log.filter_stats().full_rescans, 1);

        // Push new lines while search is active → incremental search update.
        log.push("hello again");
        log.push("nothing here");

        // Search matches should include the new "hello again" line.
        assert_eq!(log.search_info(), Some((1, 2)));
        assert_eq!(log.filter_stats().incremental_search_matches, 1);
    }

    #[test]
    fn test_incremental_search_respects_active_filter() {
        let mut log = LogViewer::new(100);
        log.push("ERROR: hello");
        log.push("INFO: hello");

        log.set_filter(Some("ERROR"));
        let count = log.search("hello");
        assert_eq!(count, 1); // Only ERROR line passes filter.

        // Push new lines: only those passing filter should be search-matched.
        log.push("ERROR: hello again");
        log.push("INFO: hello again"); // Doesn't pass filter.

        assert_eq!(log.search_info(), Some((1, 2))); // Original + new ERROR.
        assert_eq!(log.filter_stats().incremental_search_matches, 1);
    }

    #[test]
    fn test_incremental_search_without_filter() {
        let mut log = LogViewer::new(100);
        log.push("first");
        log.search("match");
        assert_eq!(log.search_info(), None); // No matches.

        // Push matching line without any filter active.
        log.push("match found");
        assert_eq!(log.search_info(), Some((1, 1)));
        assert_eq!(log.filter_stats().incremental_search_matches, 1);
    }

    #[test]
    fn test_filter_stats_reset_on_clear() {
        let mut log = LogViewer::new(100);
        log.set_filter(Some("x"));
        log.push("x1");
        log.push("y2");

        assert!(log.filter_stats().incremental_checks > 0);
        log.clear();
        assert_eq!(log.filter_stats().incremental_checks, 0);
        assert_eq!(log.filter_stats().full_rescans, 0);
    }

    #[test]
    fn test_filter_stats_full_rescan_on_filter_change() {
        let mut log = LogViewer::new(100);
        for i in 0..100 {
            log.push(format!("line {}", i));
        }

        log.set_filter(Some("line 5"));
        assert_eq!(log.filter_stats().full_rescans, 1);
        assert_eq!(log.filter_stats().full_rescan_lines, 100);

        log.set_filter(Some("line 9"));
        assert_eq!(log.filter_stats().full_rescans, 2);
        assert_eq!(log.filter_stats().full_rescan_lines, 200);
    }

    #[test]
    fn test_filter_stats_manual_reset() {
        let mut log = LogViewer::new(100);
        log.set_filter(Some("x"));
        log.push("x1");
        assert!(log.filter_stats().incremental_checks > 0);

        log.filter_stats_mut().reset();
        assert_eq!(log.filter_stats().incremental_checks, 0);

        // Subsequent pushes still tracked after reset.
        log.push("x2");
        assert_eq!(log.filter_stats().incremental_checks, 1);
    }

    #[test]
    fn test_incremental_eviction_adjusts_search_matches() {
        let mut log = LogViewer::new(3);
        log.push("match A");
        log.push("no");
        log.push("match B");
        log.search("match");
        assert_eq!(log.search_info(), Some((1, 2)));

        // Push beyond capacity: evicts "match A".
        log.push("match C"); // Incremental search match.

        // "match A" evicted. "match B" index adjusted. "match C" added.
        let search = log.search.as_ref().unwrap();
        assert_eq!(search.matches.len(), 2);
        // All search match indices should be valid (< log.line_count()).
        for &idx in &search.matches {
            assert!(idx < log.line_count(), "Search index {} out of range", idx);
        }
    }

    #[test]
    fn test_no_stats_when_no_filter_or_search() {
        let mut log = LogViewer::new(100);
        log.push("line 1");
        log.push("line 2");

        assert_eq!(log.filter_stats().incremental_checks, 0);
        assert_eq!(log.filter_stats().full_rescans, 0);
        assert_eq!(log.filter_stats().incremental_search_matches, 0);
    }

    #[test]
    fn test_search_full_rescan_counts_lines() {
        let mut log = LogViewer::new(100);
        for i in 0..50 {
            log.push(format!("line {}", i));
        }

        log.search("line 1");
        assert_eq!(log.filter_stats().full_rescans, 1);
        assert_eq!(log.filter_stats().full_rescan_lines, 50);
    }

    #[test]
    fn test_search_full_rescan_on_filtered_counts_filtered_lines() {
        let mut log = LogViewer::new(100);
        for i in 0..50 {
            if i % 2 == 0 {
                log.push(format!("even {}", i));
            } else {
                log.push(format!("odd {}", i));
            }
        }

        log.set_filter(Some("even"));
        let initial_rescans = log.filter_stats().full_rescans;
        let initial_lines = log.filter_stats().full_rescan_lines;

        log.search("even 4");
        assert_eq!(log.filter_stats().full_rescans, initial_rescans + 1);
        // Search scanned only filtered lines (25 even lines).
        assert_eq!(log.filter_stats().full_rescan_lines, initial_lines + 25);
    }

    // -----------------------------------------------------------------------
    // Enhanced search tests (bd-1b5h.2)
    // -----------------------------------------------------------------------

    #[test]
    fn test_search_literal_case_sensitive() {
        let mut log = LogViewer::new(100);
        log.push("Hello World");
        log.push("hello world");
        log.push("HELLO WORLD");

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: true,
            context_lines: 0,
        };
        let count = log.search_with_config("Hello", config);
        assert_eq!(count, 1);
        assert_eq!(log.search_info(), Some((1, 1)));
    }

    #[test]
    fn test_search_literal_case_insensitive() {
        let mut log = LogViewer::new(100);
        log.push("Hello World");
        log.push("hello world");
        log.push("HELLO WORLD");
        log.push("no match here");

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        let count = log.search_with_config("hello", config);
        assert_eq!(count, 3);
    }

    #[test]
    fn test_search_ascii_case_insensitive_fast_path_ranges() {
        let mut log = LogViewer::new(100);
        log.push("Alpha beta ALPHA beta alpha");

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        let count = log.search_with_config("alpha", config);
        assert_eq!(count, 1);

        let ranges = log.highlight_ranges_for_line(0).expect("match ranges");
        assert_eq!(ranges, &[(0, 5), (11, 16), (22, 27)]);
    }

    #[test]
    fn test_search_unicode_fallback_ranges() {
        let mut log = LogViewer::new(100);
        let line = "café résumé café";
        log.push(line);

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        let count = log.search_with_config("café", config);
        assert_eq!(count, 1);

        let expected: Vec<(usize, usize)> = search_exact(line, "café")
            .into_iter()
            .map(|r| (r.range.start, r.range.end))
            .collect();
        let ranges = log.highlight_ranges_for_line(0).expect("match ranges");
        assert_eq!(ranges, expected.as_slice());
    }

    #[test]
    fn test_search_highlight_ranges_stable_after_push() {
        let mut log = LogViewer::new(100);
        log.push("Alpha beta ALPHA beta alpha");

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        log.search_with_config("alpha", config);
        let before = log
            .highlight_ranges_for_line(0)
            .expect("match ranges")
            .to_vec();

        log.push("no match here");
        let after = log
            .highlight_ranges_for_line(0)
            .expect("match ranges")
            .to_vec();

        assert_eq!(before, after);
    }

    #[cfg(feature = "regex-search")]
    #[test]
    fn test_search_regex_basic() {
        let mut log = LogViewer::new(100);
        log.push("error: code 42");
        log.push("error: code 99");
        log.push("info: all good");
        log.push("error: code 7");

        let config = SearchConfig {
            mode: SearchMode::Regex,
            case_sensitive: true,
            context_lines: 0,
        };
        let count = log.search_with_config(r"error: code \d+", config);
        assert_eq!(count, 3);
    }

    #[cfg(feature = "regex-search")]
    #[test]
    fn test_search_regex_invalid_pattern() {
        let mut log = LogViewer::new(100);
        log.push("something");

        let config = SearchConfig {
            mode: SearchMode::Regex,
            case_sensitive: true,
            context_lines: 0,
        };
        // Invalid regex (unmatched paren)
        let count = log.search_with_config(r"(unclosed", config);
        assert_eq!(count, 0);
        assert!(log.search_info().is_none());
    }

    #[test]
    fn test_search_highlight_ranges() {
        let mut log = LogViewer::new(100);
        log.push("foo bar foo baz foo");

        let count = log.search("foo");
        assert_eq!(count, 1);

        let ranges = log.highlight_ranges_for_line(0);
        assert!(ranges.is_some());
        let ranges = ranges.unwrap();
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0], (0, 3));
        assert_eq!(ranges[1], (8, 11));
        assert_eq!(ranges[2], (16, 19));
    }

    #[test]
    fn test_search_context_lines() {
        let mut log = LogViewer::new(100);
        for i in 0..10 {
            log.push(format!("line {}", i));
        }

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: true,
            context_lines: 1,
        };
        // "line 5" is at index 5
        let count = log.search_with_config("line 5", config);
        assert_eq!(count, 1);

        let ctx = log.context_line_indices();
        assert!(ctx.is_some());
        let ctx = ctx.unwrap();
        // Should include lines 4, 5, 6
        assert!(ctx.contains(&4));
        assert!(ctx.contains(&5));
        assert!(ctx.contains(&6));
        assert!(!ctx.contains(&3));
        assert!(!ctx.contains(&7));
    }

    #[test]
    fn test_search_incremental_with_config() {
        let mut log = LogViewer::new(100);
        log.push("Hello World");

        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        let count = log.search_with_config("hello", config);
        assert_eq!(count, 1);

        // Push new line that matches case-insensitively
        log.push("HELLO again");
        assert_eq!(log.search_info(), Some((1, 2)));

        // Push line that doesn't match
        log.push("goodbye");
        assert_eq!(log.search_info(), Some((1, 2)));
    }

    #[test]
    fn test_search_mode_switch() {
        let mut log = LogViewer::new(100);
        log.push("error 42");
        log.push("error 99");
        log.push("info ok");

        // First search: literal
        let count = log.search("error");
        assert_eq!(count, 2);

        // Switch to case-insensitive
        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: false,
            context_lines: 0,
        };
        let count = log.search_with_config("ERROR", config);
        assert_eq!(count, 2);

        // Switch back to case-sensitive — "ERROR" shouldn't match "error"
        let config = SearchConfig {
            mode: SearchMode::Literal,
            case_sensitive: true,
            context_lines: 0,
        };
        let count = log.search_with_config("ERROR", config);
        assert_eq!(count, 0);
    }

    #[test]
    fn test_search_empty_query() {
        let mut log = LogViewer::new(100);
        log.push("something");

        let count = log.search("");
        assert_eq!(count, 0);
        assert!(log.search_info().is_none());

        let config = SearchConfig::default();
        let count = log.search_with_config("", config);
        assert_eq!(count, 0);
        assert!(log.search_info().is_none());
    }

    #[test]
    fn test_highlight_ranges_within_bounds() {
        let mut log = LogViewer::new(100);
        let lines = [
            "short",
            "hello world hello",
            "café résumé café",
            "🌍 emoji 🌍",
            "",
        ];
        for line in &lines {
            log.push(*line);
        }

        log.search("hello");

        // Check all highlight ranges are valid byte ranges
        for match_idx in 0..log.line_count() {
            if let Some(ranges) = log.highlight_ranges_for_line(match_idx)
                && let Some(item) = log.virt.get(match_idx)
            {
                let plain = item.to_plain_text();
                for &(start, end) in ranges {
                    assert!(
                        start <= end,
                        "Invalid range: start={} > end={} on line {}",
                        start,
                        end,
                        match_idx
                    );
                    assert!(
                        end <= plain.len(),
                        "Out of bounds: end={} > len={} on line {}",
                        end,
                        plain.len(),
                        match_idx
                    );
                }
            }
        }
    }

    #[test]
    fn test_search_match_rate_hint() {
        let mut log = LogViewer::new(100);
        log.set_filter(Some("x"));
        log.push("x match");
        log.search("match");
        log.push("x match again");
        log.push("x no");

        // 3 incremental checks, 1 search match
        let rate = log.search_match_rate_hint();
        assert!(rate > 0.0);
        assert!(rate <= 1.0);
    }

    #[test]
    fn test_large_scrollback_eviction_and_scroll_bounds() {
        let mut log = LogViewer::new(1_000);
        log.virt.set_visible_count(25);

        for i in 0..5_000 {
            log.push(format!("line {}", i));
        }

        assert_eq!(log.line_count(), 1_000);

        let first = log.virt.get(0).expect("first line");
        assert_eq!(first.lines()[0].to_plain_text(), "line 4000");

        let last = log
            .virt
            .get(log.line_count().saturating_sub(1))
            .expect("last line");
        assert_eq!(last.lines()[0].to_plain_text(), "line 4999");

        log.scroll_to_top();
        assert!(!log.auto_scroll_enabled());

        log.scroll_down(10_000);
        assert!(log.is_at_bottom());
        assert!(log.auto_scroll_enabled());

        let max_offset = log.line_count().saturating_sub(log.virt.visible_count());
        assert!(log.virt.scroll_offset() <= max_offset);
    }

    #[test]
    fn test_large_scrollback_render_top_and_bottom_lines() {
        let mut log = LogViewer::new(1_000);
        log.virt.set_visible_count(3);
        for i in 0..5_000 {
            log.push(format!("line {}", i));
        }

        let mut pool = GraphemePool::new();
        let mut state = LogViewerState::default();

        log.scroll_to_top();
        let mut frame = Frame::new(20, 3, &mut pool);
        log.render(Rect::new(0, 0, 20, 3), &mut frame, &mut state);
        let top_line = line_text(&frame, 0, 20);
        assert!(
            top_line.trim_end().starts_with("line 4000"),
            "expected top line to start with line 4000, got: {top_line:?}"
        );

        log.scroll_to_bottom();
        let mut frame = Frame::new(20, 3, &mut pool);
        log.render(Rect::new(0, 0, 20, 3), &mut frame, &mut state);
        let bottom_line = line_text(&frame, 2, 20);
        assert!(
            bottom_line.trim_end().starts_with("line 4999"),
            "expected bottom line to start with line 4999, got: {bottom_line:?}"
        );
    }

    #[test]
    fn test_filtered_autoscroll_respects_manual_position() {
        let mut log = LogViewer::new(200);
        log.virt.set_visible_count(2);

        log.push("match 1");
        log.push("skip");
        log.push("match 2");
        log.push("match 3");
        log.push("skip again");
        log.push("match 4");
        log.push("match 5");

        log.set_filter(Some("match"));
        assert!(log.is_at_bottom());

        log.scroll_up(2);
        let offset_before = log.filtered_scroll_offset;
        assert!(!log.is_at_bottom());

        log.push("match 6");
        assert_eq!(log.filtered_scroll_offset, offset_before);

        log.scroll_to_bottom();
        let offset_at_bottom = log.filtered_scroll_offset;
        log.push("match 7");
        assert!(log.filtered_scroll_offset >= offset_at_bottom);
        assert!(log.is_at_bottom());
    }

    #[test]
    fn link_retention_builder_preserves_text_styles_and_search_state() {
        let mut log = LogViewer::new(10);
        for number in 0..4 {
            log.push(FtuiText::from_spans([
                Span::styled(format!("match {number}"), Style::new().bold())
                    .link(format!("https://example.com/{number}")),
                Span::styled(" plain", Style::new().italic()),
            ]));
        }
        log.set_filter(Some("match"));
        assert_eq!(log.search("match"), 4);
        log.scroll_up(1);
        let original = log.clone();
        let log = log.retain_links_for_last_lines(2);
        assert_eq!(log.len(), 4);
        assert_eq!(log.filter, original.filter);
        assert_eq!(log.filtered_indices, original.filtered_indices);
        assert_eq!(log.filtered_scroll_offset, original.filtered_scroll_offset);
        assert_eq!(log.virt.scroll_offset(), original.virt.scroll_offset());
        assert_eq!(log.auto_scroll_enabled(), original.auto_scroll_enabled());
        assert_eq!(
            format!("{:?}", log.search),
            format!("{:?}", original.search)
        );
        assert_eq!(
            format!("{:?}", log.filter_stats),
            format!("{:?}", original.filter_stats)
        );
        for index in 0..4 {
            let before = original.virt.get(index).unwrap();
            let after = log.virt.get(index).unwrap();
            assert_eq!(after.to_plain_text(), format!("match {index} plain"));
            let before = before.lines()[0].spans();
            let after = after.lines()[0].spans();
            assert_eq!(after.len(), before.len());
            for (before, after) in before.iter().zip(after) {
                assert_eq!(after.content, before.content);
                assert_eq!(after.style, before.style);
                assert_eq!(
                    after.link,
                    if index < 2 { None } else { before.link.clone() }
                );
            }
            assert!(
                before[0].link.is_some(),
                "default retention keeps every link"
            );
        }
    }

    #[test]
    fn link_retention_expires_each_multiline_push_and_survives_eviction() {
        let linked_line = |number| {
            Line::from_spans([
                Span::raw(format!("line {number}")).link(format!("https://example.com/{number}"))
            ])
        };
        let mut log = LogViewer::new(3).retain_links_for_last_lines(2);
        log.push(FtuiText::from_lines((0..5).map(linked_line)));
        assert_eq!(log.len(), 3);
        for index in 0..3 {
            let item = log.virt.get(index).unwrap();
            assert_eq!(item.to_plain_text(), format!("line {}", index + 2));
            assert_eq!(item.lines()[0].spans()[0].link.is_some(), index > 0);
        }
        let mut log = log.retain_links_for_last_lines(usize::MAX);
        assert!(
            log.virt.get(0).unwrap().lines()[0].spans()[0]
                .link
                .is_none()
        );
        log.push(FtuiText::from_line(linked_line(5)));
        for index in 0..3 {
            assert!(
                log.virt.get(index).unwrap().lines()[0].spans()[0]
                    .link
                    .is_some()
            );
        }
        let mut log = log.retain_links_for_last_lines(0);
        log.push(FtuiText::from_lines([linked_line(6), linked_line(7)]));
        for index in 0..3 {
            let item = log.virt.get(index).unwrap();
            assert_eq!(item.to_plain_text(), format!("line {}", index + 5));
            assert!(item.lines()[0].spans()[0].link.is_none());
        }
        log.clear();
        log.push(FtuiText::from_line(linked_line(8)));
        assert_eq!(log.len(), 1);
        assert!(
            log.virt.get(0).unwrap().lines()[0].spans()[0]
                .link
                .is_none()
        );
        let mut empty = LogViewer::new(0).retain_links_for_last_lines(0);
        empty.push(FtuiText::from_line(linked_line(9)));
        assert!(empty.is_empty());
    }

    #[test]
    fn link_retention_keeps_all_ten_thousand_text_records_and_last_two_hundred_targets() {
        let mut log = LogViewer::new(10_000).retain_links_for_last_lines(200);
        for number in 0..10_001 {
            log.push(FtuiText::from_spans([
                Span::raw(format!("line {number}")).link(format!("https://example.com/{number}"))
            ]));
            if number >= 9_999 {
                assert_eq!(log.len(), 10_000);
                let first = number - 9_999;
                for index in 0..10_000 {
                    let item = log.virt.get(index).unwrap();
                    assert_eq!(item.to_plain_text(), format!("line {}", first + index));
                    let link = item.lines()[0].spans()[0].link.as_deref();
                    if index < 9_800 {
                        assert_eq!(link, None);
                    } else {
                        let expected = format!("https://example.com/{}", first + index);
                        assert_eq!(link, Some(expected.as_str()));
                    }
                }
            }
        }
    }

    #[test]
    fn first_hyperlink_from_default_registry_reaches_presenter() {
        use ftui_core::terminal_capabilities::TerminalCapabilities;
        use ftui_render::buffer::Buffer;
        use ftui_render::diff::BufferDiff;
        use ftui_render::link_registry::LinkRegistry;
        use ftui_render::presenter::Presenter;
        use ftui_text::Span;

        let url = "https://example.com/first";
        let mut log = LogViewer::new(2);
        log.push(FtuiText::from_spans([
            Span::raw("first").link(url),
            Span::raw(" plain"),
        ]));
        log.push(FtuiText::from_spans([Span::raw("again").link(url)]));
        let mut pool = GraphemePool::new();
        let mut links = LinkRegistry::default();
        let mut frame = Frame::with_links(11, 2, &mut pool, &mut links);
        log.render(
            Rect::new(0, 0, 11, 2),
            &mut frame,
            &mut LogViewerState::default(),
        );
        assert_eq!(line_text(&frame, 0, 11), "first plain");
        assert_eq!(line_text(&frame, 1, 11), "again      ");
        for y in 0..2 {
            for x in 0..11 {
                assert_eq!(
                    frame.buffer.get(x, y).unwrap().attrs.link_id(),
                    u32::from(x < 5),
                    "link ownership at ({x}, {y})"
                );
            }
        }
        let buffer = frame.buffer;
        assert_eq!(links.len(), 1);
        assert_eq!(links.get(1), Some(url));
        let diff = BufferDiff::compute(&Buffer::new(11, 2), &buffer);
        for enabled in [true, false] {
            let mut caps = TerminalCapabilities::basic();
            caps.osc8_hyperlinks = enabled;
            let mut presenter = Presenter::new(Vec::new(), caps);
            presenter
                .present_with_pool(&buffer, &diff, Some(&pool), Some(&links))
                .unwrap();
            let output = String::from_utf8(presenter.into_inner().unwrap()).unwrap();
            if enabled {
                assert!(
                    output.contains("\x1b]8;;https://example.com/first\x07first\x1b]8;;\x07 plain")
                );
                assert!(output.contains("\x1b]8;;https://example.com/first\x07again\x1b]8;;\x07"));
                assert_eq!(output.matches(url).count(), 2);
            } else {
                assert!(!output.contains("\x1b]8;"));
                assert!(output.contains("first plain"));
                assert!(output.contains("again"));
            }
        }
    }

    #[test]
    fn test_markup_parsing_preserves_spans() {
        let mut log = LogViewer::new(100);
        let text = ftui_text::markup::parse_markup("[bold]Hello[/bold] [fg=red]world[/fg]!")
            .expect("markup parse failed");
        log.push(text);

        let item = log.virt.get(0).expect("log line");
        let line = &item.lines()[0];
        assert_eq!(line.to_plain_text(), "Hello world!");

        let spans = line.spans();
        assert!(spans.iter().any(|span| span.style.is_some()));
        assert!(spans.iter().any(|span| {
            span.style
                .and_then(|style| style.attrs)
                .is_some_and(|attrs| attrs.contains(TextStyleFlags::BOLD))
        }));
    }

    #[test]
    fn test_markup_renders_bold_cells() {
        let mut log = LogViewer::new(10);
        let text = ftui_text::markup::parse_markup("[bold]Hello[/bold] world")
            .expect("markup parse failed");
        log.push(text);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(16, 1, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 16, 1), &mut frame, &mut state);

        let rendered = line_text(&frame, 0, 16);
        assert!(rendered.trim_end().starts_with("Hello world"));
        for x in 0..5 {
            let cell = frame.buffer.get(x, 0).expect("cell");
            assert!(
                cell.attrs.has_flag(RenderStyleFlags::BOLD),
                "expected bold at x={x}, attrs={:?}",
                cell.attrs.flags()
            );
        }
    }

    #[test]
    fn test_toggle_follow_disables_autoscroll_on_push() {
        let mut log = LogViewer::new(100);
        log.virt.set_visible_count(3);
        for i in 0..5 {
            log.push(format!("line {}", i));
        }
        assert!(log.is_at_bottom());

        log.toggle_follow();
        assert!(!log.auto_scroll_enabled());

        log.push("new line");
        assert!(!log.auto_scroll_enabled());
        assert!(!log.is_at_bottom());
    }

    #[test]
    fn test_search_match_rate_hint_ratio() {
        let mut log = LogViewer::new(100);
        assert_eq!(log.search_match_rate_hint(), 0.0);

        log.set_filter(Some("ERR"));
        log.search("ERR");

        log.push("ERR one");
        log.push("INFO skip");
        log.push("ERR two");
        log.push("WARN skip");

        assert_eq!(log.filter_stats().incremental_checks, 4);
        assert_eq!(log.filter_stats().incremental_search_checks, 2);
        assert_eq!(log.filter_stats().incremental_search_matches, 2);
        assert_eq!(log.search_match_rate_hint(), 1.0);
    }

    #[test]
    fn test_render_char_wrap_splits_lines() {
        let mut log = LogViewer::new(10).wrap_mode(LogWrapMode::CharWrap);
        log.push("abcdefghij");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 5, 3), &mut frame, &mut state);

        assert_eq!(line_text(&frame, 0, 5), "abcde");
        assert_eq!(line_text(&frame, 1, 5), "fghij");
    }

    #[test]
    fn test_render_scroll_indicator_when_not_at_bottom() {
        let mut log = LogViewer::new(100);
        for i in 0..5 {
            log.push(format!("line {}", i));
        }

        log.scroll_to_top();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 2, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 10, 2), &mut frame, &mut state);

        let indicator = " 3 ";
        let bottom_line = line_text(&frame, 1, 10);
        assert_eq!(&bottom_line[7..10], indicator);
    }

    #[test]
    fn test_render_search_indicator_when_active() {
        let mut log = LogViewer::new(100);
        for i in 0..5 {
            log.push(format!("line {}", i));
        }
        log.search("line");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 2, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 12, 2), &mut frame, &mut state);

        let indicator = " 1/5 ";
        let bottom_line = line_text(&frame, 1, 12);
        assert_eq!(&bottom_line[0..indicator.len()], indicator);
    }

    #[test]
    fn test_search_ascii_case_insensitive_ranges_long_needle() {
        let ranges = search_ascii_case_insensitive_ranges("hi", "hello");
        assert!(ranges.is_empty());
    }

    #[test]
    fn test_search_ascii_case_insensitive_ranges_large_work_fallback() {
        let mut haystack = "a".repeat(500);
        haystack.push_str("HELLO");
        haystack.push_str(&"b".repeat(500));

        let ranges = search_ascii_case_insensitive_ranges(&haystack, "hello");
        assert_eq!(ranges, vec![(500, 505)]);
    }

    #[test]
    fn wrapped_lines_have_variable_heights_in_fenwick_index() {
        let mut log = LogViewer::new(100).wrap_mode(LogWrapMode::CharWrap);
        log.push("a".repeat(10));
        log.push("b".repeat(100));
        log.push("c".repeat(250));
        log.measure_heights(40);

        assert_eq!(log.offset_of_item(0), 0);
        assert_eq!(log.offset_of_item(1), 1);
        assert_eq!(log.offset_of_item(2), 4);
        assert_eq!(log.offset_of_item(3), 11);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 20, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 40, 20), &mut frame, &mut state);
        assert_eq!(state.offset_of_item(0), 0);
        assert_eq!(state.offset_of_item(1), 1);
        assert_eq!(state.offset_of_item(2), 4);
        assert_eq!(state.offset_of_item(3), 11);
    }

    #[test]
    fn wrapped_lines_preserve_search_highlight_and_accurate_lines_below_count() {
        let mut log = LogViewer::new(20).wrap_mode(LogWrapMode::CharWrap);
        log.push("0123456789MATCH_HERE");
        log.push("second");
        log.push("third");
        log.push("fourth");
        log.push("fifth");
        log.scroll_to_top();
        log.search("MATCH");

        // Width 10, height 3: first line wraps onto rows 0..2, second line takes row 2,
        // so 3 lines remain below (indicators render on bottom row y=2).
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 3, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 10, 3), &mut frame, &mut state);

        // Search match "MATCH" sits at start of wrapped row 1 (y=1, x=0..5) and must be highlighted.
        let m_cell = frame.buffer.get(0, 1).unwrap();
        assert_eq!(m_cell.content.as_char(), Some('M'));
        assert!(
            m_cell
                .attrs
                .has_flag(ftui_render::cell::StyleFlags::REVERSE),
            "wrapped search match must retain highlight style"
        );

        // Scroll indicator at bottom-right (y=2) must show " 3 " (not " 2 ").
        let row2: String = (0..10)
            .filter_map(|x| frame.buffer.get(x, 2)?.content.as_char())
            .collect();
        assert!(
            row2.contains(" 3 "),
            "scroll indicator must report 3 lines below wrapped viewport, got {row2:?}"
        );
    }

    #[test]
    fn wrapped_indented_line_height_matches_render_without_truncation() {
        let mut log = LogViewer::new(10).wrap_mode(LogWrapMode::WordWrap);
        log.push("    abc def");
        log.scroll_to_top();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(7, 3, &mut pool);
        let mut state = LogViewerState::default();
        log.render(Rect::new(0, 0, 7, 3), &mut frame, &mut state);

        let rendered: String = (0..3)
            .map(|y| {
                (0..7)
                    .filter_map(|x| frame.buffer.get(x, y)?.content.as_char())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(
            rendered.contains("abc") && rendered.contains("def"),
            "indented wrapped line must allocate enough rows to render both wrapped parts, got:\n{rendered}"
        );
    }

    #[test]
    fn context_lines_saturates_usize_max_and_updates_on_non_evicting_push() {
        let mut lv = LogViewer::new(100);
        lv.push("line 0");
        lv.push("ERROR 1");
        lv.search_with_config(
            "ERROR",
            SearchConfig {
                context_lines: usize::MAX,
                ..Default::default()
            },
        );
        assert_eq!(lv.context_line_indices(), Some(&[0, 1][..]));

        let mut lv2 = LogViewer::new(100);
        lv2.push("line 0");
        lv2.push("ERROR 1");
        lv2.search_with_config(
            "ERROR",
            SearchConfig {
                context_lines: 1,
                ..Default::default()
            },
        );
        assert_eq!(lv2.context_line_indices(), Some(&[0, 1][..]));
        lv2.push("trailing context 2");
        assert_eq!(lv2.context_line_indices(), Some(&[0, 1, 2][..]));
        lv2.push("ERROR 3");
        assert_eq!(lv2.context_line_indices(), Some(&[0, 1, 2, 3][..]));
    }

    #[test]
    fn log_viewer_hit_testing_mouse_degradation_and_rtl_indicators() {
        use ftui_render::budget::DegradationLevel;
        use ftui_render::cell::PackedRgba;
        use ftui_render::frame::TextDirection;
        use ftui_render::grapheme_pool::GraphemePool;

        let hit_id = HitId::new(777);
        let mut lv = LogViewer::new(100)
            .hit_id(hit_id)
            .style(Style::new().fg(PackedRgba::rgb(12, 34, 56)));
        for i in 0..10 {
            lv.push(format!("entry {i} match"));
        }
        lv.search("match");
        lv.scroll_to_top();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(20, 4, &mut pool);
        let mut state = LogViewerState::default();
        StatefulWidget::render(&lv, Rect::new(0, 0, 20, 4), &mut frame, &mut state);

        // Clicking line 1 selects it, clicking again activates it.
        let line_hit = frame.hit_test(2, 1);
        assert_eq!(line_hit, Some((hit_id, HitRegion::Content, 1)));
        let click = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 2, 1);
        assert_eq!(
            lv.handle_mouse(&click, line_hit, &mut state),
            MouseResult::Selected(1)
        );
        assert_eq!(state.selected_line, Some(1));
        assert_eq!(
            lv.handle_mouse(&click, line_hit, &mut state),
            MouseResult::Activated(1)
        );

        // Clicking the bottom-right jump indicator jumps to bottom.
        let bottom_hit = frame.hit_test(18, 3);
        assert_eq!(bottom_hit, Some((hit_id, LOG_VIEWER_HIT_BOTTOM, 0)));
        let bottom_click = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 18, 3);
        assert_eq!(
            lv.handle_mouse(&bottom_click, bottom_hit, &mut state),
            MouseResult::Scrolled
        );
        assert!(lv.auto_scroll_enabled());

        // ScrollUp disables follow mode and scrolls back up; foreign widget hit is ignored.
        let wheel_up = MouseEvent::new(MouseEventKind::ScrollUp, 2, 1);
        assert_eq!(
            lv.handle_mouse(
                &wheel_up,
                Some((HitId::new(999), HitRegion::Content, 0)),
                &mut state
            ),
            MouseResult::Ignored
        );
        assert_eq!(
            lv.handle_mouse(&wheel_up, line_hit, &mut state),
            MouseResult::Scrolled
        );
        assert!(!lv.auto_scroll_enabled());

        // RTL mirrors bottom indicator to bottom-left (x=0) and search indicator to bottom-right.
        lv.scroll_to_top();
        let mut rtl_frame = Frame::with_hit_grid(20, 4, &mut pool);
        rtl_frame.text_direction = TextDirection::Rtl;
        StatefulWidget::render(&lv, Rect::new(0, 0, 20, 4), &mut rtl_frame, &mut state);
        assert_eq!(
            rtl_frame.hit_test(1, 3),
            Some((hit_id, LOG_VIEWER_HIT_BOTTOM, 0)),
            "RTL scroll-below indicator must sit on the bottom-left"
        );
        // Search indicator " 1/10 " is 6 cols wide -> right edge cols 14..20.
        assert_eq!(
            rtl_frame.buffer.get(15, 3).unwrap().content.as_char(),
            Some('1')
        );

        // On narrow widths where search + jump-to-bottom indicators would overlap,
        // the search indicator must not overwrite the jump-to-bottom cells.
        let mut big_lv = LogViewer::new(200).hit_id(hit_id);
        for i in 0..120 {
            big_lv.push(format!("line {i} hit"));
        }
        big_lv.search("hit");
        big_lv.scroll_to_top();
        let mut narrow_frame = Frame::with_hit_grid(10, 3, &mut pool);
        let mut narrow_state = LogViewerState::default();
        StatefulWidget::render(
            &big_lv,
            Rect::new(0, 0, 10, 3),
            &mut narrow_frame,
            &mut narrow_state,
        );
        // Jump indicator " 117 " occupies cols 5..10; search indicator " 1/120 " (7 cols)
        // would collide (7 + 5 > 10), so col 6 must show '1' of " 117 ", not '/'.
        assert_eq!(
            narrow_frame.buffer.get(6, 2).unwrap().content.as_char(),
            Some('1')
        );
        assert_eq!(
            narrow_frame.hit_test(6, 2),
            Some((hit_id, LOG_VIEWER_HIT_BOTTOM, 0))
        );

        // NoStyling strips colors; Skeleton suppresses rendering.
        let mut deg_frame = Frame::new(20, 4, &mut pool);
        deg_frame.buffer.degradation = DegradationLevel::NoStyling;
        StatefulWidget::render(&lv, Rect::new(0, 0, 20, 4), &mut deg_frame, &mut state);
        assert_ne!(
            deg_frame.buffer.get(0, 0).unwrap().fg,
            PackedRgba::rgb(12, 34, 56)
        );
        let mut skel_frame = Frame::new(20, 4, &mut pool);
        skel_frame.buffer.degradation = DegradationLevel::Skeleton;
        StatefulWidget::render(&lv, Rect::new(0, 0, 20, 4), &mut skel_frame, &mut state);
        assert!(skel_frame.buffer.get(0, 0).unwrap().is_empty());
    }
}
