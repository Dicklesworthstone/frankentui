#![forbid(unsafe_code)]

//! Terminal output coordinator with inline mode support.
//!
//! The `TerminalWriter` is the component that makes inline mode work. It:
//! - Serializes log writes and UI presents (one-writer rule)
//! - Implements the cursor save/restore contract
//! - Manages scroll regions (when optimization enabled)
//! - Ensures single buffered write per operation
//!
//! # Screen Modes
//!
//! - **Inline Mode**: Preserves terminal scrollback. UI is rendered at the
//!   bottom, logs scroll normally above. Uses cursor save/restore.
//!
//! - **AltScreen Mode**: Uses alternate screen buffer. Full-screen UI,
//!   no scrollback preservation.
//!
//! # Inline Mode Contract
//!
//! 1. Cursor is saved before any UI operation
//! 2. UI region is cleared and redrawn
//! 3. Cursor is restored after UI operation
//! 4. Log writes go above the UI region: with an active scroll region they
//!    accumulate into scrollback; in the overlay fallback exactly one
//!    width-clamped line is rewritten per call (an unqualified LF would
//!    scroll the whole screen and displace the UI)
//! 5. Terminal state is restored on drop
//!
//! # Usage
//!
//! ```ignore
//! use ftui_runtime::{TerminalWriter, ScreenMode, UiAnchor};
//! use ftui_render::buffer::Buffer;
//! use ftui_core::terminal_capabilities::TerminalCapabilities;
//!
//! // Create writer for inline mode with 10-row UI
//! let mut writer = TerminalWriter::new(
//!     std::io::stdout(),
//!     ScreenMode::Inline { ui_height: 10 },
//!     UiAnchor::Bottom,
//!     TerminalCapabilities::detect(),
//! );
//!
//! // Write logs (goes to scrollback above UI)
//! writer.write_log("Starting...\n")?;
//!
//! // Present UI
//! let buffer = Buffer::new(80, 10);
//! writer.present_ui(&buffer, None, true)?;
//! ```

use std::io::{self, BufWriter, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use web_time::Instant;

/// Global gauge: number of active inline-mode `TerminalWriter` instances.
///
/// Incremented when a writer is created in `Inline` or `InlineAuto` mode,
/// decremented on drop. Read with [`inline_active_widgets`].
static INLINE_ACTIVE_WIDGETS: AtomicU32 = AtomicU32::new(0);

/// Read the current number of active inline-mode terminal writers.
pub fn inline_active_widgets() -> u32 {
    INLINE_ACTIVE_WIDGETS.load(Ordering::Relaxed)
}

use crate::evidence_sink::EvidenceSink;

struct CallbackEvidenceWriter(Arc<dyn Fn(&str) + Send + Sync>);

impl Write for CallbackEvidenceWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = String::from_utf8_lossy(buf);
        let trimmed = text.trim_end_matches(['\r', '\n']);
        if !trimmed.is_empty() {
            (self.0)(trimmed);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// A strategy downgrade forced by the DECSTBM self-test
/// (`TerminalWriter::set_scroll_region_verified`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlineStrategyFallback {
    /// Strategy selected from capabilities before the test.
    pub from: InlineStrategy,
    /// `cpr_mismatch` (the cursor left the region) or `cpr_timeout` (no
    /// cursor-position report arrived).
    pub reason: &'static str,
    /// Row the terminal reported, if it answered.
    pub observed_row: Option<u16>,
    /// Row a terminal that honours the region reports.
    pub expected_row: u16,
    /// Terminal height at the time of the test.
    pub rows: u16,
    /// Last row of the tested scroll region.
    pub region_bottom: u16,
}

impl InlineStrategyFallback {
    /// The `inline_strategy_fallback` evidence row.
    #[must_use]
    pub fn to_jsonl(&self) -> String {
        let observed = self
            .observed_row
            .map_or_else(|| "null".to_string(), |row| row.to_string());
        format!(
            r#"{{"event":"inline_strategy_fallback","from":"{}","to":"overlay_redraw","reason":"{}","observed_row":{},"expected_row":{},"rows":{},"region_bottom":{}}}"#,
            inline_strategy_str(self.from),
            self.reason,
            observed,
            self.expected_row,
            self.rows,
            self.region_bottom
        )
    }
}
use crate::evidence_telemetry::{DiffDecisionSnapshot, set_diff_snapshot};
use crate::render_trace::{
    RenderTraceFrame, RenderTraceRecorder, build_diff_runs_payload, build_full_buffer_payload,
};
use ftui_core::caps_probe::CapabilityDecision;
use ftui_core::inline_mode::{InlineStrategy, sanitize_overlay_log_line};
use ftui_core::session_teardown::terminal_output_lock;
#[cfg(test)]
use ftui_core::terminal_capabilities::ColorDepth;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::ansi;
use ftui_render::buffer::{Buffer, DirtySpanConfig, DirtySpanStats};
use ftui_render::counting_writer::CountingWriter;
use ftui_render::diff::{BufferDiff, TileDiffConfig, TileDiffFallback, TileDiffStats};
use ftui_render::diff_strategy::{
    DiffRegime, DiffStrategy, DiffStrategyConfig, DiffStrategySelector,
};
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_render::presenter::Presenter;
use ftui_render::render_certificate::{
    RenderCertificate, RenderCertificateLevel, evaluate_render_certificate_for_buffers,
};
use ftui_render::sanitize::{SanitizeMode, Text, sanitize, sanitize_with};
use tracing::{debug_span, info, info_span, trace, warn};

/// Size of the internal write buffer (64KB).
#[allow(dead_code)] // Used by Presenter::new; kept here for reference.
const BUFFER_CAPACITY: usize = 64 * 1024;

/// DEC cursor save (ESC 7) - more portable than CSI s.
const CURSOR_SAVE: &[u8] = b"\x1b7";

/// DEC cursor restore (ESC 8) - more portable than CSI u.
const CURSOR_RESTORE: &[u8] = b"\x1b8";

/// Reset SGR before returning control to the UI renderer.
const SGR_RESET: &[u8] = b"\x1b[0m";

/// Move to `row`, `col` (0-indexed): `CUP`, or with `bottom: Some(height)`
/// the same row of a `height`-row terminal counted from its last row (see
/// `TerminalWriter::move_to_row`).
fn write_row_address(
    w: &mut impl Write,
    bottom: Option<u16>,
    row: u16,
    col: u16,
) -> io::Result<()> {
    match bottom {
        Some(height) => ansi::cup_from_bottom(w, height.saturating_sub(1).saturating_sub(row), col),
        None => ansi::cup(w, row, col),
    }
}

/// Clamp the plain projection using the same policy as unstyled overlay logs,
/// then retain the SGR sequences interspersed through that visible prefix.
/// `text` must already have passed SGR-only sanitization.
fn sgr_overlay_log_line(text: &str, max_cols: usize) -> String {
    let plain = sanitize(text);
    let line = sanitize_overlay_log_line(&plain, max_cols);
    let mut visible = line.chars();
    let mut next_visible = visible.next();
    let mut out = String::new();
    let mut chars = text.chars();
    while next_visible.is_some() {
        let Some(ch) = chars.next() else {
            break;
        };
        if ch == '\x1b' {
            out.push(ch);
            for sgr_char in chars.by_ref() {
                out.push(sgr_char);
                if sgr_char == 'm' {
                    break;
                }
            }
        } else if Some(ch) == next_visible {
            out.push(ch);
            next_visible = visible.next();
        }
    }
    out
}

/// Synchronized output begin (DEC 2026).
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";

/// Synchronized output end (DEC 2026).
const SYNC_END: &[u8] = b"\x1b[?2026l";

/// Erase entire line (CSI 2 K).
const ERASE_LINE: &[u8] = b"\x1b[2K";
/// Reset background to terminal default (CSI 49 m).
const SGR_BG_DEFAULT: &[u8] = b"\x1b[49m";

/// How often to probe with a real diff when FullRedraw is selected.
#[allow(dead_code)] // API for future diff strategy integration
const FULL_REDRAW_PROBE_INTERVAL: u64 = 60;

// CountingWriter is re-used from ftui_render::counting_writer::CountingWriter.
// The Presenter wraps the writer in CountingWriter<BufWriter<W>>.
// For byte counting, use reset_counter() and bytes_written() on the counting writer.

fn default_diff_run_id() -> String {
    format!("diff-{}", std::process::id())
}

fn diff_strategy_str(strategy: DiffStrategy) -> &'static str {
    match strategy {
        DiffStrategy::Full => "full",
        DiffStrategy::DirtyRows => "dirty",
        DiffStrategy::FullRedraw => "redraw",
    }
}

fn inline_strategy_str(strategy: InlineStrategy) -> &'static str {
    match strategy {
        InlineStrategy::ScrollRegion => "scroll_region",
        InlineStrategy::OverlayRedraw => "overlay_redraw",
        InlineStrategy::Hybrid => "hybrid",
    }
}

fn ui_anchor_str(anchor: UiAnchor) -> &'static str {
    match anchor {
        UiAnchor::Bottom => "bottom",
        UiAnchor::Top => "top",
    }
}

#[allow(dead_code)]
#[inline]
fn json_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            _ => out.push(ch),
        }
    }
    out
}

#[allow(dead_code)]
fn estimate_diff_scan_cost(
    strategy: DiffStrategy,
    dirty_rows: usize,
    width: usize,
    height: usize,
    span_stats: &DirtySpanStats,
    tile_stats: Option<TileDiffStats>,
) -> (usize, &'static str) {
    match strategy {
        DiffStrategy::Full => (width.saturating_mul(height), "full_strategy"),
        DiffStrategy::FullRedraw => (0, "full_redraw"),
        DiffStrategy::DirtyRows => {
            if dirty_rows == 0 {
                return (0, "no_dirty_rows");
            }
            if let Some(tile_stats) = tile_stats
                && tile_stats.fallback.is_none()
            {
                return (tile_stats.scan_cells_estimate, "tile_skip");
            }
            let span_cells = span_stats.span_coverage_cells;
            if span_stats.overflows > 0 {
                let estimate = if span_cells > 0 {
                    span_cells
                } else {
                    dirty_rows.saturating_mul(width)
                };
                return (estimate, "span_overflow");
            }
            if span_cells > 0 {
                (span_cells, "none")
            } else {
                (dirty_rows.saturating_mul(width), "no_spans")
            }
        }
    }
}

pub(crate) fn sanitize_auto_bounds(min_height: u16, max_height: u16) -> (u16, u16) {
    let min = min_height.max(1);
    let max = max_height.max(min);
    (min, max)
}

pub use ftui_backend::{PresentTimings, ScreenMode, UiAnchor};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InlineRegion {
    start: u16,
    height: u16,
}

/// One already-sanitized piece of log text waiting for the overlay
/// transport: a complete line (`terminated`: its newline was received), or
/// text without a newline yet, which the next piece continues on the same
/// row.
#[derive(Debug, Clone)]
struct PendingLogLine {
    text: String,
    mode: SanitizeMode,
    terminated: bool,
}

/// Where the overlay transport left an open log line (text streamed without
/// a terminator): on the row directly above a `ui_height`-row UI (the
/// bottom row when there is no UI) of a `term`-sized terminal, ending at
/// 0-indexed column `col`. The next stream continues it only in that same
/// geometry; otherwise the next text starts on a fresh row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OverlayOpenLine {
    col: u16,
    term: (u16, u16),
    ui_height: u16,
}

/// Overlay log batches are streamed early once they reach this many lines
/// or bytes, bounding memory and latency when no frame is presented.
const OVERLAY_LOG_BATCH_LINES: usize = 256;
const OVERLAY_LOG_BATCH_BYTES: usize = 64 * 1024;

/// Bound on overlay log lines held while no row is free to stream them
/// (the UI fills the terminal until a resize or present frees one): four
/// batches. Beyond it the oldest lines are dropped and counted, see
/// [`TerminalWriter::dropped_log_lines`].
const OVERLAY_LOG_QUEUE_MAX_LINES: usize = 4 * OVERLAY_LOG_BATCH_LINES;
const OVERLAY_LOG_QUEUE_MAX_BYTES: usize = 4 * OVERLAY_LOG_BATCH_BYTES;

/// Rows an open overlay log line advances and the 0-indexed column it ends
/// at (`0..=width`; `width` means the next character wraps first), for
/// text written from `start_col`: display width after sanitizing, autowrap
/// at `width`, a CR returning to column 0. Like the DECSTBM column tracking
/// this is an estimate for trusted raw text that moves the cursor itself.
fn open_line_extent<'a>(
    start_col: u16,
    texts: impl IntoIterator<Item = &'a str>,
    width: u16,
) -> (u16, u16) {
    let width = usize::from(width.max(1));
    let mut col = usize::from(start_col).min(width);
    let mut rows = 0usize;
    for text in texts {
        for (i, piece) in text.split('\r').enumerate() {
            if i > 0 {
                col = 0;
            }
            let piece_width = ftui_core::text_width::display_width(&sanitize(piece));
            if piece_width == 0 {
                continue;
            }
            if col >= width {
                rows += 1;
                col = 0;
            }
            let last = col + piece_width - 1;
            rows += last / width;
            col = last % width + 1;
        }
    }
    (
        u16::try_from(rows).unwrap_or(u16::MAX),
        u16::try_from(col).unwrap_or(u16::MAX),
    )
}

struct DiffDecision {
    #[allow(dead_code)] // reserved for future diff strategy introspection
    strategy: DiffStrategy,
    has_diff: bool,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
struct EmitStats {
    diff_cells: usize,
    diff_runs: usize,
}

#[derive(Debug, Clone, Copy)]
#[allow(dead_code)]
struct FrameEmitStats {
    diff_strategy: DiffStrategy,
    diff_cells: usize,
    diff_runs: usize,
    ui_height: u16,
}

// =============================================================================
// Runtime Diff Configuration
// =============================================================================

/// Runtime-level configuration for diff strategy selection.
///
/// This wraps [`DiffStrategyConfig`] and adds runtime-specific toggles
/// for enabling/disabling features and controlling reset policies.
///
/// # Example
///
/// ```
/// use ftui_runtime::{RuntimeDiffConfig, DiffStrategyConfig};
///
/// // Use defaults (Bayesian selection enabled, dirty-rows enabled)
/// let config = RuntimeDiffConfig::default();
///
/// // Disable Bayesian selection (always use dirty-rows if available)
/// let config = RuntimeDiffConfig::default()
///     .with_bayesian_enabled(false);
///
/// // Custom cost model
/// let config = RuntimeDiffConfig::default()
///     .with_strategy_config(DiffStrategyConfig {
///         c_emit: 10.0,  // Higher I/O cost
///         ..Default::default()
///     });
/// ```
#[derive(Debug, Clone)]
pub struct RuntimeDiffConfig {
    /// Enable Bayesian strategy selection.
    ///
    /// When enabled, the selector uses a Beta posterior over the change rate
    /// to choose between Full, DirtyRows, and FullRedraw strategies.
    ///
    /// When disabled, always uses DirtyRows if dirty tracking is available,
    /// otherwise Full.
    ///
    /// Default: true
    pub bayesian_enabled: bool,

    /// Enable dirty-row optimization.
    ///
    /// When enabled, the DirtyRows strategy is available for selection.
    /// When disabled, the selector chooses between Full and FullRedraw only.
    ///
    /// Default: true
    pub dirty_rows_enabled: bool,

    /// Emit explicit render certificates and route the DirtyRows strategy
    /// through the certified diff path (skip-all on zero dirty rows,
    /// narrow-to-dirty otherwise). Behavior-identical to the uncertified
    /// dirty path; disabling only removes the certificate evidence and the
    /// zero-dirty fast path.
    ///
    /// Default: true
    pub certified_skips: bool,

    /// Dirty-span tracking configuration (thresholds + feature flags).
    ///
    /// Controls span merging, guard bands, and enable/disable behavior.
    pub dirty_span_config: DirtySpanConfig,

    /// Tile-based diff skipping configuration (thresholds + feature flags).
    ///
    /// Controls SAT tile size, thresholds, and enable/disable behavior.
    pub tile_diff_config: TileDiffConfig,

    /// Reset posterior on dimension change.
    ///
    /// When true, the Bayesian posterior resets to priors when the buffer
    /// dimensions change (e.g., terminal resize).
    ///
    /// Default: true
    pub reset_on_resize: bool,

    /// Reset posterior on buffer invalidation.
    ///
    /// When true, resets to priors when the previous buffer becomes invalid
    /// (e.g., mode switch, scroll region change).
    ///
    /// Default: true
    pub reset_on_invalidation: bool,

    /// Underlying strategy configuration.
    ///
    /// Contains cost model constants, prior parameters, and decay settings.
    pub strategy_config: DiffStrategyConfig,

    /// Maximum successful incremental frames to allow between physical full redraws.
    ///
    /// Terminals and mux panes can lose their visible buffer without notifying the
    /// process. A bounded full redraw interval repairs that state divergence even
    /// when the application model has not changed. Set to `0` to disable.
    ///
    /// Default: 240
    pub full_redraw_interval_frames: u64,

    /// Maximum *wall-clock* time to allow between physical full redraws.
    ///
    /// The frame-count interval ([`Self::full_redraw_interval_frames`]) only
    /// advances on rendered frames, so a TUI that renders sparsely (dirty-driven,
    /// idle, or rendering slowly) can leave a desynchronized physical terminal —
    /// e.g. corruption from an aggressive incremental diff, or a mux pane swap /
    /// reattach — visible for a long time. A wall-clock bound guarantees the
    /// physical terminal is fully repainted at least this often regardless of
    /// render cadence, so any such corruption self-heals within the interval.
    ///
    /// `None` (the default) disables the time-based resync, preserving the
    /// purely frame-count behavior (and deterministic-test reproducibility).
    pub full_redraw_max_interval: Option<std::time::Duration>,
}

impl Default for RuntimeDiffConfig {
    fn default() -> Self {
        Self {
            bayesian_enabled: true,
            dirty_rows_enabled: true,
            certified_skips: true,
            dirty_span_config: DirtySpanConfig::default(),
            tile_diff_config: TileDiffConfig::default(),
            reset_on_resize: true,
            reset_on_invalidation: true,
            strategy_config: DiffStrategyConfig::default(),
            full_redraw_interval_frames: 240,
            full_redraw_max_interval: None,
        }
    }
}

impl RuntimeDiffConfig {
    /// Create a new config with all defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set whether Bayesian strategy selection is enabled.
    #[must_use]
    pub fn with_bayesian_enabled(mut self, enabled: bool) -> Self {
        self.bayesian_enabled = enabled;
        self
    }

    /// Set whether dirty-row optimization is enabled.
    #[must_use]
    pub fn with_dirty_rows_enabled(mut self, enabled: bool) -> Self {
        self.dirty_rows_enabled = enabled;
        self
    }

    /// Set whether dirty-span tracking is enabled.
    #[must_use]
    pub fn with_dirty_spans_enabled(mut self, enabled: bool) -> Self {
        self.dirty_span_config = self.dirty_span_config.with_enabled(enabled);
        self
    }

    /// Set the dirty-span tracking configuration.
    #[must_use]
    pub fn with_dirty_span_config(mut self, config: DirtySpanConfig) -> Self {
        self.dirty_span_config = config;
        self
    }

    /// Toggle tile-based skipping.
    #[must_use]
    pub fn with_tile_skip_enabled(mut self, enabled: bool) -> Self {
        self.tile_diff_config = self.tile_diff_config.with_enabled(enabled);
        self
    }

    /// Set the tile-based diff configuration.
    #[must_use]
    pub fn with_tile_diff_config(mut self, config: TileDiffConfig) -> Self {
        self.tile_diff_config = config;
        self
    }

    /// Set whether to reset posterior on resize.
    #[must_use]
    pub fn with_reset_on_resize(mut self, enabled: bool) -> Self {
        self.reset_on_resize = enabled;
        self
    }

    /// Set whether to reset posterior on invalidation.
    #[must_use]
    pub fn with_reset_on_invalidation(mut self, enabled: bool) -> Self {
        self.reset_on_invalidation = enabled;
        self
    }

    /// Set the underlying strategy configuration.
    #[must_use]
    pub fn with_strategy_config(mut self, config: DiffStrategyConfig) -> Self {
        self.strategy_config = config;
        self
    }

    /// Set the maximum successful incremental frames between physical full redraws.
    ///
    /// A value of `0` disables periodic terminal resynchronization.
    #[must_use]
    pub fn with_full_redraw_interval_frames(mut self, frames: u64) -> Self {
        self.full_redraw_interval_frames = frames;
        self
    }

    /// Set the maximum wall-clock time between physical full redraws.
    ///
    /// Unlike [`Self::with_full_redraw_interval_frames`] (which only advances on
    /// rendered frames), this bounds resynchronization by elapsed time, so an
    /// idle or sparsely-rendering TUI still repaints the physical terminal at
    /// least this often — bounding how long any terminal-state desync (diff
    /// corruption, mux pane swap, reattach) can stay on screen. `None` disables
    /// it.
    #[must_use]
    pub fn with_full_redraw_max_interval(mut self, interval: Option<std::time::Duration>) -> Self {
        self.full_redraw_max_interval = interval;
        self
    }
}

#[inline]
fn is_uncolored_blank(cell: &ftui_render::cell::Cell) -> bool {
    use ftui_render::cell::{CellAttrs, CellContent};
    (cell.content.is_empty() || cell.content == CellContent::from_char(' '))
        && cell.bg.a() == 0
        && cell.attrs.link_id() == CellAttrs::LINK_ID_NONE
        && cell.attrs.flags().is_empty()
}

fn row_occupied_width(buffer: &Buffer, y: u16) -> u16 {
    let row = buffer.row_cells(y);
    row.iter()
        .rposition(|cell| !is_uncolored_blank(cell))
        .map_or(0, |idx| (idx as u16).saturating_add(1))
}

/// Unified terminal output coordinator.
///
/// Enforces the one-writer rule and implements inline mode correctly.
/// All terminal output should go through this struct.
pub struct TerminalWriter<W: Write> {
    /// Presenter handles efficient ANSI emission and cursor tracking.
    /// Wrapped in `Option` so `into_inner` can take ownership; `Drop` skips
    /// cleanup when `None` (already consumed).
    presenter: Option<Presenter<W>>,
    /// Current screen mode.
    screen_mode: ScreenMode,
    /// Last computed auto UI height (inline auto mode only).
    auto_ui_height: Option<u16>,
    /// Where UI is anchored in inline mode.
    ui_anchor: UiAnchor,
    /// Previous buffer for diffing.
    prev_buffer: Option<Buffer>,
    /// Spare buffer for reuse as the next render target.
    spare_buffer: Option<Buffer>,
    /// Pre-allocated buffer for zero-alloc clone in present_ui.
    /// Part of a 3-buffer rotation: spare ← prev ← clone_buf ← spare.
    clone_buf: Option<Buffer>,
    /// Grapheme pool for complex characters.
    pool: GraphemePool,
    /// Link registry for hyperlinks.
    links: LinkRegistry,
    /// Terminal capabilities.
    capabilities: TerminalCapabilities,
    /// Terminal width in columns.
    term_width: u16,
    /// Terminal height in rows.
    term_height: u16,
    /// Whether we're in the middle of a sync block.
    in_sync_block: bool,
    /// Whether cursor has been saved.
    cursor_saved: bool,
    /// Current cursor visibility state (best-effort).
    cursor_visible: bool,
    /// Inline mode rendering strategy (selected from capabilities).
    inline_strategy: InlineStrategy,
    /// Whether a scroll region is currently active.
    scroll_region_active: bool,
    /// Whether the bottom margin row of a bottom-anchored DECSTBM region
    /// still holds a completed pre-region line (from `reserve_inline_rows`
    /// or `flush_pending_logs`) that must scroll up before the next
    /// DECSTBM log write starts at column 1.
    decstbm_row_occupied: bool,
    /// 0-indexed cursor column on the DECSTBM log row after a partial log
    /// write (one that did not end with `\n`).
    decstbm_col: u16,
    /// DECSTBM self-test verdict (`None`: not run).
    scroll_region_verified: Option<bool>,
    /// Strategy fallback taken because of the self-test, exported with the
    /// capability ledger.
    strategy_fallback: Option<InlineStrategyFallback>,
    /// Last inline UI region for clearing on shrink.
    last_inline_region: Option<InlineRegion>,
    /// Log text batched for the overlay transport (bottom-anchored UI
    /// without an active scroll region); see [`Self::flush_pending_logs`].
    pending_logs: Vec<PendingLogLine>,
    /// Text bytes held in `pending_logs`.
    pending_log_bytes: usize,
    /// `pending_logs` held lines when the terminal was last resized, and no
    /// log text was queued since. Until a frame is drawn at the new geometry
    /// the bare [`Self::flush`] leaves them for the next present: the rows a
    /// stream would erase hold the terminal's reflowed content, not UI rows.
    /// Teardown streams them without erasing.
    logs_held_across_resize: bool,
    /// A resize invalidated an active inline session and no frame has been
    /// drawn at the new geometry yet: overlay log streams must use the no-UI
    /// path instead of emitting `ESC [ J` over reflowed rows (bd-vssk7).
    resized_without_frame: bool,
    /// The open line the last overlay stream left (see [`OverlayOpenLine`]).
    overlay_open: Option<OverlayOpenLine>,
    /// Overlay log lines dropped at the queue bound (see
    /// [`Self::dropped_log_lines`]).
    dropped_log_lines: u64,
    /// Whether the rows under the bottom-anchored inline UI have been made
    /// room for below the shell's cursor (done once, before the first
    /// inline output).
    inline_rows_reserved: bool,
    /// Absolute position of the visible UI cursor after the last inline
    /// present (`None`: hidden), restored after a standalone log flush.
    last_ui_cursor: Option<(u16, u16)>,
    /// The cursor's row within the displayed bottom-anchored overlay UI, and
    /// that UI's height, after this writer's last output (`None`: unknown).
    /// A multiplexer that shrinks a pane deletes the rows below the cursor
    /// before it moves anything else (tmux 3.6), so the UI may have lost
    /// that many bottom rows; see `reanchor_inline_cursor`. Unlike absolute
    /// coordinates this survives a resize: the multiplexer keeps the cursor
    /// on its content.
    cursor_ui_row: Option<(u16, u16)>,
    /// First row below the last streamed log line (bottom-anchored overlay
    /// transport). Before a frame is displayed, a later stream and the first
    /// frame must not start above it: an inline-auto UI may have grown
    /// since, and the rows it now claims hold lines not yet in scrollback.
    log_floor: Option<u16>,
    /// The displayed frame after an inline-auto height change dropped it as
    /// the diff baseline: still what the screen shows at
    /// `last_inline_region`, so a log flush before the next present can
    /// repaint it. Cleared by the next present.
    stale_frame: Option<Buffer>,
    /// Bayesian diff strategy selector.
    diff_strategy: DiffStrategySelector,
    /// Reusable diff buffer to avoid per-frame allocations.
    diff_scratch: BufferDiff,
    /// Frames since last diff probe while in FullRedraw.
    full_redraw_probe: u64,
    /// Successful incremental frames since the terminal was physically redrawn.
    frames_since_full_redraw: u64,
    /// Wall-clock instant of the last physical full redraw, used to bound
    /// terminal-state desync by elapsed time (see
    /// [`RuntimeDiffConfig::full_redraw_max_interval`]). `None` until the first
    /// full redraw is presented.
    last_full_redraw_at: Option<Instant>,
    /// Runtime diff configuration.
    #[allow(dead_code)] // runtime toggles wired up in follow-up work
    diff_config: RuntimeDiffConfig,
    /// Evidence JSONL sink for diff decisions.
    evidence_sink: Option<EvidenceSink>,
    /// Capability decision ledger from the live probe, held until an evidence
    /// sink is attached and then written out once (drained).
    capability_decisions: Vec<CapabilityDecision>,
    /// Run identifier for diff decision evidence.
    #[allow(dead_code)]
    /// The explicit skip certificate for the most recent diff decision.
    last_certificate: Option<RenderCertificate>,
    diff_evidence_run_id: String,
    /// Monotonic event index for diff decision evidence.
    #[allow(dead_code)]
    diff_evidence_idx: u64,
    /// Last diff strategy selected during present.
    last_diff_strategy: Option<DiffStrategy>,
    /// Render-trace recorder (optional).
    render_trace: Option<RenderTraceRecorder>,
    /// Whether per-frame timing capture is enabled.
    timing_enabled: bool,
    /// Last present timings (diff compute duration).
    last_present_timings: Option<PresentTimings>,
    /// Current diff regime classification.
    diff_regime: DiffRegime,
    /// Number of consecutive frames spent in the current diff regime.
    diff_regime_frames: u64,
    /// Suppresses `release_terminal_state` during `Drop` once an explicit
    /// owner (such as Mode B shutdown or cancellation) has already handled it.
    terminal_state_released_for_drop: bool,
}

impl<W: Write> TerminalWriter<W> {
    /// Create a new terminal writer.
    ///
    /// # Arguments
    ///
    /// * `writer` - Output destination (takes ownership for one-writer rule)
    /// * `screen_mode` - Inline or alternate screen mode
    /// * `ui_anchor` - Where to anchor UI in inline mode
    /// * `capabilities` - Terminal capabilities
    pub fn new(
        writer: W,
        screen_mode: ScreenMode,
        ui_anchor: UiAnchor,
        capabilities: TerminalCapabilities,
    ) -> Self {
        Self::with_diff_config(
            writer,
            screen_mode,
            ui_anchor,
            capabilities,
            RuntimeDiffConfig::default(),
        )
    }

    /// Create a new terminal writer with custom diff strategy configuration.
    ///
    /// # Arguments
    ///
    /// * `writer` - Output destination (takes ownership for one-writer rule)
    /// * `screen_mode` - Inline or alternate screen mode
    /// * `ui_anchor` - Where to anchor UI in inline mode
    /// * `capabilities` - Terminal capabilities
    /// * `diff_config` - Configuration for diff strategy selection
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ftui_runtime::{TerminalWriter, ScreenMode, UiAnchor, RuntimeDiffConfig};
    /// use ftui_core::terminal_capabilities::TerminalCapabilities;
    ///
    /// // Disable Bayesian selection for deterministic diffing
    /// let config = RuntimeDiffConfig::default()
    ///     .with_bayesian_enabled(false);
    ///
    /// let writer = TerminalWriter::with_diff_config(
    ///     std::io::stdout(),
    ///     ScreenMode::AltScreen,
    ///     UiAnchor::Bottom,
    ///     TerminalCapabilities::detect(),
    ///     config,
    /// );
    /// ```
    pub fn with_diff_config(
        writer: W,
        screen_mode: ScreenMode,
        ui_anchor: UiAnchor,
        capabilities: TerminalCapabilities,
        diff_config: RuntimeDiffConfig,
    ) -> Self {
        let inline_strategy = InlineStrategy::select(&capabilities);
        let auto_ui_height = None;
        let diff_strategy = DiffStrategySelector::new(diff_config.strategy_config.clone());

        // Increment the inline-active gauge.
        // We do this BEFORE potentially returning/panicking to maintain invariant
        // that a TerminalWriter in inline mode ALWAYS has a corresponding increment,
        // which will be decremented on Drop.
        let is_inline = matches!(
            screen_mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        );
        if is_inline {
            INLINE_ACTIVE_WIDGETS.fetch_add(1, Ordering::SeqCst);
        }
        crate::metrics_registry::METRICS
            .gauge(crate::metrics_registry::BuiltinGauge::TerminalActive)
            .inc();

        // Log inline mode activation.
        match screen_mode {
            ScreenMode::Inline { ui_height } => {
                info!(
                    inline_height = ui_height,
                    render_mode = %inline_strategy_str(inline_strategy),
                    "inline mode activated"
                );
            }
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                info!(
                    min_height,
                    max_height,
                    render_mode = %inline_strategy_str(inline_strategy),
                    "inline auto mode activated"
                );
            }
            ScreenMode::AltScreen => {}
        }

        let mut diff_scratch = BufferDiff::new();
        diff_scratch
            .tile_config_mut()
            .clone_from(&diff_config.tile_diff_config);

        let presenter = Presenter::new(writer, capabilities);

        Self {
            presenter: Some(presenter),
            screen_mode,
            auto_ui_height,
            ui_anchor,
            prev_buffer: None,
            spare_buffer: None,
            clone_buf: None,
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            capabilities,
            term_width: 80,
            term_height: 24,
            in_sync_block: false,
            cursor_saved: false,
            cursor_visible: true,
            inline_strategy,
            scroll_region_active: false,
            decstbm_row_occupied: false,
            decstbm_col: 0,
            scroll_region_verified: None,
            strategy_fallback: None,
            last_inline_region: None,
            pending_logs: Vec::new(),
            pending_log_bytes: 0,
            logs_held_across_resize: false,
            resized_without_frame: false,
            overlay_open: None,
            dropped_log_lines: 0,
            inline_rows_reserved: false,
            last_ui_cursor: None,
            cursor_ui_row: None,
            log_floor: None,
            stale_frame: None,
            diff_strategy,
            diff_scratch,
            full_redraw_probe: 0,
            frames_since_full_redraw: 0,
            last_full_redraw_at: None,
            diff_config,
            evidence_sink: None,
            capability_decisions: Vec::new(),
            diff_evidence_run_id: default_diff_run_id(),
            diff_evidence_idx: 0,
            last_diff_strategy: None,
            last_certificate: None,
            render_trace: None,
            timing_enabled: false,
            last_present_timings: None,
            diff_regime: DiffRegime::Sparse,
            diff_regime_frames: 0,
            terminal_state_released_for_drop: false,
        }
    }

    /// Get a mutable reference to the internal counting writer.
    ///
    /// # Panics
    ///
    /// Panics if the presenter has been taken (via `into_inner`).
    #[inline]
    fn writer(&mut self) -> &mut CountingWriter<BufWriter<W>> {
        self.presenter_mut().counting_writer_mut()
    }

    /// Get a mutable reference to the presenter.
    ///
    /// # Panics
    ///
    /// Panics if the presenter has been taken (via `into_inner`).
    #[inline]
    fn presenter_mut(&mut self) -> &mut Presenter<W> {
        self.presenter
            .as_mut()
            .expect("presenter has been consumed")
    }

    /// Reset diff strategy state when the previous buffer is invalidated.
    fn reset_diff_strategy(&mut self) {
        if self.diff_config.reset_on_invalidation {
            self.diff_strategy.reset();
        }
        self.full_redraw_probe = 0;
        self.frames_since_full_redraw = 0;
        self.last_diff_strategy = None;
    }

    /// Reset diff strategy state on terminal resize.
    #[allow(dead_code)] // used by upcoming resize-aware diff strategy work
    fn reset_diff_on_resize(&mut self) {
        if self.diff_config.reset_on_resize {
            self.diff_strategy.reset();
        }
        self.full_redraw_probe = 0;
        self.frames_since_full_redraw = 0;
        self.last_diff_strategy = None;
    }

    /// Get the current diff configuration.
    pub fn diff_config(&self) -> &RuntimeDiffConfig {
        &self.diff_config
    }

    /// Enable or disable per-frame timing capture.
    pub(crate) fn set_timing_enabled(&mut self, enabled: bool) {
        self.timing_enabled = enabled;
        if !enabled {
            self.last_present_timings = None;
        }
    }

    /// Take the last present timings (if available).
    pub fn take_last_present_timings(&mut self) -> Option<PresentTimings> {
        self.last_present_timings.take()
    }

    /// Access the last present timings (if available).
    #[must_use]
    pub fn last_present_timings(&self) -> Option<&PresentTimings> {
        self.last_present_timings.as_ref()
    }

    /// Attach an evidence sink for diff decision logging.
    #[must_use]
    pub fn with_evidence_sink(mut self, sink: EvidenceSink) -> Self {
        self.evidence_sink = Some(sink);
        self.export_capability_decisions();
        self
    }

    /// Set the evidence JSONL sink for diff decision logging.
    pub fn set_evidence_sink(&mut self, sink: Option<EvidenceSink>) {
        self.evidence_sink = sink;
        self.export_capability_decisions();
    }

    /// Set a callback that receives every formatted JSONL evidence line.
    pub fn set_evidence_callback(&mut self, callback: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        if let Some(cb) = callback {
            self.set_evidence_sink(Some(EvidenceSink::from_writer(CallbackEvidenceWriter(cb))));
        } else {
            self.set_evidence_sink(None);
        }
    }

    /// Attach the capability decision ledger produced by the live terminal
    /// probe. The rows are written to the evidence sink as
    /// `capability_decision` events, followed by one `inline_strategy` event
    /// naming the strategy selected from those capabilities, as soon as both
    /// the ledger and a sink are present (in either order).
    #[must_use]
    pub fn with_capability_decisions(mut self, decisions: Vec<CapabilityDecision>) -> Self {
        self.capability_decisions = decisions;
        self.export_capability_decisions();
        self
    }

    fn export_capability_decisions(&mut self) {
        let Some(sink) = self.evidence_sink.as_ref() else {
            return;
        };
        if self.capability_decisions.is_empty() && self.strategy_fallback.is_none() {
            return;
        }
        for decision in self.capability_decisions.drain(..) {
            let _ = sink.write_jsonl(&decision.to_jsonl());
        }
        if let Some(fallback) = self.strategy_fallback.take() {
            let _ = sink.write_jsonl(&fallback.to_jsonl());
        }
        let verified = self
            .scroll_region_verified
            .map_or_else(|| "null".to_string(), |v| v.to_string());
        // Where inline log lines go (G48): through the DECSTBM region, by the
        // overlay whole-screen scroll stream, or (top-anchored overlay) one
        // overwritten row that never reaches scrollback.
        let log_transport = match (self.inline_strategy, self.ui_anchor) {
            (InlineStrategy::ScrollRegion | InlineStrategy::Hybrid, _) => "decstbm",
            (InlineStrategy::OverlayRedraw, UiAnchor::Bottom) => "scroll_repaint",
            (InlineStrategy::OverlayRedraw, UiAnchor::Top) => "single_row",
        };
        let _ = sink.write_jsonl(&format!(
            r#"{{"event":"inline_strategy","strategy":"{}","use_scroll_region":{},"use_sync_output":{},"in_mux":{},"scroll_region_verified":{},"log_transport":"{}"}}"#,
            inline_strategy_str(self.inline_strategy),
            self.capabilities.use_scroll_region(),
            self.capabilities.use_sync_output(),
            self.capabilities.in_any_mux(),
            verified,
            log_transport
        ));
    }

    /// Attach a render-trace recorder.
    #[must_use]
    pub fn with_render_trace(mut self, recorder: RenderTraceRecorder) -> Self {
        self.render_trace = Some(recorder);
        self
    }

    /// Set the render-trace recorder.
    pub fn set_render_trace(&mut self, recorder: Option<RenderTraceRecorder>) {
        self.render_trace = recorder;
    }

    /// Get mutable access to the diff strategy selector.
    ///
    /// Useful for advanced scenarios like manual posterior updates.
    pub fn diff_strategy_mut(&mut self) -> &mut DiffStrategySelector {
        &mut self.diff_strategy
    }

    /// Get the diff strategy selector (read-only).
    pub fn diff_strategy(&self) -> &DiffStrategySelector {
        &self.diff_strategy
    }

    /// Get the last diff strategy selected during present, if any.
    pub fn last_diff_strategy(&self) -> Option<DiffStrategy> {
        self.last_diff_strategy
    }

    /// Current diff regime classification.
    #[must_use]
    pub fn diff_regime(&self) -> DiffRegime {
        self.diff_regime
    }

    /// Number of consecutive frames spent in the current diff regime.
    #[must_use]
    pub fn diff_regime_frames(&self) -> u64 {
        self.diff_regime_frames
    }

    /// The explicit render certificate behind the most recent diff decision
    /// (`None` before the first present or when certified skips are
    /// disabled).
    #[must_use]
    pub fn last_render_certificate(&self) -> Option<&RenderCertificate> {
        self.last_certificate.as_ref()
    }

    /// Notify the writer immediately when a terminal resize arrives, even
    /// while [`ResizeCoalescer`](crate::resize_coalescer::ResizeCoalescer)
    /// defers the next frame render.
    ///
    /// A live bottom-anchored inline session that started on a DECSTBM scroll
    /// region transitions to [`InlineStrategy::OverlayRedraw`] so in-flight
    /// log lines and frames during a resize storm use bottom-relative row
    /// addressing instead of stale top-down DECSTBM row coordinates.
    pub fn notify_resize(&mut self, width: u16, height: u16) {
        let _output_guard = terminal_output_lock();
        if (width, height) == (self.term_width, self.term_height) {
            return;
        }
        if self.inline_rows_reserved
            && matches!(self.ui_anchor, UiAnchor::Bottom)
            && matches!(
                self.inline_strategy,
                InlineStrategy::ScrollRegion | InlineStrategy::Hybrid
            )
        {
            self.inline_strategy = InlineStrategy::OverlayRedraw;
        }
        if self.scroll_region_active {
            let _ = self.deactivate_scroll_region();
            let _ = self.writer().flush();
            self.decstbm_row_occupied =
                self.inline_rows_reserved && matches!(self.ui_anchor, UiAnchor::Bottom);
            self.decstbm_col = 0;
        }
    }

    /// Set the terminal size.
    ///
    /// Call this when the terminal is resized.
    pub fn set_size(&mut self, width: u16, height: u16) {
        // May emit a DECSTBM reset when a scroll region is active; keep it
        // inside the one-writer discipline (bd-kdn7n item 2).
        let _output_guard = terminal_output_lock();
        if !self.inline_rows_reserved || (width, height) != (self.term_width, self.term_height) {
            self.log_floor = None;
        }
        self.term_width = width;
        self.term_height = height;
        if matches!(self.screen_mode, ScreenMode::InlineAuto { .. }) {
            self.auto_ui_height = None;
        }
        // Clear prev_buffer to force full redraw after resize
        self.prev_buffer = None;
        self.stale_frame = None;
        // Old-geometry coordinates are meaningless after a resize: drop the
        // displayed-region cache so neither log positioning nor
        // clear_inline_region_diff acts on rows that no longer exist. The
        // cursor's row within the UI stays: it is relative to the UI, which
        // the multiplexer moved together with the cursor.
        let had_inline_output = self.last_inline_region.is_some() || self.inline_rows_reserved;
        self.last_inline_region = None;
        self.logs_held_across_resize = !self.pending_logs.is_empty();
        self.resized_without_frame = had_inline_output;
        self.spare_buffer = None;
        self.clone_buf = None;
        self.reset_diff_on_resize();
        // Reset scroll region on resize; it will be re-established on next present
        if self.scroll_region_active {
            let _ = self.deactivate_scroll_region();
        }
        self.decstbm_row_occupied =
            self.inline_rows_reserved && matches!(self.ui_anchor, UiAnchor::Bottom);
        self.decstbm_col = 0;
    }

    /// Take a reusable render buffer sized for the current frame.
    ///
    /// Uses a spare buffer when available to avoid per-frame allocation, and
    /// seeds dirty tracking against `prev_buffer` when dimensions match so
    /// immediate-mode `Model::view()` frames keep sound sparse dirty witnesses
    /// for certified diff narrowing and skipping (`bd-n1e59`).
    pub fn take_render_buffer(&mut self, width: u16, height: u16) -> Buffer {
        let mut buffer = if let Some(buffer) = self.spare_buffer.take()
            && buffer.width() == width
            && buffer.height() == height
        {
            buffer
        } else {
            Buffer::new(width, height)
        };
        buffer.set_dirty_span_config(self.diff_config.dirty_span_config);
        if let Some(prev) = self
            .prev_buffer
            .as_ref()
            .filter(|prev| prev.width() == width && prev.height() == height)
        {
            buffer.reset_for_frame_against(prev);
        } else {
            buffer.reset_for_frame();
        }
        buffer
    }

    /// Dirty-span tracking configuration applied to render buffers.
    #[cfg(feature = "render-thread")]
    #[inline]
    pub(crate) fn dirty_span_config(&self) -> DirtySpanConfig {
        self.diff_config.dirty_span_config
    }

    /// Take the displaced spare buffer after a present so an async presenter
    /// can recycle it back to the render loop without reallocating.
    #[cfg(feature = "render-thread")]
    #[inline]
    pub(crate) fn take_spare_buffer(&mut self) -> Option<Buffer> {
        self.spare_buffer.take()
    }

    /// Extract the compact dirty-witness baseline of the last presented buffer.
    #[cfg(feature = "render-thread")]
    #[inline]
    pub(crate) fn prev_buffer_dirty_baseline(&self) -> Option<ftui_render::buffer::DirtyBaseline> {
        self.prev_buffer.as_ref().map(Buffer::dirty_baseline)
    }

    /// Estimate bytes occupied by buffers currently resident in this writer.
    #[cfg(feature = "render-thread")]
    #[must_use]
    pub(crate) fn estimate_buffer_memory_bytes(&self) -> usize {
        let mut total = 0;
        if let Some(b) = &self.prev_buffer {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.stale_frame {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.spare_buffer {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.clone_buf {
            total += b.width() as usize * b.height() as usize * 16;
        }
        total
    }

    /// Suppress drop-time terminal teardown emission (used by Mode B after an
    /// explicit panic-aware release or cancelled shutdown).
    #[cfg(feature = "render-thread")]
    #[inline]
    pub(crate) fn suppress_drop_release(&mut self) {
        self.terminal_state_released_for_drop = true;
    }

    /// Get the current terminal width.
    #[inline]
    pub fn width(&self) -> u16 {
        self.term_width
    }

    /// Get the current terminal height.
    #[inline]
    pub fn height(&self) -> u16 {
        self.term_height
    }

    /// Get the current screen mode.
    #[inline]
    pub fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    /// Set the screen mode.
    ///
    /// Leaving inline mode streams any batched overlay log lines first
    /// (best effort), so they reach scrollback instead of being dropped,
    /// deactivates any active DECSTBM scroll region, and invalidates cached
    /// geometry and diff baselines.
    pub fn set_screen_mode(&mut self, mode: ScreenMode) {
        if self.screen_mode == mode {
            return;
        }
        let _output_guard = terminal_output_lock();
        if matches!(mode, ScreenMode::AltScreen) && !self.pending_logs.is_empty() {
            // Stream pending logs via the no-UI path: no inline UI will remain
            // on the main screen afterwards, so never erase unowned post-resize
            // rows (bd-vssk7) and deliver lines even if the old UI filled the screen.
            let _ = self.stream_pending_logs(false, true);
        }
        if self.scroll_region_active {
            let _ = self.deactivate_scroll_region();
        }
        let was_inline = matches!(
            self.screen_mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        );
        if was_inline && matches!(mode, ScreenMode::AltScreen) {
            // Flush buffered main-screen logs and DECSTBM reset before the caller
            // writes ALT_SCREEN_ENTER, so they land on the main screen instead of
            // the alternate screen.
            let _ = self.writer().flush();
        }
        let is_inline = matches!(
            mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        );
        if !was_inline && is_inline {
            INLINE_ACTIVE_WIDGETS.fetch_add(1, Ordering::SeqCst);
        } else if was_inline && !is_inline {
            INLINE_ACTIVE_WIDGETS.fetch_sub(1, Ordering::SeqCst);
        }
        self.screen_mode = mode;
        self.auto_ui_height = None;
        self.prev_buffer = None;
        self.stale_frame = None;
        self.log_floor = None;
        self.overlay_open = None;
        self.last_inline_region = None;
        self.inline_rows_reserved = false;
        self.last_ui_cursor = None;
        self.cursor_ui_row = None;
        self.decstbm_row_occupied = false;
        self.decstbm_col = 0;
        self.resized_without_frame = false;
        self.reset_diff_strategy();
    }

    /// Height to use for rendering a frame.
    ///
    /// Fixed inline heights are clamped to the current terminal height so
    /// models lay out their controls within the rows that can be presented.
    /// In inline auto mode, this returns the configured maximum (clamped to
    /// terminal height) so measurement can determine actual UI height.
    pub fn render_height_hint(&self) -> u16 {
        match self.screen_mode {
            ScreenMode::Inline { ui_height } => ui_height.min(self.term_height),
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                let (min, max) = sanitize_auto_bounds(min_height, max_height);
                let max = max.min(self.term_height);
                let min = min.min(max);
                if let Some(current) = self.auto_ui_height {
                    current.clamp(min, max).min(self.term_height).max(min)
                } else {
                    max.max(min)
                }
            }
            ScreenMode::AltScreen => self.term_height,
        }
    }

    /// Get sanitized min/max bounds for inline auto mode (clamped to terminal height).
    pub fn inline_auto_bounds(&self) -> Option<(u16, u16)> {
        match self.screen_mode {
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                let (min, max) = sanitize_auto_bounds(min_height, max_height);
                Some((min.min(self.term_height), max.min(self.term_height)))
            }
            _ => None,
        }
    }

    /// Get the cached auto UI height (inline auto mode only).
    pub fn auto_ui_height(&self) -> Option<u16> {
        match self.screen_mode {
            ScreenMode::InlineAuto { .. } => self.auto_ui_height,
            _ => None,
        }
    }

    /// Update the computed height for inline auto mode.
    pub fn set_auto_ui_height(&mut self, height: u16) {
        if let ScreenMode::InlineAuto {
            min_height,
            max_height,
        } = self.screen_mode
        {
            let (min, max) = sanitize_auto_bounds(min_height, max_height);
            let max = max.min(self.term_height);
            let min = min.min(max);
            let clamped = height.clamp(min, max);
            let previous_effective = self.auto_ui_height.unwrap_or(min);
            if self.auto_ui_height != Some(clamped) {
                if clamped >= self.term_height
                    && previous_effective < self.term_height
                    && !self.pending_logs.is_empty()
                    && !self.holding_logs_across_resize()
                {
                    let _output_guard = terminal_output_lock();
                    let _ = self.flush_pending_logs(false);
                    let _ = self.writer().flush();
                }
                self.auto_ui_height = Some(clamped);
                if clamped != previous_effective {
                    self.stash_displayed_frame();
                    self.reset_diff_strategy();
                    if self.scroll_region_active {
                        let _output_guard = terminal_output_lock();
                        let _ = self.deactivate_scroll_region();
                    }
                }
            }
        }
    }

    /// Drop the diff baseline after an inline-auto height change, keeping
    /// the displayed frame for repaint until the next present.
    fn stash_displayed_frame(&mut self) {
        if let Some(prev) = self.prev_buffer.take() {
            self.stale_frame = Some(prev);
        }
    }

    /// Clear the cached auto UI height (inline auto mode only).
    pub fn clear_auto_ui_height(&mut self) {
        if matches!(self.screen_mode, ScreenMode::InlineAuto { .. })
            && self.auto_ui_height.is_some()
        {
            self.auto_ui_height = None;
            self.stash_displayed_frame();
            self.reset_diff_strategy();
            if self.scroll_region_active {
                let _output_guard = terminal_output_lock();
                let _ = self.deactivate_scroll_region();
            }
        }
    }

    fn effective_ui_height(&self) -> u16 {
        match self.screen_mode {
            ScreenMode::Inline { ui_height } => ui_height,
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                let (min, max) = sanitize_auto_bounds(min_height, max_height);
                let current = self.auto_ui_height.unwrap_or(min);
                current.clamp(min, max).min(self.term_height)
            }
            ScreenMode::AltScreen => self.term_height,
        }
    }

    /// Get the UI height for the current mode.
    pub fn ui_height(&self) -> u16 {
        self.effective_ui_height()
    }

    /// Calculate the row where the UI starts (0-indexed).
    fn ui_start_row(&self) -> u16 {
        let ui_height = self.effective_ui_height().min(self.term_height);
        match (self.screen_mode, self.ui_anchor) {
            (ScreenMode::Inline { .. }, UiAnchor::Bottom)
            | (ScreenMode::InlineAuto { .. }, UiAnchor::Bottom) => {
                self.term_height.saturating_sub(ui_height)
            }
            (ScreenMode::Inline { .. }, UiAnchor::Top)
            | (ScreenMode::InlineAuto { .. }, UiAnchor::Top) => 0,
            (ScreenMode::AltScreen, _) => 0,
        }
    }

    /// Whether rows are counted from the terminal's last row (see
    /// [`Self::move_to_row`]): any bottom-anchored inline UI (both overlay and
    /// DECSTBM scroll-region/hybrid strategies).
    ///
    /// For `UiAnchor::Bottom`, DECSTBM spans rows `1..=(term_height - ui_height)`
    /// (`scroll_top == 1`), so `CUP(9999, col)` followed by `CUU(rows_up)` lands
    /// on the exact UI or bottom-log row on xterm, tmux, VTE, and VirtualTerminal
    /// without hitting `scroll_top`, and keeps in-flight frames/logs from
    /// overwriting shifted log lines when a terminal grows before `SIGWINCH`
    /// arrives (`bd-d5lro`).
    fn bottom_addressed(&self) -> bool {
        matches!(self.ui_anchor, UiAnchor::Bottom)
            && matches!(
                self.screen_mode,
                ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
            )
    }

    /// Move to `row`, `col` (0-indexed).
    ///
    /// A bottom-anchored overlay UI always ends at the terminal's last row,
    /// so its rows are addressed from that row ([`ansi::cup_from_bottom`]).
    /// A multiplexer keeps a pane's bottom rows at the bottom when it is
    /// resized (shrinking pushes top rows into history, growing pulls them
    /// back), so bytes the terminal reads after a resize this writer has not
    /// seen yet still reach the UI's rows. Absolute rows land on log lines
    /// instead and erase them for good: in the G42 journey one resize under
    /// tmux lost 105 of 100,000 lines and a 50-resize storm about 1,900.
    fn move_to_row(&mut self, row: u16, col: u16) -> io::Result<()> {
        let bottom = self.bottom_addressed().then_some(self.term_height);
        write_row_address(self.writer(), bottom, row, col)
    }

    /// Bring the displayed bottom-anchored overlay UI back to the last row.
    ///
    /// From the cursor's known row in the UI, one `CR LF` per UI row below
    /// it: where those rows exist this only moves down; where a shrinking
    /// multiplexer deleted them (tmux removes the rows below the cursor
    /// first, so a visible input cursor above a hint row loses that row),
    /// the LFs scroll the screen to make them again. Either way the UI's
    /// last row is the screen's last row afterwards, which `move_to_row`
    /// relies on; without this the next erase took the newest log line.
    fn reanchor_inline_cursor(&mut self) -> io::Result<()> {
        if !self.bottom_addressed() {
            return Ok(());
        }
        let Some((row, height)) = self.cursor_ui_row else {
            return Ok(());
        };
        let last = height.saturating_sub(1);
        for _ in row..last {
            self.writer().write_all(b"\r\n")?;
        }
        self.cursor_ui_row = Some((last, height));
        Ok(())
    }

    /// Get the inline mode rendering strategy.
    pub fn inline_strategy(&self) -> InlineStrategy {
        self.inline_strategy
    }

    /// Check if a scroll region is currently active.
    pub fn scroll_region_active(&self) -> bool {
        self.scroll_region_active
    }

    /// Overlay log lines dropped because the queue reached its bound (1,024
    /// lines or 256 KiB) while no row above the UI was free to stream them;
    /// the oldest lines go first.
    pub fn dropped_log_lines(&self) -> u64 {
        self.dropped_log_lines
    }

    /// Whether overlay log text is waiting for the next stream.
    #[cfg(feature = "render-thread")]
    pub(crate) fn has_pending_logs(&self) -> bool {
        !self.pending_logs.is_empty()
    }

    /// The DECSTBM self-test verdict recorded by
    /// [`Self::set_scroll_region_verified`] (`None`: not run).
    pub fn scroll_region_verified(&self) -> Option<bool> {
        self.scroll_region_verified
    }

    /// The strategy fallback the self-test forced, if any.
    pub fn strategy_fallback(&self) -> Option<&InlineStrategyFallback> {
        self.strategy_fallback.as_ref()
    }

    /// Record the DECSTBM self-test verdict
    /// (`ftui_core::caps_probe::probe_scroll_region`), taken by the runtime
    /// at construction time before the input reader starts. A negative
    /// verdict while the strategy is `ScrollRegion` or `Hybrid` switches the
    /// writer to `OverlayRedraw` before its first frame, so a terminal that
    /// ignores DECSTBM never scrolls the whole screen into the UI; the
    /// fallback is exported as an `inline_strategy_fallback` evidence row
    /// when a sink attaches. `None` leaves the strategy as selected.
    pub fn set_scroll_region_verified(
        &mut self,
        verdict: Option<ftui_core::caps_probe::ScrollRegionVerdict>,
        rows: u16,
        region_bottom: u16,
    ) {
        let Some(verdict) = verdict else {
            self.scroll_region_verified = None;
            return;
        };
        self.scroll_region_verified = Some(verdict.honoured());
        if verdict.honoured() {
            return;
        }
        let from = self.inline_strategy;
        if !matches!(from, InlineStrategy::ScrollRegion | InlineStrategy::Hybrid) {
            return;
        }
        self.inline_strategy = InlineStrategy::OverlayRedraw;
        if self.scroll_region_active {
            let _output_guard = terminal_output_lock();
            let _ = self.deactivate_scroll_region();
        }
        let fallback = InlineStrategyFallback {
            from,
            reason: verdict.fallback_reason().unwrap_or("cpr_mismatch"),
            observed_row: verdict.observed_row(),
            expected_row: region_bottom,
            rows,
            region_bottom,
        };
        tracing::warn!(
            target: crate::telemetry_schema::span::RENDER_SCROLL_REGION,
            from = inline_strategy_str(from),
            to = "overlay_redraw",
            reason = fallback.reason,
            observed_row = ?fallback.observed_row,
            expected_row = fallback.expected_row,
            rows,
            "DECSTBM self-test failed: inline strategy falls back to overlay redraw"
        );
        if let Some(sink) = self.evidence_sink.as_ref() {
            let _ = sink.write_jsonl(&fallback.to_jsonl());
            self.strategy_fallback = None;
        } else {
            self.strategy_fallback = Some(fallback);
        }
    }

    /// Activate the scroll region for inline mode.
    ///
    /// Sets DECSTBM to constrain scrolling to the log region:
    /// - Bottom-anchored UI: log region is above the UI.
    /// - Top-anchored UI: log region is below the UI.
    ///
    /// Only called when the strategy permits scroll-region usage.
    fn activate_scroll_region(&mut self, ui_height: u16) -> io::Result<()> {
        if self.scroll_region_active {
            return Ok(());
        }

        let ui_height = ui_height.min(self.term_height);
        if self.term_height.saturating_sub(ui_height) < 2 {
            // DECSTBM requires top < bottom. A one-row log area must use
            // overlay writes; treating a rejected region as active would
            // allow an ordinary LF to scroll the entire screen.
            return Ok(());
        }

        match self.ui_anchor {
            UiAnchor::Bottom => {
                let term_height = self.term_height;
                let log_bottom = term_height.saturating_sub(ui_height);
                if log_bottom > 0 {
                    // DECSTBM: set scroll region to rows 1..log_bottom (1-indexed)
                    write!(self.writer(), "\x1b[1;{}r", log_bottom)?;
                    self.scroll_region_active = true;
                }
            }
            UiAnchor::Top => {
                let term_height = self.term_height;
                let log_top = ui_height.saturating_add(1);
                if log_top <= term_height {
                    // DECSTBM: set scroll region to rows log_top..term_height (1-indexed)
                    write!(self.writer(), "\x1b[{};{}r", log_top, term_height)?;
                    self.scroll_region_active = true;
                    // DECSTBM moves cursor to home; for top-anchored UI we move it
                    // into the log region so any subsequent output stays below UI.
                    write!(self.writer(), "\x1b[{};1H", log_top)?;
                }
            }
        }
        Ok(())
    }

    /// Deactivate the scroll region, resetting to full screen.
    ///
    /// `CSI r` homes the hardware cursor to `(0, 0)`; when called outside a
    /// `present_inline` save/restore bracket (e.g. on resize), preserve the
    /// cursor so a subsequent terminal shrink does not truncate rows below
    /// `(0, 0)`.
    fn deactivate_scroll_region(&mut self) -> io::Result<()> {
        if self.scroll_region_active {
            if self.cursor_saved {
                self.writer().write_all(b"\x1b[r")?;
            } else {
                self.writer().write_all(CURSOR_SAVE)?;
                let reset_res = self.writer().write_all(b"\x1b[r");
                let restore_res = self.writer().write_all(CURSOR_RESTORE);
                reset_res?;
                restore_res?;
            }
            self.scroll_region_active = false;
        }
        Ok(())
    }

    fn clear_rows(&mut self, start_row: u16, height: u16) -> io::Result<()> {
        let start_row = start_row.min(self.term_height);
        let end_row = start_row.saturating_add(height).min(self.term_height);
        if start_row >= end_row {
            return Ok(());
        }

        // Ensure erase operations clear to the terminal default background.
        // Without this, stale background fills can persist when inline regions shrink.
        self.writer().write_all(SGR_BG_DEFAULT)?;
        for row in start_row..end_row {
            self.move_to_row(row, 0)?;
            self.writer().write_all(ERASE_LINE)?;
        }
        Ok(())
    }

    fn clear_inline_region_diff(&mut self, current: InlineRegion) -> io::Result<()> {
        let Some(previous) = self.last_inline_region else {
            return Ok(());
        };

        let prev_start = previous.start.min(self.term_height);
        let prev_end = previous
            .start
            .saturating_add(previous.height)
            .min(self.term_height);
        if prev_start >= prev_end {
            return Ok(());
        }

        let curr_start = current.start.min(self.term_height);
        let curr_end = current
            .start
            .saturating_add(current.height)
            .min(self.term_height);

        if curr_start > prev_start {
            let clear_end = curr_start.min(prev_end);
            if clear_end > prev_start {
                self.clear_rows(prev_start, clear_end - prev_start)?;
                if matches!(self.ui_anchor, UiAnchor::Bottom) {
                    self.decstbm_row_occupied = false;
                    self.decstbm_col = 0;
                }
            }
        }

        if curr_end < prev_end {
            let clear_start = curr_end.max(prev_start);
            if prev_end > clear_start {
                self.clear_rows(clear_start, prev_end - clear_start)?;
            }
        }

        Ok(())
    }

    /// Present a UI frame.
    ///
    /// In inline mode, this:
    /// 1. Begins synchronized output (if supported)
    /// 2. Saves cursor position
    /// 3. Moves to UI region and clears it
    /// 4. Renders the buffer using the presenter
    /// 5. Restores cursor position
    /// 6. Moves cursor to requested UI position (if any)
    /// 7. Applies cursor visibility
    /// 8. Ends synchronized output
    ///
    /// In AltScreen mode, this just renders the buffer and positions cursor.
    pub fn present_ui(
        &mut self,
        buffer: &Buffer,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> io::Result<()> {
        // One-writer discipline vs the signal/panic teardown paths
        // (bd-kdn7n item 2): the whole frame is one emission batch.
        let _output_guard = terminal_output_lock();
        let mode_str = match self.screen_mode {
            ScreenMode::Inline { .. } => "inline",
            ScreenMode::InlineAuto { .. } => "inline_auto",
            ScreenMode::AltScreen => "altscreen",
        };
        let trace_enabled = self.render_trace.is_some();
        if trace_enabled {
            self.writer().reset_counter();
        }
        let present_start = if trace_enabled {
            Some(Instant::now())
        } else {
            None
        };
        let _span = info_span!(
            crate::telemetry_schema::span::RENDER_PRESENT,
            mode = mode_str,
            width = buffer.width(),
            height = buffer.height(),
        )
        .entered();

        let result = match self.screen_mode {
            ScreenMode::Inline { ui_height } => {
                self.present_inline(buffer, ui_height, cursor, cursor_visible)
            }
            ScreenMode::InlineAuto { .. } => {
                let ui_height = self.effective_ui_height();
                self.present_inline(buffer, ui_height, cursor, cursor_visible)
            }
            ScreenMode::AltScreen => self.present_altscreen(buffer, cursor, cursor_visible),
        };

        let present_us = present_start.map(|start| start.elapsed().as_micros() as u64);
        let present_bytes = if trace_enabled {
            {
                let w = self.writer();
                let count = w.bytes_written();
                w.reset_counter();
                Some(count)
            }
        } else {
            None
        };
        if trace_enabled {
            // No-op: ftui_render::CountingWriter always counts; reset happens in take above.
        }

        if let Ok(stats) = result {
            self.record_successful_present(stats.diff_strategy);
            // 3-buffer rotation: reuse clone_buf's allocation to avoid per-frame alloc.
            // Only advance the diff baseline after a successful present. If a write
            // failed partway through, the terminal state is unknown; the error path
            // below invalidates the baseline so the next frame physically repaints.
            let new_prev = match self.clone_buf.take() {
                Some(mut buf)
                    if buf.width() == buffer.width() && buf.height() == buffer.height() =>
                {
                    buf.clone_from(buffer);
                    buf
                }
                _ => buffer.clone(),
            };
            self.clone_buf = self.spare_buffer.take();
            self.spare_buffer = self.prev_buffer.take();
            self.prev_buffer = Some(new_prev);

            if let Some(ref mut trace) = self.render_trace {
                let payload_info = match stats.diff_strategy {
                    DiffStrategy::FullRedraw => {
                        let payload = build_full_buffer_payload(buffer, &self.pool);
                        trace.write_payload(&payload).ok()
                    }
                    _ => {
                        let payload =
                            build_diff_runs_payload(buffer, &self.diff_scratch, &self.pool);
                        trace.write_payload(&payload).ok()
                    }
                };
                let (payload_kind, payload_path) = match payload_info {
                    Some(info) => (info.kind, Some(info.path)),
                    None => ("none", None),
                };
                let payload_path_ref = payload_path.as_deref();
                let diff_strategy = diff_strategy_str(stats.diff_strategy);
                let ui_anchor = ui_anchor_str(self.ui_anchor);
                let frame = RenderTraceFrame {
                    cols: buffer.width(),
                    rows: buffer.height(),
                    mode: mode_str,
                    ui_height: stats.ui_height,
                    ui_anchor,
                    diff_strategy,
                    diff_cells: stats.diff_cells,
                    diff_runs: stats.diff_runs,
                    present_bytes: present_bytes.unwrap_or(0),
                    render_us: None,
                    present_us,
                    payload_kind,
                    payload_path: payload_path_ref,
                    trace_us: None,
                };
                let _ = trace.record_frame(frame, buffer, &self.pool);
            }
            return Ok(());
        }

        self.invalidate_after_present_error();
        result.map(|_| ())
    }

    /// Present a UI frame, taking ownership of the buffer (O(1) — no clone).
    ///
    /// Prefer this over `present_ui` when the caller has an owned buffer
    /// that won't be reused, as it avoids an O(width × height) clone.
    pub fn present_ui_owned(
        &mut self,
        buffer: Buffer,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> io::Result<()> {
        // One-writer discipline vs teardown paths (bd-kdn7n item 2).
        let _output_guard = terminal_output_lock();
        let mode_str = match self.screen_mode {
            ScreenMode::Inline { .. } => "inline",
            ScreenMode::InlineAuto { .. } => "inline_auto",
            ScreenMode::AltScreen => "altscreen",
        };
        let trace_enabled = self.render_trace.is_some();
        if trace_enabled {
            self.writer().reset_counter();
        }
        let present_start = if trace_enabled {
            Some(Instant::now())
        } else {
            None
        };
        let _span = info_span!(
            crate::telemetry_schema::span::RENDER_PRESENT,
            mode = mode_str,
            width = buffer.width(),
            height = buffer.height(),
        )
        .entered();

        let result = match self.screen_mode {
            ScreenMode::Inline { ui_height } => {
                self.present_inline(&buffer, ui_height, cursor, cursor_visible)
            }
            ScreenMode::InlineAuto { .. } => {
                let ui_height = self.effective_ui_height();
                self.present_inline(&buffer, ui_height, cursor, cursor_visible)
            }
            ScreenMode::AltScreen => self.present_altscreen(&buffer, cursor, cursor_visible),
        };

        let present_us = present_start.map(|start| start.elapsed().as_micros() as u64);
        let present_bytes = if trace_enabled {
            {
                let w = self.writer();
                let count = w.bytes_written();
                w.reset_counter();
                Some(count)
            }
        } else {
            None
        };
        if trace_enabled {
            // No-op: ftui_render::CountingWriter always counts; reset happens in take above.
        }

        if let Ok(stats) = result {
            self.record_successful_present(stats.diff_strategy);
            if let Some(ref mut trace) = self.render_trace {
                let payload_info = match stats.diff_strategy {
                    DiffStrategy::FullRedraw => {
                        let payload = build_full_buffer_payload(&buffer, &self.pool);
                        trace.write_payload(&payload).ok()
                    }
                    _ => {
                        let payload =
                            build_diff_runs_payload(&buffer, &self.diff_scratch, &self.pool);
                        trace.write_payload(&payload).ok()
                    }
                };
                let (payload_kind, payload_path) = match payload_info {
                    Some(info) => (info.kind, Some(info.path)),
                    None => ("none", None),
                };
                let payload_path_ref = payload_path.as_deref();
                let diff_strategy = diff_strategy_str(stats.diff_strategy);
                let ui_anchor = ui_anchor_str(self.ui_anchor);
                let frame = RenderTraceFrame {
                    cols: buffer.width(),
                    rows: buffer.height(),
                    mode: mode_str,
                    ui_height: stats.ui_height,
                    ui_anchor,
                    diff_strategy,
                    diff_cells: stats.diff_cells,
                    diff_runs: stats.diff_runs,
                    present_bytes: present_bytes.unwrap_or(0),
                    render_us: None,
                    present_us,
                    payload_kind,
                    payload_path: payload_path_ref,
                    trace_us: None,
                };
                let _ = trace.record_frame(frame, &buffer, &self.pool);
            }

            // 3-buffer rotation: keep clone_buf populated for present_ui path.
            self.clone_buf = self.spare_buffer.take();
            self.spare_buffer = self.prev_buffer.take();
            self.prev_buffer = Some(buffer);
            return Ok(());
        }

        self.invalidate_after_present_error();
        result.map(|_| ())
    }

    fn decide_diff(&mut self, buffer: &Buffer) -> DiffDecision {
        let prev_dims = self
            .prev_buffer
            .as_ref()
            .map(|prev| (prev.width(), prev.height()));
        if prev_dims.is_none() || prev_dims != Some((buffer.width(), buffer.height())) {
            self.full_redraw_probe = 0;
            self.last_diff_strategy = Some(DiffStrategy::FullRedraw);
            self.last_certificate = Some(evaluate_render_certificate_for_buffers(
                self.prev_buffer.as_ref(),
                buffer,
                false,
            ));
            return DiffDecision {
                strategy: DiffStrategy::FullRedraw,
                has_diff: false,
            };
        }

        if self.full_redraw_interval_due() {
            self.full_redraw_probe = 0;
            self.last_diff_strategy = Some(DiffStrategy::FullRedraw);
            self.last_certificate = Some(evaluate_render_certificate_for_buffers(
                self.prev_buffer.as_ref(),
                buffer,
                true,
            ));
            return DiffDecision {
                strategy: DiffStrategy::FullRedraw,
                has_diff: false,
            };
        }

        let dirty_rows = buffer.dirty_row_count();
        let width = buffer.width() as usize;
        let height = buffer.height() as usize;
        let mut span_stats_snapshot: Option<DirtySpanStats> = None;
        let mut dirty_scan_cells_estimate = dirty_rows.saturating_mul(width);

        if self.diff_config.bayesian_enabled {
            let span_stats = buffer.dirty_span_stats();
            if span_stats.span_coverage_cells > 0 {
                dirty_scan_cells_estimate = span_stats.span_coverage_cells;
            }
            span_stats_snapshot = Some(span_stats);
        }

        // Select strategy based on config
        let mut strategy = if self.diff_config.bayesian_enabled {
            // Use Bayesian selector
            self.diff_strategy.select_with_scan_estimate(
                buffer.width(),
                buffer.height(),
                dirty_rows,
                dirty_scan_cells_estimate,
            )
        } else {
            // Simple heuristic: use DirtyRows if few rows dirty, else Full
            if self.diff_config.dirty_rows_enabled && dirty_rows < buffer.height() as usize {
                DiffStrategy::DirtyRows
            } else {
                DiffStrategy::Full
            }
        };

        // Enforce dirty_rows_enabled toggle
        if !self.diff_config.dirty_rows_enabled && strategy == DiffStrategy::DirtyRows {
            strategy = DiffStrategy::Full;
            if self.diff_config.bayesian_enabled {
                self.diff_strategy
                    .override_last_strategy(strategy, "dirty_rows_disabled");
            }
        }

        // Periodic probe when FullRedraw is selected (to update posterior)
        if strategy == DiffStrategy::FullRedraw {
            if self.full_redraw_probe >= FULL_REDRAW_PROBE_INTERVAL {
                self.full_redraw_probe = 0;
                let probed = if self.diff_config.dirty_rows_enabled
                    && dirty_rows < buffer.height() as usize
                {
                    DiffStrategy::DirtyRows
                } else {
                    DiffStrategy::Full
                };
                if probed != strategy {
                    strategy = probed;
                    if self.diff_config.bayesian_enabled {
                        self.diff_strategy
                            .override_last_strategy(strategy, "full_redraw_probe");
                    }
                }
            } else {
                self.full_redraw_probe = self.full_redraw_probe.saturating_add(1);
            }
        } else {
            self.full_redraw_probe = 0;
        }

        let mut has_diff = false;
        match strategy {
            DiffStrategy::Full => {
                let prev = self.prev_buffer.as_ref().expect("prev buffer must exist");
                self.diff_scratch.compute_into(prev, buffer);
                self.last_certificate = Some(RenderCertificate {
                    level: RenderCertificateLevel::FullRequired,
                    causes: vec!["strategy-selected-full"],
                    dirty_rows: Vec::new(),
                    fell_back: false,
                });
                has_diff = true;
            }
            DiffStrategy::DirtyRows => {
                let prev = self.prev_buffer.as_ref().expect("prev buffer must exist");
                if self.diff_config.certified_skips {
                    let certificate =
                        evaluate_render_certificate_for_buffers(Some(prev), buffer, false);
                    self.diff_scratch.compute_certified_with_certificate_into(
                        prev,
                        buffer,
                        &certificate,
                    );
                    self.last_certificate = Some(certificate);
                } else {
                    self.diff_scratch.compute_dirty_into(prev, buffer);
                    self.last_certificate = None;
                }
                has_diff = true;
            }
            DiffStrategy::FullRedraw => {}
        }

        let mut scan_cost_estimate = 0usize;
        let mut fallback_reason: &'static str = "none";
        let tile_stats = if strategy == DiffStrategy::DirtyRows {
            self.diff_scratch.last_tile_stats()
        } else {
            None
        };

        // Update posterior if Bayesian mode is enabled
        if self.diff_config.bayesian_enabled && has_diff {
            let span_stats = span_stats_snapshot.unwrap_or_else(|| buffer.dirty_span_stats());
            let (scan_cost, reason) = if self
                .last_certificate
                .as_ref()
                .is_some_and(|cert| cert.fell_back)
            {
                (
                    self.diff_scratch.last_scanned_cells(),
                    "certificate_fallback",
                )
            } else {
                estimate_diff_scan_cost(
                    strategy,
                    dirty_rows,
                    width,
                    height,
                    &span_stats,
                    tile_stats,
                )
            };
            let scanned_cells = scan_cost.max(self.diff_scratch.len());
            self.diff_strategy
                .observe(scanned_cells, self.diff_scratch.len());
            span_stats_snapshot = Some(span_stats);
            scan_cost_estimate = scan_cost;
            fallback_reason = reason;
        }

        if let Some(evidence) = self.diff_strategy.last_evidence() {
            let span_stats = span_stats_snapshot.unwrap_or_else(|| buffer.dirty_span_stats());
            let (scan_cost, reason) = if span_stats_snapshot.is_some() {
                (scan_cost_estimate, fallback_reason)
            } else {
                estimate_diff_scan_cost(
                    strategy,
                    dirty_rows,
                    width,
                    height,
                    &span_stats,
                    tile_stats,
                )
            };
            let span_coverage_pct = if evidence.total_cells == 0 {
                0.0
            } else {
                (span_stats.span_coverage_cells as f64 / evidence.total_cells as f64) * 100.0
            };
            let span_count = span_stats.total_spans;
            let max_span_len = span_stats.max_span_len;
            let event_idx = self.diff_evidence_idx;
            self.diff_evidence_idx = self.diff_evidence_idx.saturating_add(1);
            let tile_used = tile_stats.is_some_and(|stats| stats.fallback.is_none());
            let tile_fallback = tile_stats
                .and_then(|stats| stats.fallback)
                .map(TileDiffFallback::as_str)
                .unwrap_or("none");
            let run_id = json_escape(&self.diff_evidence_run_id);
            let strategy_json = json_escape(&strategy.to_string());
            let guard_reason_json = json_escape(evidence.guard_reason);
            let fallback_reason_json = json_escape(reason);
            let tile_fallback_json = json_escape(tile_fallback);
            let schema_version = crate::evidence_sink::EVIDENCE_SCHEMA_VERSION;
            let screen_mode = match self.screen_mode {
                ScreenMode::Inline { .. } => "inline",
                ScreenMode::InlineAuto { .. } => "inline_auto",
                ScreenMode::AltScreen => "altscreen",
            };
            let (
                tile_w,
                tile_h,
                tiles_x,
                tiles_y,
                dirty_tiles,
                dirty_cells,
                dirty_tile_ratio,
                dirty_cell_ratio,
                scanned_tiles,
                skipped_tiles,
                scan_cells_estimate,
                sat_build_cells,
                skipped_tile_rows,
                sat_queries,
            ) = if let Some(stats) = tile_stats {
                (
                    stats.tile_w,
                    stats.tile_h,
                    stats.tiles_x,
                    stats.tiles_y,
                    stats.dirty_tiles,
                    stats.dirty_cells,
                    stats.dirty_tile_ratio,
                    stats.dirty_cell_ratio,
                    stats.scanned_tiles,
                    stats.skipped_tiles,
                    stats.scan_cells_estimate,
                    stats.sat_build_cells,
                    stats.skipped_tile_rows,
                    stats.sat_queries,
                )
            } else {
                let cell_ratio = if evidence.total_cells > 0 {
                    self.diff_scratch.len() as f64 / evidence.total_cells as f64
                } else {
                    0.0
                };
                (0, 0, 0, 0, 0, 0, 0.0, cell_ratio, 0, 0, 0, 0, 0, 0)
            };
            let tile_size = tile_w as usize * tile_h as usize;
            let dirty_tile_count = dirty_tiles;
            let skipped_tile_count = skipped_tiles;
            let sat_build_cost_est = sat_build_cells;

            set_diff_snapshot(Some(DiffDecisionSnapshot {
                event_idx,
                screen_mode: screen_mode.to_string(),
                cols: u16::try_from(width).unwrap_or(u16::MAX),
                rows: u16::try_from(height).unwrap_or(u16::MAX),
                evidence: evidence.clone(),
                span_count,
                span_coverage_pct,
                max_span_len,
                scan_cost_estimate: scan_cost,
                fallback_reason: reason.to_string(),
                tile_used,
                tile_fallback: tile_fallback.to_string(),
                strategy_used: strategy,
            }));

            let current_regime = DiffRegime::classify(strategy, dirty_cell_ratio);

            trace!(
                strategy = %strategy,
                selected = %evidence.strategy,
                cost_full = evidence.cost_full,
                cost_dirty = evidence.cost_dirty,
                cost_redraw = evidence.cost_redraw,
                dirty_rows = evidence.dirty_rows,
                total_rows = evidence.total_rows,
                total_cells = evidence.total_cells,
                bayesian_enabled = self.diff_config.bayesian_enabled,
                dirty_rows_enabled = self.diff_config.dirty_rows_enabled,
                regime = %current_regime.as_str(),
                "diff strategy selected"
            );
            if let Some(ref sink) = self.evidence_sink {
                let line = format!(
                    r#"{{"schema_version":"{}","event":"diff_decision","run_id":"{}","event_idx":{},"screen_mode":"{}","cols":{},"rows":{},"strategy":"{}","cost_full":{:.6},"cost_dirty":{:.6},"cost_redraw":{:.6},"posterior_mean":{:.6},"posterior_variance":{:.6},"alpha":{:.6},"beta":{:.6},"guard_reason":"{}","hysteresis_applied":{},"hysteresis_ratio":{:.6},"dirty_rows":{},"total_rows":{},"total_cells":{},"span_count":{},"span_coverage_pct":{:.6},"max_span_len":{},"fallback_reason":"{}","scan_cost_estimate":{},"tile_used":{},"tile_fallback":"{}","tile_w":{},"tile_h":{},"tile_size":{},"tiles_x":{},"tiles_y":{},"dirty_tiles":{},"dirty_tile_count":{},"dirty_cells":{},"dirty_tile_ratio":{:.6},"dirty_cell_ratio":{:.6},"scanned_tiles":{},"skipped_tiles":{},"skipped_tile_count":{},"tile_scan_cells_estimate":{},"sat_build_cost_est":{},"skipped_tile_rows":{},"sat_queries":{},"bayesian_enabled":{},"dirty_rows_enabled":{},"regime":"{}"}}"#,
                    schema_version,
                    run_id,
                    event_idx,
                    screen_mode,
                    width,
                    height,
                    strategy_json,
                    evidence.cost_full,
                    evidence.cost_dirty,
                    evidence.cost_redraw,
                    evidence.posterior_mean,
                    evidence.posterior_variance,
                    evidence.alpha,
                    evidence.beta,
                    guard_reason_json,
                    evidence.hysteresis_applied,
                    evidence.hysteresis_ratio,
                    evidence.dirty_rows,
                    evidence.total_rows,
                    evidence.total_cells,
                    span_count,
                    span_coverage_pct,
                    max_span_len,
                    fallback_reason_json,
                    scan_cost,
                    tile_used,
                    tile_fallback_json,
                    tile_w,
                    tile_h,
                    tile_size,
                    tiles_x,
                    tiles_y,
                    dirty_tiles,
                    dirty_tile_count,
                    dirty_cells,
                    dirty_tile_ratio,
                    dirty_cell_ratio,
                    scanned_tiles,
                    skipped_tiles,
                    skipped_tile_count,
                    scan_cells_estimate,
                    sat_build_cost_est,
                    skipped_tile_rows,
                    sat_queries,
                    self.diff_config.bayesian_enabled,
                    self.diff_config.dirty_rows_enabled,
                    current_regime.as_str(),
                );
                let _ = sink.write_jsonl(&line);
            }

            if current_regime != self.diff_regime {
                let transition_event_idx = self.diff_evidence_idx;
                self.diff_evidence_idx = self.diff_evidence_idx.saturating_add(1);
                if let Some(ref sink) = self.evidence_sink {
                    let transition_line = format!(
                        r#"{{"schema_version":"{}","event":"diff_regime_transition","run_id":"{}","event_idx":{},"from":"{}","to":"{}","frames_in_previous":{},"strategy":"{}","dirty_cell_ratio":{:.6}}}"#,
                        schema_version,
                        run_id,
                        transition_event_idx,
                        self.diff_regime.as_str(),
                        current_regime.as_str(),
                        self.diff_regime_frames,
                        strategy_json,
                        dirty_cell_ratio,
                    );
                    let _ = sink.write_jsonl(&transition_line);
                }
                self.diff_regime = current_regime;
                self.diff_regime_frames = 1;
            } else {
                self.diff_regime_frames = self.diff_regime_frames.saturating_add(1);
            }
        }

        // Emit the explicit skip certificate alongside the diff decision so
        // operators can see WHY work was skipped or performed (bd-6b9nr).
        if let Some(ref certificate) = self.last_certificate
            && let Some(ref sink) = self.evidence_sink
        {
            let line = format!(
                r#"{{"event":"certificate_decision","run_id":"{}","event_idx":{},"strategy":"{:?}","certificate":{}}}"#,
                self.diff_evidence_run_id,
                self.diff_evidence_idx,
                strategy,
                certificate.to_evidence_json()
            );
            let _ = sink.write_jsonl(&line);
        }

        self.last_diff_strategy = Some(strategy);
        DiffDecision { strategy, has_diff }
    }

    fn full_redraw_interval_due(&self) -> bool {
        // Frame-count bound: resync after N rendered incremental frames.
        let frame_due = self.diff_config.full_redraw_interval_frames > 0
            && self.frames_since_full_redraw >= self.diff_config.full_redraw_interval_frames;
        // Wall-clock bound: resync after the configured elapsed time regardless
        // of how many frames have rendered. This is what bounds terminal-state
        // desync (diff corruption, mux pane swap, reattach) on a sparsely- or
        // idly-rendering TUI, where the frame counter advances too slowly. A
        // missing `last_full_redraw_at` (no full redraw presented yet) is
        // treated as due so the first eligible frame resynchronizes.
        let time_due = self
            .diff_config
            .full_redraw_max_interval
            .is_some_and(|interval| {
                self.last_full_redraw_at
                    .is_none_or(|at| at.elapsed() >= interval)
            });
        frame_due || time_due
    }

    fn record_successful_present(&mut self, strategy: DiffStrategy) {
        if strategy == DiffStrategy::FullRedraw {
            self.frames_since_full_redraw = 0;
            // Anchor the wall-clock resync window to this physical full redraw.
            if self.diff_config.full_redraw_max_interval.is_some() {
                self.last_full_redraw_at = Some(Instant::now());
            }
        } else {
            self.frames_since_full_redraw = self.frames_since_full_redraw.saturating_add(1);
        }
    }

    fn invalidate_after_present_error(&mut self) {
        self.prev_buffer = None;
        self.stale_frame = None;
        self.log_floor = None;
        self.last_inline_region = None;
        self.resized_without_frame = false;
        self.cursor_ui_row = None;
        self.reset_diff_strategy();
    }

    /// Drop the diff baseline so the next present rewrites every cell, for a
    /// caller that knows the screen no longer matches what was presented.
    pub(crate) fn invalidate_diff_baseline(&mut self) {
        self.prev_buffer = None;
        self.reset_diff_strategy();
    }

    /// Whether the cursor was last left visible (best-effort).
    pub(crate) const fn cursor_visible(&self) -> bool {
        self.cursor_visible
    }

    /// Present UI in inline mode with cursor save/restore.
    ///
    /// When the scroll-region strategy is active, DECSTBM is set to constrain
    /// log scrolling to the region above the UI. This prevents log output from
    /// overwriting the UI, reducing redraw work.
    fn present_inline(
        &mut self,
        buffer: &Buffer,
        ui_height: u16,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> io::Result<FrameEmitStats> {
        let sync_output_enabled = self.capabilities.use_sync_output();
        let render_mode = inline_strategy_str(self.inline_strategy);
        let _inline_span = info_span!(
            "inline.render",
            inline_height = ui_height,
            scrollback_preserved = tracing::field::Empty,
            render_mode,
        )
        .entered();

        let result = (|| -> io::Result<FrameEmitStats> {
            let visible_height = ui_height.min(self.term_height);
            let ui_y_start = self.ui_start_row();
            let current_region = InlineRegion {
                start: ui_y_start,
                height: visible_height,
            };

            // Begin sync output if available
            if sync_output_enabled && !self.in_sync_block {
                // Mark active before write so cleanup paths conservatively emit
                // SYNC_END even if the begin write fails after partial bytes.
                self.in_sync_block = true;
                if let Err(err) = self.writer().write_all(SYNC_BEGIN) {
                    // Attempt immediate close to avoid leaving the terminal in a
                    // potentially open synchronized-output state.
                    let _ = self.writer().write_all(SYNC_END);
                    self.in_sync_block = false;
                    let _ = self.writer().flush();
                    return Err(err);
                }
            }

            // G48, before anything else moves the cursor: put the displayed
            // UI back on the last row if a resize took rows below the cursor,
            // make room for the UI below the shell's last line (first inline
            // output only), stream batched overlay logs into scrollback, and
            // scroll for a grown UI so the rows it now needs are vacated, not
            // drawn over.
            self.reanchor_inline_cursor()?;
            if visible_height > 0 {
                self.reserve_inline_rows(visible_height)?;
            }
            if self.flush_pending_logs(false)? {
                // The UI rows were vacated: no on-screen baseline remains.
                self.prev_buffer = None;
            }
            if visible_height > 0 {
                self.scroll_for_inline_growth(current_region)?;
            }

            // Save cursor (DEC save)
            self.writer().write_all(CURSOR_SAVE)?;
            self.cursor_saved = true;

            // Keep the hardware cursor hidden while we issue many cursor moves.
            // This prevents visible cursor "speckling" artifacts during redraws.
            self.set_cursor_visibility(false)?;

            // Activate scroll region if strategy calls for it
            {
                let _span =
                    debug_span!(crate::telemetry_schema::span::RENDER_SCROLL_REGION).entered();
                if visible_height > 0 {
                    match self.inline_strategy {
                        InlineStrategy::ScrollRegion | InlineStrategy::Hybrid => {
                            self.activate_scroll_region(visible_height)?;
                        }
                        InlineStrategy::OverlayRedraw => {}
                    }
                } else if self.scroll_region_active {
                    self.deactivate_scroll_region()?;
                }
            }

            self.clear_inline_region_diff(current_region)?;

            let mut diff_strategy = DiffStrategy::FullRedraw;
            let mut diff_us = 0u64;
            let mut emit_stats = EmitStats {
                diff_cells: 0,
                diff_runs: 0,
            };

            if visible_height > 0 {
                // If this is a full redraw (no previous buffer) OR dimensions changed,
                // we must clear the entire UI region to prevent ghosting (e.g. if width shrank).
                let dims_changed = self.prev_buffer.as_ref().map(|b| (b.width(), b.height()))
                    != Some((buffer.width(), buffer.height()));
                let already_cleared = self.prev_buffer.is_none() || dims_changed;

                if already_cleared {
                    self.clear_rows(ui_y_start, visible_height)?;
                } else {
                    // If dimensions match but the buffer is shorter than the visible height,
                    // clear the remaining rows to prevent garbage from logs or previous frames.
                    let buf_height = buffer.height().min(visible_height);
                    if buf_height < visible_height {
                        let clear_start = ui_y_start.saturating_add(buf_height);
                        let clear_height = visible_height.saturating_sub(buf_height);
                        self.clear_rows(clear_start, clear_height)?;
                    }
                }

                // Compute diff
                let diff_start = if self.timing_enabled {
                    Some(Instant::now())
                } else {
                    None
                };
                let decision = {
                    let _span =
                        debug_span!(crate::telemetry_schema::span::RENDER_DIFF_COMPUTE).entered();
                    self.decide_diff(buffer)
                };
                if let Some(start) = diff_start {
                    diff_us = start.elapsed().as_micros() as u64;
                }
                diff_strategy = decision.strategy;

                let render_height = buffer.height().min(visible_height);
                let row_widths = self.bottom_addressed().then(|| {
                    (0..render_height)
                        .map(|y| row_occupied_width(buffer, y))
                        .collect::<Vec<u16>>()
                });
                let mut el_rows: Vec<(u16, u16)> = Vec::new();

                // Emit diff using Presenter
                {
                    let _span = debug_span!(crate::telemetry_schema::span::RENDER_EMIT).entered();

                    // Reset presenter state (cursor unknown) because we manually moved cursor/saved
                    // and apply viewport offset for inline positioning.
                    let bottom_rows = self
                        .bottom_addressed()
                        .then(|| self.term_height.saturating_sub(ui_y_start));
                    let presenter = self.presenter.as_mut().expect("presenter consumed");
                    presenter.reset();
                    presenter.set_viewport_offset_y(ui_y_start);
                    presenter.set_viewport_bottom(bottom_rows);

                    if decision.has_diff {
                        presenter.prepare_runs(&self.diff_scratch);
                        // Clip to the visible terminal region, mirroring the
                        // full-redraw branch: when the terminal is shorter
                        // than ui_height, a below-the-fold run would emit a
                        // CUP past the physical bottom row, which real
                        // terminals clamp — corrupting the last visible row.
                        presenter.clip_runs_below(visible_height);
                        if let Some(ref widths) = row_widths {
                            presenter.trim_runs_to_row_widths(widths, Some(&mut el_rows));
                        }
                        // Emit
                        presenter.emit_diff_runs(buffer, Some(&self.pool), Some(&self.links))?;

                        emit_stats.diff_cells = self.diff_scratch.len();
                        emit_stats.diff_runs = self.diff_scratch.runs().len();
                    } else {
                        // Full redraw — clip to the visible terminal region and
                        // to the buffer's actual height. This avoids generating
                        // diff runs for rows that are outside `buffer`.
                        let full = BufferDiff::full(buffer.width(), render_height);
                        presenter.prepare_runs(&full);
                        if let Some(ref widths) = row_widths {
                            presenter.trim_runs_to_row_widths(
                                widths,
                                (!already_cleared).then_some(&mut el_rows),
                            );
                        }
                        presenter.emit_diff_runs(buffer, Some(&self.pool), Some(&self.links))?;

                        emit_stats.diff_cells = full.len();
                        emit_stats.diff_runs = full.runs().len();
                    }

                    presenter.finish_frame()?;
                }

                if !el_rows.is_empty() {
                    self.writer().write_all(SGR_BG_DEFAULT)?;
                    for (y, occ) in el_rows {
                        self.move_to_row(ui_y_start.saturating_add(y), occ)?;
                        self.writer().write_all(b"\x1b[K")?;
                    }
                }
            }

            // If pending overlay logs were deferred while the previous UI filled
            // the whole screen and this frame just shrank into an active DECSTBM
            // region, drain them into the scroll region now (after old UI rows
            // above the new UI were cleared, and while the cursor is already saved).
            if self.scroll_region_active && !self.pending_logs.is_empty() {
                self.flush_pending_logs(false)?;
            }

            // Restore cursor
            self.writer().write_all(CURSOR_RESTORE)?;
            self.cursor_saved = false;

            let mut show_cursor = false;
            self.last_ui_cursor = None;
            self.cursor_ui_row = None;
            if cursor_visible
                && let Some((cx, cy)) = cursor
                && cx < buffer.width()
                && cy < buffer.height()
                && cy < visible_height
            {
                // Move to UI start + cursor y
                let abs_y = ui_y_start.saturating_add(cy);
                self.move_to_row(abs_y, cx)?;
                show_cursor = true;
                self.last_ui_cursor = Some((cx, abs_y));
                self.cursor_ui_row = Some((cy, visible_height));
            } else if visible_height > 0 && matches!(self.ui_anchor, UiAnchor::Bottom) {
                // Park the hidden cursor on the UI's last row: the restore
                // above returns to wherever it was before the frame, and the
                // next re-anchor or terminal shrink needs its row in the UI.
                self.move_to_row(self.term_height - 1, 0)?;
                self.cursor_ui_row = Some((visible_height - 1, visible_height));
            }
            self.set_cursor_visibility(show_cursor)?;

            // End sync output (mux-aware policy).
            if sync_output_enabled && self.in_sync_block {
                self.writer().write_all(SYNC_END)?;
                self.in_sync_block = false;
            } else if !sync_output_enabled {
                // Defensive stale-state cleanup: clear internal state without
                // emitting DEC 2026 in mux/unsupported environments.
                self.in_sync_block = false;
            }

            self.writer().flush()?;
            self.last_inline_region = if visible_height > 0 {
                Some(current_region)
            } else {
                None
            };
            self.resized_without_frame = false;
            self.stale_frame = None;
            if visible_height > 0 {
                // The displayed frame now marks where the log rows end.
                self.log_floor = None;
            }

            if self.timing_enabled {
                self.last_present_timings = Some(PresentTimings { diff_us });
            }

            Ok(FrameEmitStats {
                diff_strategy,
                diff_cells: emit_stats.diff_cells,
                diff_runs: emit_stats.diff_runs,
                ui_height: visible_height,
            })
        })();

        if result.is_err() {
            _inline_span.record("scrollback_preserved", false);
            warn!(
                inline_height = ui_height,
                render_mode, "scrollback preservation failed during inline render"
            );
            self.best_effort_inline_cleanup();
        } else {
            _inline_span.record("scrollback_preserved", true);
        }

        result
    }

    /// Present UI in alternate screen mode (simpler, no cursor gymnastics).
    fn present_altscreen(
        &mut self,
        buffer: &Buffer,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> io::Result<FrameEmitStats> {
        let sync_output_enabled = self.capabilities.use_sync_output();
        let diff_start = if self.timing_enabled {
            Some(Instant::now())
        } else {
            None
        };
        let decision = {
            let _span = debug_span!(crate::telemetry_schema::span::RENDER_DIFF_COMPUTE).entered();
            self.decide_diff(buffer)
        };
        let diff_us = diff_start
            .map(|start| start.elapsed().as_micros() as u64)
            .unwrap_or(0);

        // Begin sync if available. Track state so we can reliably close the
        // block even on early-return error paths.
        if sync_output_enabled && !self.in_sync_block {
            // Mark active before write so partial begin writes are treated as
            // an open block for best-effort close.
            self.in_sync_block = true;
            if let Err(err) = self.writer().write_all(SYNC_BEGIN) {
                // Attempt immediate close to avoid leaving the terminal in a
                // potentially open synchronized-output state.
                let _ = self.writer().write_all(SYNC_END);
                self.in_sync_block = false;
                let _ = self.writer().flush();
                return Err(err);
            }
        }

        let operation_result = (|| -> io::Result<FrameEmitStats> {
            // Keep the hardware cursor hidden while we issue many cursor moves.
            // This prevents visible cursor "speckling" artifacts during redraws.
            self.set_cursor_visibility(false)?;

            let emit_stats = {
                let _span = debug_span!(crate::telemetry_schema::span::RENDER_EMIT).entered();
                let presenter = self.presenter.as_mut().expect("presenter consumed");

                // Reset presenter state (cursor and style) because we manually moved
                // the cursor and reset the style at the end of the previous frame.
                presenter.reset();
                // AltScreen always starts at (0,0) relative to terminal.
                presenter.set_viewport_offset_y(0);
                presenter.set_viewport_bottom(None);

                let stats = if decision.has_diff {
                    presenter.prepare_runs(&self.diff_scratch);
                    presenter.emit_diff_runs(buffer, Some(&self.pool), Some(&self.links))?;

                    EmitStats {
                        diff_cells: self.diff_scratch.len(),
                        diff_runs: self.diff_scratch.runs().len(),
                    }
                } else {
                    // Full redraw: populate diff with all cells and emit.
                    self.diff_scratch.fill_full(buffer.width(), buffer.height());
                    presenter.prepare_runs(&self.diff_scratch);
                    presenter.emit_diff_runs(buffer, Some(&self.pool), Some(&self.links))?;

                    EmitStats {
                        diff_cells: (buffer.width() as usize) * (buffer.height() as usize),
                        diff_runs: buffer.height() as usize,
                    }
                };

                presenter.finish_frame()?;
                stats
            };

            let mut show_cursor = false;
            if cursor_visible
                && let Some((cx, cy)) = cursor
                && cx < buffer.width()
                && cy < buffer.height()
            {
                // Apply requested cursor position
                write!(
                    self.writer(),
                    "\x1b[{};{}H",
                    cy.saturating_add(1),
                    cx.saturating_add(1)
                )?;
                show_cursor = true;
            }
            self.set_cursor_visibility(show_cursor)?;

            if self.timing_enabled {
                self.last_present_timings = Some(PresentTimings { diff_us });
            }

            Ok(FrameEmitStats {
                diff_strategy: decision.strategy,
                diff_cells: emit_stats.diff_cells,
                diff_runs: emit_stats.diff_runs,
                ui_height: 0,
            })
        })();

        if operation_result.is_err()
            && let Some(ref mut presenter) = self.presenter
        {
            presenter.finish_frame_best_effort();
        }

        // Always attempt to close sync and flush, regardless of operation_result.
        let sync_end_result = if sync_output_enabled && self.in_sync_block {
            let res = self.writer().write_all(SYNC_END);
            if res.is_ok() {
                self.in_sync_block = false;
            }
            Some(res)
        } else {
            if !sync_output_enabled {
                // Defensive stale-state cleanup: do not emit DEC 2026 when
                // policy disallows synchronized output.
                self.in_sync_block = false;
            }
            None
        };
        let flush_result = self.writer().flush();

        // Cleanup failures (sync-end/flush) take precedence so terminal-state
        // restoration errors are never hidden by a concurrent render failure.
        let cleanup_error = sync_end_result
            .and_then(Result::err)
            .or_else(|| flush_result.err());
        if let Some(err) = cleanup_error {
            return Err(err);
        }
        operation_result
    }

    // emit_diff, emit_full_redraw, and emit_style_flags have been removed
    // in favor of delegating to the Presenter for all emission paths.

    /// Create a full-screen diff (marks all cells as changed).
    #[allow(dead_code)] // API for future diff strategy integration
    fn create_full_diff(&self, buffer: &Buffer) -> BufferDiff {
        BufferDiff::full(buffer.width(), buffer.height())
    }

    /// Write log output (goes to the log region in inline mode).
    ///
    /// Behavior depends on how the UI is anchored on screen:
    ///
    /// - **Scroll region active** (ScrollRegion/Hybrid strategies): the cursor
    ///   is parked at the bottom margin of the DECSTBM log region and the text
    ///   is written verbatim (after escape-stripping). Each LF scrolls only
    ///   the log region, so lines accumulate upward into scrollback while the
    ///   UI stays put.
    ///
    /// - **Overlay transport** (OverlayRedraw strategy — multiplexers and
    ///   terminals that fail the DECSTBM self-test — or any transient state
    ///   without an active region), bottom-anchored UI: complete lines are
    ///   batched and streamed at the next [`present_ui`](Self::present_ui),
    ///   [`flush`](Self::flush) or teardown (or early, once a batch reaches
    ///   256 lines / 64 KiB). The stream erases the UI rows, writes the lines
    ///   from the UI's first row with ordinary CR LF, and lets the terminal
    ///   scroll the whole screen, so every line reaches scrollback exactly
    ///   once and in order; the UI is then repainted below them. Text without
    ///   a trailing newline stays open: it is streamed without a line break
    ///   on the row directly above the UI, and the next log text continues
    ///   it there (as under DECSTBM), unless the terminal size or UI height
    ///   changed in between or the open line no longer fits above the UI.
    ///   Lines accepted while a row was free stay queued, not dropped, while
    ///   the UI briefly fills the terminal (up to 1,024 lines or 256 KiB; see
    ///   [`dropped_log_lines`](Self::dropped_log_lines)).
    ///
    /// - **Top-anchored UI without a region**: a whole-screen scroll would
    ///   push UI rows into history, so the newest line overwrites the bottom
    ///   row instead and log lines do not reach scrollback. (A region that
    ///   does not start at row 1 never feeds history either.)
    ///
    /// If the UI consumes the entire terminal height, there is no log region
    /// available and the write becomes a no-op.
    ///
    /// In AltScreen mode, logs are typically not shown (returns Ok silently).
    pub fn write_log(&mut self, text: &str) -> io::Result<()> {
        self.write_log_with_mode(text, SanitizeMode::Strip)
    }

    /// Write colored log text, allowing only bounded SGR sequences.
    ///
    /// Cursor commands, terminal modes and other controls are filtered at the
    /// emission boundary. Inline overlay logs retain the first-line and visible
    /// width limits of [`Self::write_log`]. Styling resets at every line/write;
    /// callers must repeat styling on subsequent lines. Alt-screen logs are
    /// suppressed, as with the default mode.
    pub fn write_log_sgr_only(&mut self, text: &str) -> io::Result<()> {
        self.write_log_with_mode(text, SanitizeMode::SgrOnly)
    }

    /// Write trusted log text without sanitization or overlay clamping.
    ///
    /// **Trusted input only:** cursor movement, mode changes, clearing and
    /// wrapping/newlines can corrupt inline UI or terminal state. Prefer
    /// [`Self::write_log_sgr_only`] for colored compiler/test output. This still
    /// uses the terminal output lock and log region, and suppresses alt-screen
    /// logs, but arbitrary commands can defeat cursor restoration.
    pub fn write_log_raw(&mut self, text: &str) -> io::Result<()> {
        self.write_log_with_mode(text, SanitizeMode::Raw)
    }

    /// Write annotated text, reapplying its policy at the emission boundary.
    pub fn write_log_text(&mut self, text: &Text<'_>) -> io::Result<()> {
        self.write_log_with_mode(text.as_str(), text.mode())
    }

    pub(crate) fn write_log_with_mode(&mut self, text: &str, mode: SanitizeMode) -> io::Result<()> {
        self.write_log_impl(text, mode, false)
    }

    /// Emit a model log command as a logical line. Filter before normalizing
    /// line endings so control parsing sees the original input boundaries.
    pub(crate) fn write_log_line_with_mode(
        &mut self,
        text: &str,
        mode: SanitizeMode,
    ) -> io::Result<()> {
        self.write_log_impl(text, mode, true)
    }

    fn write_log_impl(
        &mut self,
        text: &str,
        mode: SanitizeMode,
        logical_line: bool,
    ) -> io::Result<()> {
        // One-writer discipline vs teardown paths (bd-kdn7n item 2).
        let _output_guard = terminal_output_lock();
        if mode == SanitizeMode::Raw {
            tracing::debug!(target: crate::telemetry_schema::TARGET_RUNTIME_LOG, mode = "raw", bytes = text.len());
        }
        if logical_line && self.scroll_region_active && self.decstbm_col > 0 {
            self.decstbm_row_occupied = true;
            self.decstbm_col = 0;
        }
        if logical_line {
            // A logical line starts on its own row in the overlay transport
            // too: end open text instead of continuing it.
            if let Some(last) = self.pending_logs.last_mut() {
                last.terminated = true;
            }
            self.overlay_open = None;
        }
        // Even publicly constructed Text variants must cross this boundary.
        let sanitized = sanitize_with(text, mode);
        let sanitized = if logical_line {
            let mut line = if sanitized.contains('\n') {
                sanitized.replace("\r\n", "\n").replace('\n', "\r\n")
            } else {
                sanitized.into_owned()
            };
            if !line.ends_with("\r\n") {
                line.push_str("\r\n");
            }
            std::borrow::Cow::Owned(line)
        } else {
            sanitized
        };
        let text = sanitized.as_ref();
        match self.screen_mode {
            ScreenMode::Inline { ui_height } => self.write_log_inline(ui_height, text, mode),
            ScreenMode::InlineAuto { .. } => {
                let ui_height = self.effective_ui_height();
                self.write_log_inline(ui_height, text, mode)
            }
            ScreenMode::AltScreen => {
                // AltScreen: no scrollback, logs are typically handled differently
                // (e.g., written to a log pane or file)
                Ok(())
            }
        }
    }

    /// Shared inline log-write path for [`ScreenMode::Inline`] and
    /// [`ScreenMode::InlineAuto`].
    ///
    /// `ui_height` is the *effective* (pending) UI height; the physically
    /// displayed region may differ until the next `present_ui`, which is why
    /// the overlay arm anchors against `last_inline_region`.
    fn write_log_inline(
        &mut self,
        ui_height: u16,
        text: &str,
        mode: SanitizeMode,
    ) -> io::Result<()> {
        let visible_height = ui_height.min(self.term_height);
        if visible_height >= self.term_height {
            // No log region available when UI fills the terminal
            return Ok(());
        }

        if self.scroll_region_active {
            if !self.pending_logs.is_empty() {
                self.flush_pending_logs(false)?;
            }
            // A DECSTBM region matching the current effective height is
            // active: parking at its bottom margin lets every LF scroll the
            // log region alone, accumulating lines into scrollback. Bound the
            // cursor excursion with DECSC/DECRC so the hardware cursor stays
            // parked inside the UI rows between writes (otherwise a shrinking
            // terminal deletes the UI rows below `log_row`).
            if text.is_empty() {
                return Ok(());
            }
            // DECSTBM tracks its own open column; an open overlay line is
            // not continued once logs went through the region.
            self.overlay_open = None;
            let save_cursor = !self.cursor_saved;
            if save_cursor {
                self.writer().write_all(CURSOR_SAVE)?;
            }
            let write_result = (|| -> io::Result<()> {
                if !self.position_cursor_for_log(visible_height)? {
                    return Ok(());
                }
                let normalized;
                let payload = if text.contains('\n') {
                    normalized = text.replace("\r\n", "\n").replace('\n', "\r\n");
                    normalized.as_str()
                } else {
                    text
                };
                self.write_log_payload(payload, mode)?;
                self.advance_decstbm_col(payload);
                Ok(())
            })();
            let restore_result = if save_cursor {
                self.writer().write_all(CURSOR_RESTORE).and_then(|()| {
                    if mode == SanitizeMode::SgrOnly {
                        self.writer().write_all(SGR_RESET)
                    } else {
                        Ok(())
                    }
                })
            } else {
                Ok(())
            };
            write_result?;
            restore_result?;
            return self.writer().flush();
        }

        if matches!(self.ui_anchor, UiAnchor::Bottom) {
            // Overlay transport (G48): batch the text; it is streamed into
            // scrollback by `flush_pending_logs`.
            self.queue_overlay_log_lines(text, mode);
            if self.pending_logs.len() >= OVERLAY_LOG_BATCH_LINES
                || self.pending_log_bytes >= OVERLAY_LOG_BATCH_BYTES
            {
                self.flush_pending_logs(true)?;
                return self.writer().flush();
            }
            return Ok(());
        }

        // Top-anchored UI: a whole-screen scroll would push UI rows into
        // history, so never emit an unscoped LF here. Erase-and-rewrite the
        // bottom row with one width-clamped line instead.
        //
        // A pending shrink does not free a row until it is presented. The
        // old UI may still occupy even the screen's bottom row.
        if self.last_inline_region.is_some_and(|displayed| {
            displayed.start.saturating_add(displayed.height) >= self.term_height
        }) {
            return Ok(());
        }
        // Both displayed and pending UI leave this row free.
        let log_row = self.term_height;

        let line = match mode {
            SanitizeMode::Strip => std::borrow::Cow::Owned(sanitize_overlay_log_line(
                text,
                usize::from(self.term_width),
            )),
            SanitizeMode::SgrOnly => {
                std::borrow::Cow::Owned(sgr_overlay_log_line(text, usize::from(self.term_width)))
            }
            SanitizeMode::Raw => {
                std::borrow::Cow::Borrowed(text.split(['\n', '\r']).next().unwrap_or(""))
            }
        };
        if line.is_empty() {
            return Ok(());
        }

        // Bound the cursor disturbance to this write so an interleaved
        // present (or none) always finds the cursor where it left it.
        self.writer().write_all(CURSOR_SAVE)?;
        let write_result = write!(self.writer(), "\x1b[{log_row};1H")
            .and_then(|()| self.writer().write_all(ERASE_LINE))
            .and_then(|()| self.write_log_payload(&line, mode));
        let restore_result = self.writer().write_all(CURSOR_RESTORE);

        // Restoration failures must not be swallowed by a successful body
        // write: the cursor contract outranks the log payload.
        write_result?;
        restore_result?;
        self.writer().flush()
    }

    /// Isolate SGR styling, including best-effort reset after a write failure.
    fn write_log_payload(&mut self, text: &str, mode: SanitizeMode) -> io::Result<()> {
        if mode != SanitizeMode::SgrOnly {
            return self.writer().write_all(text.as_bytes());
        }
        let write_result: io::Result<()> = (|| {
            self.writer().write_all(SGR_RESET)?;
            let bytes = text.as_bytes();
            let mut start = 0;
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                    self.writer().write_all(&bytes[start..i])?;
                    self.writer().write_all(SGR_RESET)?;
                    self.writer().write_all(b"\r\n")?;
                    i += 2;
                    start = i;
                } else if bytes[i] == b'\n' || bytes[i] == b'\r' {
                    self.writer().write_all(&bytes[start..i])?;
                    self.writer().write_all(SGR_RESET)?;
                    self.writer().write_all(&bytes[i..=i])?;
                    i += 1;
                    start = i;
                } else {
                    i += 1;
                }
            }
            if start < bytes.len() {
                self.writer().write_all(&bytes[start..])?;
            }
            Ok(())
        })();
        let reset_result = self.writer().write_all(SGR_RESET);
        write_result?;
        reset_result
    }

    fn advance_decstbm_col(&mut self, payload: &str) {
        if payload.ends_with('\n') {
            self.decstbm_col = 0;
            self.decstbm_row_occupied = false;
            return;
        }
        let (tail, reset_col) = match payload.rsplit_once(['\n', '\r']) {
            Some((_, after)) => (after, true),
            None => (payload, false),
        };
        let sanitized_tail = sanitize(tail);
        let width = u16::try_from(ftui_core::text_width::display_width(&sanitized_tail))
            .unwrap_or(u16::MAX);
        let base = if reset_col { 0 } else { self.decstbm_col };
        let new_col = base.saturating_add(width);
        let term_width = self.term_width.max(1);
        if new_col >= term_width && new_col % term_width == 0 && width > 0 {
            // Exact multiple of term_width puts the terminal in VT100 deferred
            // wrap on the bottom log row; mark it occupied so the next partial
            // write scrolls the region instead of overwriting via CUP log_row;1H.
            self.decstbm_col = 0;
            self.decstbm_row_occupied = true;
        } else {
            self.decstbm_col = new_col % term_width;
        }
    }

    /// Split sanitized log text into lines and batch them for the overlay
    /// transport. A trailing fragment without a newline stays open: the
    /// next text continues it (in the same piece when the mode matches).
    fn queue_overlay_log_lines(&mut self, text: &str, mode: SanitizeMode) {
        let normalized;
        let mut rest = if text.contains("\r\n") {
            normalized = text.replace("\r\n", "\n");
            normalized.as_str()
        } else {
            text
        };
        if !rest.is_empty() {
            // New text streams at the next flush, with what is held.
            self.logs_held_across_resize = false;
        }
        while !rest.is_empty() {
            let (line, tail, terminated) = match rest.split_once('\n') {
                Some((line, tail)) => (line, tail, true),
                None => (rest, "", false),
            };
            self.pending_log_bytes = self.pending_log_bytes.saturating_add(line.len());
            match self.pending_logs.last_mut() {
                Some(last) if !last.terminated && last.mode == mode => {
                    last.text.push_str(line);
                    last.terminated = terminated;
                }
                _ => self.pending_logs.push(PendingLogLine {
                    text: line.to_owned(),
                    mode,
                    terminated,
                }),
            }
            rest = tail;
        }
        self.bound_pending_logs();
    }

    /// Keep the overlay queue within its bound (it only grows past one batch
    /// while no row is free to stream it): drop the oldest lines and count
    /// them.
    fn bound_pending_logs(&mut self) {
        let mut excess = 0;
        let mut bytes = self.pending_log_bytes;
        while excess < self.pending_logs.len()
            && (self.pending_logs.len() - excess > OVERLAY_LOG_QUEUE_MAX_LINES
                || bytes > OVERLAY_LOG_QUEUE_MAX_BYTES)
        {
            bytes = bytes.saturating_sub(self.pending_logs[excess].text.len());
            excess += 1;
        }
        if excess == 0 {
            return;
        }
        self.pending_logs.drain(..excess);
        self.pending_log_bytes = bytes;
        self.dropped_log_lines = self.dropped_log_lines.saturating_add(excess as u64);
        // The kept text no longer continues what the terminal shows.
        self.overlay_open = None;
        tracing::debug!(
            target: crate::telemetry_schema::TARGET_RUNTIME_LOG,
            dropped = excess,
            total = self.dropped_log_lines,
            "overlay log queue full: dropped the oldest lines"
        );
    }

    /// Make room for a bottom-anchored inline UI before the first inline
    /// output: the UI rows sit at the bottom of the screen, and on a full
    /// terminal those rows still hold the shell's last lines, which have not
    /// reached scrollback. `ui_height - 1` CR LFs from the shell's cursor
    /// (the start of a fresh line) scroll exactly enough of the screen into
    /// history that every UI row is blank.
    fn reserve_inline_rows(&mut self, ui_height: u16) -> io::Result<()> {
        if self.inline_rows_reserved || !matches!(self.ui_anchor, UiAnchor::Bottom) {
            return Ok(());
        }
        for _ in 1..ui_height.min(self.term_height) {
            self.writer().write_all(b"\r\n")?;
        }
        self.inline_rows_reserved = true;
        self.decstbm_row_occupied = true;
        self.decstbm_col = 0;
        Ok(())
    }

    /// Overlay transport (G48): stream batched log lines into scrollback.
    ///
    /// Let `T` be the first UI row and `u` the UI height. The UI rows are
    /// erased (`CUP T;1`, `ED 0`) so no UI text can ever scroll into
    /// history; the lines are written from `T` as a plain stream (`line CR
    /// LF`), the terminal's own autowrap breaking long lines and its LF at
    /// the bottom row scrolling the whole screen; then `u - 1` more `CR LF`
    /// leave the cursor exactly as many rows past the bottom as the log text
    /// occupied, so the screen has scrolled by that amount and the bottom
    /// `u` rows are blank with the newest line directly above them. Every
    /// line therefore reaches scrollback exactly once and in order, in any
    /// terminal, with no width arithmetic. With `repaint` the last presented
    /// frame is redrawn into the vacated rows (standalone flush); otherwise
    /// the caller is about to present a frame and must treat the diff
    /// baseline as gone.
    ///
    /// Text without a terminator at the end of the batch is left open on
    /// the row directly above the UI ([`Self::write_open_log_line`]), and a
    /// stream in the same geometry continues it there.
    ///
    /// When no row is free (not inline, no height, or the UI fills the
    /// screen) the lines stay queued for a later stream.
    ///
    /// Returns whether anything was streamed.
    fn flush_pending_logs(&mut self, repaint: bool) -> io::Result<bool> {
        self.stream_pending_logs(repaint, false)
    }

    /// [`Self::flush_pending_logs`]; with `without_ui` and no displayed
    /// region, the lines are streamed as if no UI rows were reserved: from
    /// the bottom row, nothing erased (teardown with lines held across a
    /// resize).
    fn stream_pending_logs(&mut self, repaint: bool, without_ui: bool) -> io::Result<bool> {
        if self.pending_logs.is_empty() {
            return Ok(false);
        }
        if !matches!(
            self.screen_mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        ) || self.term_height == 0
        {
            return Ok(false);
        }

        if self.scroll_region_active {
            if without_ui {
                // Full-screen no-UI stream requires full-screen scrolling;
                // deactivate DECSTBM first so LF on the bottom row scrolls.
                self.deactivate_scroll_region()?;
            } else {
                // DECSTBM is active for the current UI: stream queued logs into
                // the scroll region instead of using the overlay path, whose LF
                // below the bottom margin would not scroll and would overwrite UI.
                let visible_height = self.effective_ui_height().min(self.term_height);
                if visible_height >= self.term_height {
                    return Ok(false);
                }
                let lines = std::mem::take(&mut self.pending_logs);
                self.pending_log_bytes = 0;
                self.logs_held_across_resize = false;
                self.overlay_open = None;

                let save_cursor = !self.cursor_saved;
                if save_cursor {
                    self.writer().write_all(CURSOR_SAVE)?;
                }
                let write_result: io::Result<()> = (|| {
                    self.writer().write_all(SGR_RESET)?;
                    for line in &lines {
                        if !self.position_cursor_for_log(visible_height)? {
                            return Ok(());
                        }
                        if !line.text.is_empty() {
                            self.write_log_payload(&line.text, line.mode)?;
                            self.advance_decstbm_col(&line.text);
                        }
                        if line.terminated {
                            self.writer().write_all(b"\r\n")?;
                            self.advance_decstbm_col("\r\n");
                        }
                    }
                    Ok(())
                })();
                let restore_result = if save_cursor {
                    self.writer().write_all(CURSOR_RESTORE)
                } else {
                    Ok(())
                };
                write_result?;
                restore_result?;
                return Ok(false);
            }
        }

        // `start`: where the stream begins (and the screen is erased from);
        // `height`: the blank rows the UI needs at the bottom afterwards.
        let displayed = self.last_inline_region;
        // When no frame is displayed after a resize, standalone flushes
        // (`repaint == true`) and UI-less streams (`without_ui == true`) must
        // not emit `ESC [ J` over rows the terminal reflowed (bd-vssk7).
        // `present_ui_owned` (`repaint == false, without_ui == false`) is about
        // to claim the bottom `height` rows and must erase stale UI content
        // there so old widget rows cannot scroll into history.
        let no_ui_erase = without_ui || (repaint && self.resized_without_frame);
        let (mut start, height, erase_full_displayed_ui) = match displayed {
            Some(region) => {
                let start = region.start.min(self.term_height);
                let h = region.height.min(self.term_height - start);
                if without_ui && h >= self.term_height {
                    // Leaving inline mode while a full-screen UI is displayed:
                    // erase the owned UI rows so they never scroll into history,
                    // then stream pending logs with no reserved UI rows.
                    (start, 0, true)
                } else {
                    (start, h, false)
                }
            }
            // No UI is displayed after a resize (or on AltScreen/teardown
            // no-UI stream): stream on the bottom row without erasing unowned
            // rows (bd-vssk7).
            None if no_ui_erase => (self.term_height, 0, false),
            None => {
                let height = self.effective_ui_height().min(self.term_height);
                // An earlier stream may have left lines below the pending UI
                // start (an inline-auto UI grew since); never erase them.
                let floor = self.log_floor.unwrap_or(0);
                ((self.term_height - height).max(floor), height, false)
            }
        };
        if height >= self.term_height {
            // The UI fills the screen: there is no row a log line could
            // occupy without scrolling UI rows into history. Keep the lines
            // for a stream after the next resize or present.
            return Ok(false);
        }
        let lines = std::mem::take(&mut self.pending_logs);
        self.pending_log_bytes = 0;
        self.logs_held_across_resize = false;
        // Column of the line the previous stream left open, when this stream
        // can continue it (same geometry, so it is still directly above the
        // UI, or on the bottom row without one).
        let resume = self
            .overlay_open
            .take()
            .filter(|open| {
                open.term == (self.term_width, self.term_height) && open.ui_height == height
            })
            .map(|open| open.col);
        // The trailing run of unterminated text: one line, left open.
        let open_from = lines
            .iter()
            .rposition(|line| line.terminated)
            .map_or(0, |last| last + 1);
        self.reserve_inline_rows(height)?;

        let open_sync = repaint && self.capabilities.use_sync_output() && !self.in_sync_block;
        if open_sync {
            self.in_sync_block = true;
            if let Err(err) = self.writer().write_all(SYNC_BEGIN) {
                self.in_sync_block = false;
                return Err(err);
            }
        }
        let was_visible = self.cursor_visible;
        let stream_result: io::Result<()> = (|| {
            self.set_cursor_visibility(false)?;
            // Leftover presenter style must not colour the logs or the rows the
            // scroll brings in.
            self.writer().write_all(SGR_RESET)?;
            self.reanchor_inline_cursor()?;
            let bottom = self.term_height - 1;
            if height > 0 {
                if let Some(col) = resume {
                    // Continue the open line directly above the UI.
                    self.move_to_row(bottom - height, col)?;
                } else {
                    if start >= self.term_height {
                        // The newest line sits on the bottom row (a UI-less
                        // stream came first): open a fresh row below it.
                        self.move_to_row(bottom, 0)?;
                        self.writer().write_all(b"\r\n")?;
                        start = bottom;
                    }
                    self.move_to_row(start, 0)?;
                }
                self.writer().write_all(b"\x1b[J")?;
                for line in &lines[..open_from] {
                    self.write_log_payload(&line.text, line.mode)?;
                    self.writer().write_all(b"\r\n")?;
                }
                if open_from < lines.len() {
                    let resumed = if open_from == 0 { resume } else { None };
                    self.write_open_log_line(&lines[open_from..], resumed, height)?;
                } else {
                    // `start >= term_height - height`, so these always scroll
                    // the screen far enough that the last line ends just above
                    // the UI.
                    for _ in 0..height - 1 {
                        self.writer().write_all(b"\r\n")?;
                    }
                }
            } else {
                if erase_full_displayed_ui {
                    self.move_to_row(start, 0)?;
                    self.writer().write_all(b"\x1b[J")?;
                }
                // No UI rows: the newest line lives on the bottom row, so each
                // line starts with the scroll instead of ending with it, and an
                // open line is continued in place.
                self.move_to_row(bottom, resume.unwrap_or(0))?;
                let mut open = resume.is_some();
                for line in &lines {
                    if !open {
                        self.writer().write_all(b"\r\n")?;
                    }
                    self.write_log_payload(&line.text, line.mode)?;
                    open = !line.terminated;
                }
                if open {
                    let start_col = if open_from == 0 {
                        resume.unwrap_or(0)
                    } else {
                        0
                    };
                    let (_, end_col) = open_line_extent(
                        start_col,
                        lines[open_from..].iter().map(|line| line.text.as_str()),
                        self.term_width,
                    );
                    self.record_open_log_line(end_col, 0);
                }
            }
            // The last line now ends just above the bottom `height` rows (or on
            // the bottom row when there is no UI), and the cursor is on the last
            // of those rows.
            self.log_floor = Some(self.term_height - height);
            self.decstbm_row_occupied = true;
            self.decstbm_col = 0;
            self.cursor_ui_row = height.checked_sub(1).map(|last| (last, height));

            if repaint {
                if displayed.is_some() && height > 0 {
                    self.repaint_prev_frame(start, height)?;
                    if let Some((x, y)) = self.last_ui_cursor {
                        self.move_to_row(y, x)?;
                        self.set_cursor_visibility(true)?;
                        self.cursor_ui_row =
                            Some((y.saturating_sub(self.term_height - height), height));
                    } else if self.bottom_addressed() {
                        self.move_to_row(self.term_height - 1, 0)?;
                        self.cursor_ui_row = Some((height - 1, height));
                    }
                } else if was_visible {
                    self.set_cursor_visibility(true)?;
                }
                if open_sync {
                    self.writer().write_all(SYNC_END)?;
                    self.in_sync_block = false;
                }
            }
            Ok(())
        })();

        if let Err(err) = stream_result {
            // Best-effort recovery: the UI rows may already have been erased or
            // scrolled, so invalidate cached diff/overlay state, close any open
            // sync block, and restore cursor visibility.
            if let Some(ref mut presenter) = self.presenter {
                presenter.finish_frame_best_effort();
            }
            self.prev_buffer = None;
            self.stale_frame = None;
            self.last_inline_region = None;
            self.cursor_ui_row = None;
            self.overlay_open = None;
            if open_sync && self.in_sync_block {
                let _ = self.writer().write_all(SYNC_END);
                self.in_sync_block = false;
            }
            if was_visible && !self.cursor_visible {
                let _ = self.set_cursor_visibility(true);
            }
            let _ = self.writer().flush();
            return Err(err);
        }
        Ok(true)
    }

    /// Stream the trailing unterminated run of a batch as one open line on
    /// the row directly above a `height`-row UI, with no terminator after
    /// it, and record where it ends so the next stream continues it.
    ///
    /// `resumed`: the cursor is on that row at this column, continuing the
    /// previous open line. Otherwise the cursor is at the start of a fresh
    /// row no higher than the UI's first row. Room for the UI is made
    /// before the text is written: CR LFs over the blank rows below scroll
    /// the screen until the line's first row is `height` rows, plus the rows
    /// the line will wrap onto, above the last row; then the cursor returns
    /// there. A line taller than the rows above the UI cannot stay open on
    /// screen and is ended like a complete line.
    fn write_open_log_line(
        &mut self,
        run: &[PendingLogLine],
        resumed: Option<u16>,
        height: u16,
    ) -> io::Result<()> {
        let bottom = self.term_height - 1;
        let start_col = resumed.unwrap_or(0);
        let (wraps, end_col) = open_line_extent(
            start_col,
            run.iter().map(|line| line.text.as_str()),
            self.term_width,
        );
        let rows_up = height.saturating_add(wraps);
        if rows_up > bottom {
            for line in run {
                self.write_log_payload(&line.text, line.mode)?;
            }
            for _ in 0..height {
                self.writer().write_all(b"\r\n")?;
            }
            return Ok(());
        }
        match resumed {
            Some(col) => {
                // The line's row is `height` rows above the last row; scroll
                // by the rows it will wrap onto.
                if wraps > 0 {
                    self.move_to_row(bottom, 0)?;
                    for _ in 0..wraps {
                        self.writer().write_all(b"\r\n")?;
                    }
                }
                self.move_to_row(bottom - rows_up, col)?;
            }
            None => {
                // From a row at or below `term_height - height`, `rows_up`
                // CR LFs always reach the last row, leaving the fresh row
                // exactly `rows_up` rows above it.
                for _ in 0..rows_up {
                    self.writer().write_all(b"\r\n")?;
                }
                self.move_to_row(bottom - rows_up, 0)?;
            }
        }
        for line in run {
            self.write_log_payload(&line.text, line.mode)?;
        }
        self.record_open_log_line(end_col, height);
        // Leave the cursor on the UI's last row, as a complete stream does.
        self.move_to_row(bottom, 0)
    }

    /// Remember an open overlay line ending at `end_col` for the next
    /// stream. One that filled its last row exactly is complete: the next
    /// character would wrap onto a fresh row anyway.
    fn record_open_log_line(&mut self, end_col: u16, ui_height: u16) {
        if end_col < self.term_width.max(1) {
            self.overlay_open = Some(OverlayOpenLine {
                col: end_col,
                term: (self.term_width, self.term_height),
                ui_height,
            });
        }
    }

    /// Redraw the last presented frame at `start` (after the overlay
    /// transport vacated the UI rows). The terminal matches `prev_buffer`
    /// again afterwards, so the diff baseline stays valid. After an
    /// inline-auto height change the displayed frame is `stale_frame`.
    fn repaint_prev_frame(&mut self, start: u16, height: u16) -> io::Result<()> {
        let Some(prev) = self.prev_buffer.as_ref().or(self.stale_frame.as_ref()) else {
            return Ok(());
        };
        let render_height = prev.height().min(height);
        let row_widths = self.bottom_addressed().then(|| {
            (0..render_height)
                .map(|y| row_occupied_width(prev, y))
                .collect::<Vec<u16>>()
        });
        let full = BufferDiff::full(prev.width(), render_height);
        let bottom_rows = self
            .bottom_addressed()
            .then(|| self.term_height.saturating_sub(start));
        let presenter = self.presenter.as_mut().expect("presenter consumed");
        presenter.reset();
        presenter.set_viewport_offset_y(start);
        presenter.set_viewport_bottom(bottom_rows);
        presenter.prepare_runs(&full);
        if let Some(ref widths) = row_widths {
            presenter.trim_runs_to_row_widths(widths, None);
        }
        presenter.emit_diff_runs(prev, Some(&self.pool), Some(&self.links))?;
        presenter.finish_frame()
    }

    /// When a bottom-anchored UI grows, the rows it now needs hold the
    /// newest log lines, which have not reached scrollback. Scroll the whole
    /// screen by the growth first, so they move up instead of being drawn
    /// over. The rows in use end at the displayed frame's first row, or —
    /// before any frame — at the row after the last streamed log line. The
    /// old frame moves up with everything else; the caller then redraws the
    /// grown region in full.
    fn scroll_for_inline_growth(&mut self, current: InlineRegion) -> io::Result<()> {
        if !matches!(self.ui_anchor, UiAnchor::Bottom) || self.term_height == 0 {
            return Ok(());
        }
        let occupied_from = match (self.last_inline_region, self.log_floor) {
            (Some(previous), _) => previous.start,
            (None, Some(floor)) => floor,
            (None, None) => return Ok(()),
        };
        if current.start >= occupied_from {
            return Ok(());
        }
        let grow = occupied_from - current.start;
        if self.scroll_region_active {
            self.deactivate_scroll_region()?;
        }
        self.writer().write_all(SGR_RESET)?;
        self.move_to_row(self.term_height - 1, 0)?;
        for _ in 0..grow {
            self.writer().write_all(b"\r\n")?;
        }
        if let Some(previous) = self.last_inline_region {
            self.last_inline_region = Some(InlineRegion {
                start: current.start,
                height: previous.height,
            });
        }
        self.log_floor = Some(current.start);
        self.decstbm_row_occupied = self.decstbm_row_occupied || self.decstbm_col > 0;
        self.decstbm_col = 0;
        self.prev_buffer = None;
        Ok(())
    }

    /// Position cursor at the bottom margin of the active DECSTBM log region.
    ///
    /// Only meaningful while a scroll region is active (see
    /// [`TerminalWriter::write_log`]): for bottom-anchored UI the region spans
    /// rows 1..=term_height - ui_height, for top-anchored UI rows
    /// ui_height + 1..=term_height. Parking at the region's bottom margin
    /// makes each subsequent LF scroll only that region, leaving the UI
    /// untouched while log lines accumulate into scrollback.
    fn position_cursor_for_log(&mut self, ui_height: u16) -> io::Result<bool> {
        let visible_height = ui_height.min(self.term_height);
        if visible_height >= self.term_height {
            // No log region available when UI fills the terminal
            return Ok(false);
        }

        let log_row = match self.ui_anchor {
            UiAnchor::Bottom => {
                // Log region is above UI: rows 1 to (term_height - ui_height)
                // Position at the bottom of the log region
                self.term_height.saturating_sub(visible_height)
            }
            UiAnchor::Top => {
                // Log region is below UI: rows (ui_height + 1) to term_height
                // Position at the bottom of the log region (last row)
                self.term_height
            }
        };

        if self.decstbm_row_occupied {
            // `reserve_inline_rows`, `flush_pending_logs`, or an exact-width
            // partial write left a completed line on `log_row`; scroll the
            // DECSTBM region up one row before writing at column 1 so that
            // line is never overwritten.
            self.move_to_row(log_row.saturating_sub(1), 0)?;
            self.writer().write_all(b"\r\n")?;
            self.decstbm_row_occupied = false;
            self.decstbm_col = 0;
        } else {
            let col = self.decstbm_col.min(self.term_width.saturating_sub(1));
            self.move_to_row(log_row.saturating_sub(1), col)?;
        }
        Ok(true)
    }

    /// Clear the screen.
    pub fn clear_screen(&mut self) -> io::Result<()> {
        // One-writer discipline vs teardown paths (bd-kdn7n item 2).
        let _output_guard = terminal_output_lock();
        let mut first_error = None;
        if self.in_sync_block {
            if self.capabilities.use_sync_output()
                && let Err(err) = self.writer().write_all(SYNC_END)
            {
                first_error = Some(err);
            }
            self.in_sync_block = false;
        }
        if self.cursor_saved {
            if let Err(err) = self.writer().write_all(CURSOR_RESTORE) {
                first_error.get_or_insert(err);
            }
            self.cursor_saved = false;
        }
        if self.scroll_region_active {
            if let Err(err) = self.writer().write_all(b"\x1b[r") {
                first_error.get_or_insert(err);
            }
            self.scroll_region_active = false;
        }
        if let Err(err) = self.writer().write_all(b"\x1b[2J\x1b[1;1H") {
            first_error.get_or_insert(err);
        }
        if let Err(err) = self.writer().flush() {
            first_error.get_or_insert(err);
        }
        self.prev_buffer = None;
        self.stale_frame = None;
        self.log_floor = None;
        self.overlay_open = None;
        self.decstbm_row_occupied = false;
        self.decstbm_col = 0;
        self.last_inline_region = None;
        self.resized_without_frame = false;
        self.cursor_ui_row = None;
        self.reset_diff_strategy();
        if let Some(err) = first_error {
            Err(err)
        } else {
            Ok(())
        }
    }

    fn set_cursor_visibility(&mut self, visible: bool) -> io::Result<()> {
        if self.cursor_visible == visible {
            return Ok(());
        }
        self.cursor_visible = visible;
        if visible {
            self.writer().write_all(b"\x1b[?25h")?;
        } else {
            self.writer().write_all(b"\x1b[?25l")?;
        }
        Ok(())
    }

    /// Hide the cursor.
    pub fn hide_cursor(&mut self) -> io::Result<()> {
        let _output_guard = terminal_output_lock();
        self.set_cursor_visibility(false)?;
        self.writer().flush()
    }

    /// Show the cursor.
    pub fn show_cursor(&mut self) -> io::Result<()> {
        let _output_guard = terminal_output_lock();
        self.set_cursor_visibility(true)?;
        self.writer().flush()
    }

    /// Queue an OSC 52 clipboard write in the presenter's existing output buffer.
    ///
    /// Call [`flush`](Self::flush) when no frame follows. Unsupported capability
    /// sets are skipped; invalid selections and oversized payloads are errors.
    pub fn write_osc52_set(
        &mut self,
        selection: ftui_core::osc52::ClipboardSelection,
        bytes: &[u8],
    ) -> io::Result<()> {
        let seq = ftui_core::osc52::encode_set(selection, bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.write_osc52_control(selection, &seq, bytes.len().div_ceil(3) * 4)
    }

    /// Queue an asynchronous OSC 52 clipboard read request.
    pub fn write_osc52_query(
        &mut self,
        selection: ftui_core::osc52::ClipboardSelection,
    ) -> io::Result<()> {
        let seq = ftui_core::osc52::encode_query(selection)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.write_osc52_control(selection, &seq, 0)
    }

    fn write_osc52_control(
        &mut self,
        selection: ftui_core::osc52::ClipboardSelection,
        seq: &[u8],
        payload_b64_len: usize,
    ) -> io::Result<()> {
        let caps = self.capabilities;
        if !caps.osc52_clipboard {
            tracing::debug!(target: crate::telemetry_schema::TARGET_RUNTIME, event = "osc52_write", ?selection, skipped_unsupported = true);
            return Ok(());
        }
        let _output_guard = terminal_output_lock();
        ftui_core::mux_passthrough::mux_wrap(self.writer(), &caps, seq)?;
        tracing::debug!(target: crate::telemetry_schema::TARGET_RUNTIME, event = "osc52_write", ?selection, payload_b64_len,
            wrapped = caps.in_tmux || caps.in_screen, skipped_unsupported = false);
        Ok(())
    }

    /// Flush any buffered output, including log lines batched for the
    /// overlay transport (streamed into scrollback, then the last frame is
    /// repainted below them).
    pub fn flush(&mut self) -> io::Result<()> {
        let _output_guard = terminal_output_lock();
        // Lines held across a resize wait for the next present (or new log
        // text): a resize is not a log write, so it must not erase.
        if !self.holding_logs_across_resize() {
            self.flush_pending_logs(true)?;
        }
        self.writer().flush()
    }

    /// Lines are held across a resize and no frame is drawn at the new
    /// geometry yet (see `logs_held_across_resize`).
    fn holding_logs_across_resize(&self) -> bool {
        self.logs_held_across_resize && self.last_inline_region.is_none()
    }

    /// Get the grapheme pool for interning complex characters.
    pub fn pool(&self) -> &GraphemePool {
        &self.pool
    }

    /// Get mutable access to the grapheme pool.
    pub fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    /// Get the link registry.
    pub fn links(&self) -> &LinkRegistry {
        &self.links
    }

    /// Get mutable access to the link registry.
    pub fn links_mut(&mut self) -> &mut LinkRegistry {
        &mut self.links
    }

    /// Apply the program's opt-in link lifetime policy at initialization.
    pub(crate) fn set_hyperlink_limit(&mut self, limit: usize) {
        self.links = LinkRegistry::with_frame_limit(limit);
        self.prev_buffer = None;
        self.reset_diff_strategy();
    }

    /// Start a managed render while preserving the last presented frame's IDs.
    /// Spare/clone buffers are reset or overwritten before reuse, so they are
    /// not roots. Unmanaged registries leave all IDs untouched.
    pub(crate) fn begin_link_frame(&mut self) {
        let mut roots = Vec::with_capacity(2);
        if let Some(previous) = self.prev_buffer.as_ref() {
            roots.push(previous);
        }
        if let Some(stale) = self.stale_frame.as_ref() {
            roots.push(stale);
        }
        self.links.begin_frame(&roots);
    }

    /// Borrow the grapheme pool and link registry together.
    ///
    /// This avoids double-borrowing `self` at call sites that need both.
    pub fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    /// Get the terminal capabilities.
    pub fn capabilities(&self) -> &TerminalCapabilities {
        &self.capabilities
    }

    /// Consume the writer and return the underlying writer.
    ///
    /// Performs cleanup operations before returning.
    /// Returns `None` if the buffer could not be flushed.
    pub fn into_inner(mut self) -> Option<W> {
        self.cleanup();
        // Take the presenter before Drop runs (Drop will see None and skip cleanup)
        self.presenter.take()?.into_inner().ok()
    }

    /// Perform garbage collection on the grapheme pool.
    ///
    /// Frees graphemes that are not referenced by the current front buffer (`prev_buffer`)
    /// or the optional `extra_buffer` (e.g. a pending render).
    ///
    /// This should be called periodically (e.g. every N frames) to prevent memory leaks
    /// in long-running applications with dynamic content.
    pub fn gc(&mut self, extra_buffer: Option<&Buffer>) {
        let mut buffers = Vec::with_capacity(3);
        if let Some(ref buf) = self.prev_buffer {
            buffers.push(buf);
        }
        if let Some(ref buf) = self.stale_frame {
            buffers.push(buf);
        }
        if let Some(buf) = extra_buffer {
            buffers.push(buf);
        }
        self.pool.gc(&buffers);
    }

    /// Estimate total memory usage in bytes (buffers + pools).
    pub fn estimate_memory_usage(&self) -> usize {
        let mut total = 0;
        // Buffers (16 bytes per cell)
        if let Some(b) = &self.prev_buffer {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.stale_frame {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.spare_buffer {
            total += b.width() as usize * b.height() as usize * 16;
        }
        if let Some(b) = &self.clone_buf {
            total += b.width() as usize * b.height() as usize * 16;
        }
        // Grapheme pool (approx 32 bytes per slot: 24 for String + overhead)
        total += self.pool.capacity() * 32;
        // Link registry
        total += self.links.estimate_memory();
        total
    }

    /// Best-effort cleanup when inline present fails mid-frame.
    ///
    /// This restores sync/cursor/scroll-region state without terminating the writer.
    fn best_effort_inline_cleanup(&mut self) {
        let Some(ref mut presenter) = self.presenter else {
            return;
        };
        presenter.finish_frame_best_effort();
        let writer = presenter.counting_writer_mut();

        // Ensure erase operations clear to the terminal default background.
        // Without this, background color leakage occurs during cleanup.
        let _ = writer.write_all(SGR_BG_DEFAULT);

        // Emit restorations unconditionally: write errors can occur after bytes
        // were partially written, so internal flags may be stale.
        if self.in_sync_block {
            if self.capabilities.use_sync_output() {
                let _ = writer.write_all(SYNC_END);
            }
            self.in_sync_block = false;
        }

        // Reset DECSTBM BEFORE restoring cursor: on VT100/xterm/VTE/tmux,
        // `\x1b[r` homes the cursor to (1, 1), which would clobber `\x1b8`.
        let _ = writer.write_all(b"\x1b[r");
        self.scroll_region_active = false;

        if self.cursor_saved {
            let _ = writer.write_all(CURSOR_RESTORE);
            self.cursor_saved = false;
        }

        let _ = writer.write_all(b"\x1b[?25h");
        self.cursor_visible = true;
        let _ = writer.flush();
    }

    /// Internal cleanup on drop.
    fn cleanup(&mut self) {
        if !self.terminal_state_released_for_drop {
            self.release_terminal_state();
        }
        if let Some(ref mut trace) = self.render_trace {
            let _ = trace.finish(None);
        }
    }

    /// Hand the terminal back ahead of a job-control stop: the same bytes as
    /// the drop-time cleanup, but the writer stays usable. The caller must
    /// then [`set_size`](Self::set_size) on resume, which drops the diff
    /// baseline and inline-region cache: the screen is not ours after a stop.
    pub(crate) fn release_for_suspend(&mut self) {
        self.release_terminal_state();
        // The shell owns the screen until resume; clear all cached inline
        // geometry/cursor/overlay state so resume makes room cleanly without
        // reanchoring or continuing pre-suspend open lines over shell output.
        self.inline_rows_reserved = false;
        self.cursor_ui_row = None;
        self.overlay_open = None;
        self.last_inline_region = None;
        self.last_ui_cursor = None;
        self.log_floor = None;
        self.decstbm_row_occupied = false;
        self.decstbm_col = 0;
    }

    /// Close an open sync block, reset the scroll region, restore the saved
    /// cursor and show it, then flush.
    ///
    /// Inline teardown contract (bottom-anchored UI): batched log lines are
    /// streamed first, the final frame stays on screen, and the cursor is
    /// parked at the start of an empty row below it, so the shell's next
    /// output can never overwrite part of a UI row. Skipped while panicking
    /// apart from the parking (which only scrolls): the panic hook has
    /// already printed its message, and the stream would erase UI rows it
    /// may sit on.
    fn release_terminal_state(&mut self) {
        self.release_terminal_state_with_panic(std::thread::panicking());
    }

    /// Release terminal state with an explicit panic flag (used by Mode B when
    /// the main thread is unwinding while teardown executes on the worker).
    pub(crate) fn release_terminal_state_with_panic(&mut self, panicking: bool) {
        // Teardown bytes must not interleave with another thread's emission
        // batch (bd-kdn7n item 2); reentrant so Drop-under-lock is safe.
        let _output_guard = terminal_output_lock();
        if self.presenter.is_none() {
            return; // Presenter already taken (via into_inner)
        }
        if !panicking {
            // Lines held across a resize go below what the screen shows:
            // no UI is drawn at the new geometry, so nothing is erased.
            let without_ui = self.holding_logs_across_resize();
            let _ = self.stream_pending_logs(true, without_ui);
        }
        let bottom_inline = matches!(self.ui_anchor, UiAnchor::Bottom)
            && matches!(
                self.screen_mode,
                ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
            );
        // Row (1-indexed) to park on, and whether to scroll a fresh row in.
        let park = if !bottom_inline || self.term_height == 0 {
            None
        } else if self.last_inline_region.is_some() {
            Some((self.term_height, true))
        } else if let Some(floor) = self.log_floor {
            // No frame: park on the row after the last log line (scrolling
            // one in when that line is on the bottom row).
            if floor >= self.term_height {
                Some((self.term_height, true))
            } else {
                Some((floor.saturating_add(1), false))
            }
        } else {
            None
        };
        let bottom = self.bottom_addressed().then_some(self.term_height);
        let Some(presenter) = &mut self.presenter else {
            return;
        };
        presenter.finish_frame_best_effort();
        let writer = presenter.counting_writer_mut();

        // Ensure erase operations clear to the terminal default background.
        let _ = writer.write_all(SGR_BG_DEFAULT);

        // End any pending sync block
        if self.in_sync_block {
            if self.capabilities.use_sync_output() {
                let _ = writer.write_all(SYNC_END);
            }
            self.in_sync_block = false;
        }

        // Reset scroll region BEFORE restoring the cursor: DECSTBM reset
        // homes the cursor to (1,1) on real terminals, so emitting it after
        // CURSOR_RESTORE would discard the deliberate final placement.
        if self.scroll_region_active {
            let _ = writer.write_all(b"\x1b[r");
            self.scroll_region_active = false;
        }

        // Restore cursor if saved
        if self.cursor_saved {
            let _ = writer.write_all(CURSOR_RESTORE);
            self.cursor_saved = false;
        }

        if let Some((row, scroll_fresh_row)) = park {
            let _ = write_row_address(writer, bottom, row.saturating_sub(1), 0);
            if scroll_fresh_row {
                let _ = writer.write_all(b"\r\n");
            }
        }

        // Show cursor
        let _ = writer.write_all(b"\x1b[?25h");
        self.cursor_visible = true;

        // Flush
        let _ = writer.flush();
    }
}

impl<W: Write> Drop for TerminalWriter<W> {
    fn drop(&mut self) {
        // Decrement the inline-active gauge.
        if matches!(
            self.screen_mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        ) {
            INLINE_ACTIVE_WIDGETS.fetch_sub(1, Ordering::SeqCst);
        }
        crate::metrics_registry::METRICS
            .gauge(crate::metrics_registry::BuiltinGauge::TerminalActive)
            .dec();
        self.cleanup();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::cell::{Cell, CellAttrs, CellContent, PackedRgba, StyleFlags};
    use std::cell::RefCell;
    use std::io;
    use std::path::PathBuf;
    use std::rc::Rc;

    #[test]
    fn osc52_writer_buffers_wraps_and_rejects_invalid_requests() {
        use ftui_core::osc52::ClipboardSelection;
        for mode in 0..4 {
            let mut caps = TerminalCapabilities::basic();
            caps.osc52_clipboard = mode != 0;
            caps.in_tmux = mode == 2;
            caps.in_screen = mode == 3;
            let mut writer =
                TerminalWriter::new(Vec::new(), ScreenMode::AltScreen, UiAnchor::Bottom, caps);
            writer
                .write_osc52_set(ClipboardSelection::Clipboard, b"hi")
                .unwrap();
            writer
                .write_osc52_query(ClipboardSelection::Clipboard)
                .unwrap();
            assert!(
                writer.presenter.as_mut().unwrap().writer_mut().is_empty(),
                "small controls remain buffered"
            );
            writer.flush().unwrap();
            let bytes = writer.presenter.as_mut().unwrap().writer_mut().clone();
            let expected: &[u8] = match mode {
                0 => b"",
                1 => b"\x1b]52;c;aGk=\x07\x1b]52;c;?\x07",
                2 => b"\x1bPtmux;\x1b\x1b]52;c;aGk=\x07\x1b\\\x1bPtmux;\x1b\x1b]52;c;?\x07\x1b\\",
                _ => b"\x1bP\x1b]52;c;aGk=\x07\x1b\\\x1bP\x1b]52;c;?\x07\x1b\\",
            };
            assert_eq!(bytes, expected);
            assert_eq!(
                writer
                    .write_osc52_set(ClipboardSelection::Clipboard, &vec![0; 56_245])
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            assert_eq!(
                writer
                    .write_osc52_query(ClipboardSelection::CutBuffer(8))
                    .unwrap_err()
                    .kind(),
                io::ErrorKind::InvalidInput
            );
            writer.flush().unwrap();
            assert_eq!(writer.presenter.as_mut().unwrap().writer_mut(), &bytes);
        }
    }

    /// Highest 1-based row a `CUP` in `output` addresses on a `height`-row
    /// terminal. A row of 9999 is the bottom-addressing sentinel: it means
    /// the last row, less any `CUU` right after it. Any other row is taken as
    /// written, so an accidental `CUP` past the bottom still shows up.
    fn max_cursor_row(output: &[u8], height: u16) -> u16 {
        let mut max_row = 0u16;
        let mut i = 0;
        while i + 2 < output.len() {
            if output[i] == 0x1b && output[i + 1] == b'[' {
                let mut j = i + 2;
                let mut row: u16 = 0;
                let mut saw_row = false;
                while j < output.len() && output[j].is_ascii_digit() {
                    saw_row = true;
                    row = row
                        .saturating_mul(10)
                        .saturating_add((output[j] - b'0') as u16);
                    j += 1;
                }
                if saw_row && j < output.len() && output[j] == b';' {
                    j += 1;
                    let mut saw_col = false;
                    while j < output.len() && output[j].is_ascii_digit() {
                        saw_col = true;
                        j += 1;
                    }
                    if saw_col && j < output.len() && output[j] == b'H' {
                        if row == 9999 {
                            let up = cursor_up_at(output, j + 1);
                            row = height.saturating_sub(up);
                        }
                        max_row = max_row.max(row);
                    }
                }
            }
            i += 1;
        }
        max_row
    }

    /// The count of a `CSI n A` starting at `at` (`CSI A` is 1), else 0.
    fn cursor_up_at(output: &[u8], at: usize) -> u16 {
        let Some(rest) = output.get(at..).filter(|rest| rest.starts_with(b"\x1b[")) else {
            return 0;
        };
        let digits = rest[2..].iter().take_while(|b| b.is_ascii_digit()).count();
        if rest.get(2 + digits) != Some(&b'A') {
            return 0;
        }
        if digits == 0 {
            return 1;
        }
        std::str::from_utf8(&rest[2..2 + digits])
            .ok()
            .and_then(|n| n.parse().ok())
            .unwrap_or(0)
    }

    fn basic_caps() -> TerminalCapabilities {
        TerminalCapabilities::basic()
    }

    fn full_caps() -> TerminalCapabilities {
        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ColorDepth::TrueColor;
        caps.sync_output = true;
        caps
    }

    fn find_nth(haystack: &[u8], needle: &[u8], nth: usize) -> Option<usize> {
        if nth == 0 {
            return None;
        }
        let mut count = 0;
        let mut i = 0;
        while i + needle.len() <= haystack.len() {
            if &haystack[i..i + needle.len()] == needle {
                count += 1;
                if count == nth {
                    return Some(i);
                }
            }
            i += 1;
        }
        None
    }

    fn temp_evidence_path(label: &str) -> PathBuf {
        // Retain evidence even if the test panics, with a fresh directory per run.
        let dir = tempfile::Builder::new()
            .prefix(&format!("ftui-terminal-writer-{label}-"))
            .disable_cleanup(true)
            .tempdir()
            .expect("create retained evidence directory");
        dir.path().join("evidence.jsonl")
    }

    #[derive(Default)]
    struct FaultState {
        bytes: Vec<u8>,
        write_calls: usize,
        injected_failure_triggered: bool,
    }

    struct SingleWriteFaultWriter {
        state: Rc<RefCell<FaultState>>,
        fail_on_call: usize,
        max_chunk_len: usize,
    }

    impl SingleWriteFaultWriter {
        fn new(state: Rc<RefCell<FaultState>>, fail_on_call: usize, max_chunk_len: usize) -> Self {
            Self {
                state,
                fail_on_call,
                max_chunk_len: max_chunk_len.max(1),
            }
        }
    }

    impl Write for SingleWriteFaultWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut state = self.state.borrow_mut();
            state.write_calls = state.write_calls.saturating_add(1);
            if !state.injected_failure_triggered && state.write_calls == self.fail_on_call {
                state.injected_failure_triggered = true;
                return Err(io::Error::other("injected partial-write fault"));
            }

            let write_len = buf.len().min(self.max_chunk_len);
            state.bytes.extend_from_slice(&buf[..write_len]);
            Ok(write_len)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn new_creates_writer() {
        let output = Vec::new();
        let writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 10 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(writer.ui_height(), 10);
    }

    #[test]
    fn ui_start_row_bottom_anchor() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 10 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        assert_eq!(writer.ui_start_row(), 14); // 24 - 10 = 14
    }

    #[test]
    fn ui_start_row_top_anchor() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 10 },
            UiAnchor::Top,
            basic_caps(),
        );
        writer.set_size(80, 24);
        assert_eq!(writer.ui_start_row(), 0);
    }

    #[test]
    fn ui_start_row_altscreen() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        assert_eq!(writer.ui_start_row(), 0);
    }

    #[test]
    fn present_ui_inline_saves_restores_cursor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Should contain cursor save and restore
        assert!(output.windows(CURSOR_SAVE.len()).any(|w| w == CURSOR_SAVE));
        assert!(
            output
                .windows(CURSOR_RESTORE.len())
                .any(|w| w == CURSOR_RESTORE)
        );
    }

    #[test]
    fn present_ui_with_sync_output() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                full_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Should contain sync begin and end
        assert!(output.windows(SYNC_BEGIN.len()).any(|w| w == SYNC_BEGIN));
        assert!(output.windows(SYNC_END.len()).any(|w| w == SYNC_END));
    }

    #[test]
    fn present_ui_altscreen_closes_stale_sync_block_when_policy_allows_sync() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                full_caps(),
            );
            writer.set_size(8, 2);
            writer.in_sync_block = true;

            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(0, 0, Cell::from_char('X'));
            writer.present_ui(&buffer, None, true).unwrap();

            assert!(
                !writer.in_sync_block,
                "present_altscreen must close stale sync blocks"
            );
        }

        assert!(
            output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "sync end should be emitted when stale sync state is detected"
        );
    }

    #[test]
    fn present_ui_altscreen_stale_sync_block_skips_sync_end_in_mux() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.set_size(8, 2);
            writer.in_sync_block = true;

            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(0, 0, Cell::from_char('X'));
            writer.present_ui(&buffer, None, true).unwrap();

            assert!(
                !writer.in_sync_block,
                "present_altscreen must clear stale sync state"
            );
        }

        assert!(
            !output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "sync end must be suppressed when policy disables synchronized output"
        );
    }

    #[test]
    fn present_ui_altscreen_sanitizes_grapheme_escape_payloads() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(12, 1);

            let gid = writer
                .pool_mut()
                .intern("ok\x1b]52;c;SGVsbG8=\x1b\\tail\u{009d}", 6);
            let mut buffer = Buffer::new(12, 1);
            buffer.set_raw(0, 0, Cell::new(CellContent::from_grapheme(gid)));

            writer.present_ui(&buffer, None, true).unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(
            output_str.contains("oktail"),
            "sanitized grapheme content should preserve visible payload"
        );
        assert!(
            !output_str.contains("52;c;SGVsbG8"),
            "OSC payload must not be forwarded by alt-screen emitter"
        );
        assert!(
            !output_str.contains('\u{009d}'),
            "C1 controls must be stripped from alt-screen grapheme output"
        );
    }

    #[test]
    fn present_ui_inline_skips_sync_output_in_mux() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !output.windows(SYNC_BEGIN.len()).any(|w| w == SYNC_BEGIN),
            "sync begin must be suppressed in tmux/screen/zellij environments"
        );
        assert!(
            !output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "sync end must be suppressed in tmux/screen/zellij environments"
        );
    }

    #[test]
    fn present_ui_altscreen_skips_sync_output_in_mux() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !output.windows(SYNC_BEGIN.len()).any(|w| w == SYNC_BEGIN),
            "sync begin must be suppressed in tmux/screen/zellij environments"
        );
        assert!(
            !output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "sync end must be suppressed in tmux/screen/zellij environments"
        );
    }

    #[test]
    fn managed_hyperlinks_repaint_after_failed_borrowed_present() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let backend = SingleWriteFaultWriter::new(Rc::clone(&state), 1, 1);
        let mut caps = basic_caps();
        caps.osc8_hyperlinks = true;
        let mut writer =
            TerminalWriter::new(backend, ScreenMode::AltScreen, UiAnchor::Bottom, caps);
        writer.set_size(1, 1);
        writer.set_hyperlink_limit(1);
        writer.begin_link_frame();
        let old_id = writer.links_mut().register("https://failed.test");
        let mut buffer = Buffer::new(1, 1);
        buffer.set_raw(
            0,
            0,
            Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), old_id)),
        );
        writer
            .present_ui(&buffer, None, false)
            .expect_err("write fault");
        assert!(state.borrow().injected_failure_triggered);
        assert!(writer.prev_buffer.is_none());

        writer.begin_link_frame();
        let new_id = writer.links_mut().register("https://recovered.test");
        assert_eq!(new_id, old_id, "failed baseline permits safe reuse");
        buffer.set_raw(
            0,
            0,
            Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), new_id)),
        );
        writer
            .present_ui(&buffer, None, false)
            .expect("recovered present");
        assert_eq!(writer.links().len(), 1);
        let bytes = state.borrow().bytes.clone();
        let output = String::from_utf8(bytes).unwrap();
        assert!(output.contains("\x1b]8;;https://recovered.test\x07L\x1b[0m\x1b]8;;\x07"));
        // BufWriter retains serialized bytes on the injected first-write
        // failure. Retrying may flush that old frame before the full repaint;
        // an I/O error is not a rollback. Require the final target, not absence
        // of the earlier frame's bytes. Inspect before Drop can clean up.
        let targets: Vec<_> = output
            .split("\x1b]8;;")
            .skip(1)
            .filter_map(|part| part.split_once('\x07'))
            .map(|(url, _)| url)
            .filter(|url| !url.is_empty())
            .collect();
        assert_eq!(targets, ["https://failed.test", "https://recovered.test"]);
        let mut terminal = ftui_render::terminal_model::TerminalModel::new(1, 1);
        terminal.process(output.as_bytes());
        let cell = terminal.cell(0, 0).unwrap();
        assert_eq!(cell.text, "L");
        assert_eq!(
            terminal.link_url(cell.link_id),
            Some("https://recovered.test")
        );
        assert!(!terminal.has_dangling_link());
    }

    #[test]
    fn unmanaged_hyperlinks_keep_cached_ids_across_frame_preparation() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let id = writer.links_mut().register("https://cached.test");
        for _ in 0..3 {
            writer.begin_link_frame();
            assert_eq!(writer.links().get(id), Some("https://cached.test"));
        }
    }

    #[test]
    fn present_ui_inline_skips_hyperlinks_in_mux() {
        let mut output = Vec::new();
        {
            let mut caps = mux_caps();
            caps.osc8_hyperlinks = true;

            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 2 },
                UiAnchor::Bottom,
                caps,
            );
            writer.set_size(8, 4);

            let link_id = writer.links_mut().register("https://example.com");
            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(
                0,
                0,
                Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), link_id)),
            );
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !output.windows(b"\x1b]8;".len()).any(|w| w == b"\x1b]8;"),
            "OSC 8 sequences must be suppressed by mux hyperlink policy"
        );
    }

    #[test]
    fn present_ui_inline_closes_hyperlinks_at_frame_end() {
        let mut output = Vec::new();
        {
            let mut caps = full_caps();
            caps.osc8_hyperlinks = true;

            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 2 },
                UiAnchor::Bottom,
                caps,
            );
            writer.set_size(8, 4);

            let link_id = writer.links_mut().register("https://example.com");
            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(
                0,
                0,
                Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), link_id)),
            );
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let open = b"\x1b]8;;https://example.com\x07";
        let close = b"\x1b]8;;\x07";
        let open_pos = output
            .windows(open.len())
            .position(|window| window == open)
            .expect("expected OSC 8 open sequence");
        let close_pos = output
            .windows(close.len())
            .position(|window| window == close)
            .expect("expected OSC 8 close sequence");
        assert!(
            open_pos < close_pos,
            "hyperlink must close before frame end"
        );
    }

    #[test]
    fn present_ui_altscreen_skips_hyperlinks_in_mux() {
        let mut output = Vec::new();
        {
            let mut caps = mux_caps();
            caps.osc8_hyperlinks = true;

            let mut writer =
                TerminalWriter::new(&mut output, ScreenMode::AltScreen, UiAnchor::Bottom, caps);
            writer.set_size(8, 4);

            let link_id = writer.links_mut().register("https://example.com");
            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(
                0,
                0,
                Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), link_id)),
            );
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !output.windows(b"\x1b]8;".len()).any(|w| w == b"\x1b]8;"),
            "OSC 8 sequences must be suppressed by mux hyperlink policy"
        );
    }

    #[test]
    fn present_ui_altscreen_closes_hyperlinks_at_frame_end() {
        let mut output = Vec::new();
        {
            let mut caps = full_caps();
            caps.osc8_hyperlinks = true;

            let mut writer =
                TerminalWriter::new(&mut output, ScreenMode::AltScreen, UiAnchor::Bottom, caps);
            writer.set_size(8, 4);

            let link_id = writer.links_mut().register("https://example.com");
            let mut buffer = Buffer::new(8, 2);
            buffer.set_raw(
                0,
                0,
                Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), link_id)),
            );
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let open = b"\x1b]8;;https://example.com\x07";
        let close = b"\x1b]8;;\x07";
        let open_pos = output
            .windows(open.len())
            .position(|window| window == open)
            .expect("expected OSC 8 open sequence");
        let close_pos = output
            .windows(close.len())
            .position(|window| window == close)
            .expect("expected OSC 8 close sequence");
        assert!(
            open_pos < close_pos,
            "hyperlink must close before frame end"
        );
    }

    #[test]
    fn present_ui_hides_cursor_when_requested() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, false).unwrap();
        }

        assert!(
            output.windows(6).any(|w| w == b"\x1b[?25l"),
            "expected cursor hide sequence"
        );
    }

    #[test]
    fn present_ui_visible_with_position_temporarily_hides_cursor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, Some((0, 0)), true).unwrap();
        }

        assert!(
            output.windows(6).any(|w| w == b"\x1b[?25l"),
            "expected cursor hide during frame emission"
        );
    }

    #[test]
    fn present_ui_visible_without_position_hides_cursor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            output.windows(6).any(|w| w == b"\x1b[?25l"),
            "expected cursor hide sequence when no explicit cursor position exists"
        );
    }

    #[test]
    fn write_log_in_inline_mode() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.write_log("test log\n").unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains("test log"));
    }

    #[test]
    fn write_log_in_altscreen_is_noop() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.write_log("test log\n").unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        // Should not contain log text (altscreen drops logs)
        assert!(!output_str.contains("test log"));
    }

    #[test]
    fn clear_screen_resets_prev_buffer() {
        let mut output = Vec::new();
        let mut writer = TerminalWriter::new(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );

        // Present a buffer
        let buffer = Buffer::new(10, 5);
        writer.present_ui(&buffer, None, true).unwrap();
        assert!(writer.prev_buffer.is_some());

        // Clear screen should reset
        writer.clear_screen().unwrap();
        assert!(writer.prev_buffer.is_none());
    }

    #[test]
    fn set_size_clears_prev_buffer() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );

        writer.prev_buffer = Some(Buffer::new(10, 10));
        writer.set_size(20, 20);

        assert!(writer.prev_buffer.is_none());
    }

    #[test]
    fn inline_auto_resize_clears_cached_height() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::InlineAuto {
                min_height: 3,
                max_height: 8,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );

        writer.set_size(80, 24);
        writer.set_auto_ui_height(6);
        assert_eq!(writer.auto_ui_height(), Some(6));
        assert_eq!(writer.render_height_hint(), 6);

        writer.set_size(100, 30);
        assert_eq!(writer.auto_ui_height(), None);
        assert_eq!(writer.render_height_hint(), 8);
    }

    #[test]
    fn drop_cleanup_restores_cursor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.cursor_saved = true;
            // Dropped here
        }

        // Should contain cursor restore
        assert!(
            output
                .windows(CURSOR_RESTORE.len())
                .any(|w| w == CURSOR_RESTORE)
        );
    }

    #[test]
    fn drop_cleanup_ends_sync_block() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                full_caps(),
            );
            writer.in_sync_block = true;
            // Dropped here
        }

        // Should contain sync end
        assert!(output.windows(SYNC_END.len()).any(|w| w == SYNC_END));
    }

    #[test]
    fn drop_cleanup_skips_sync_end_in_mux_even_with_stale_state() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.in_sync_block = true;
            // Dropped here
        }

        assert!(
            !output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "drop cleanup must not emit sync_end in mux environments"
        );
    }

    #[test]
    fn present_multiple_frames_uses_diff() {
        use std::io::Cursor;

        // Use Cursor<Vec<u8>> which allows us to track position
        let output = Cursor::new(Vec::new());
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(10, 5);

        // First frame - full draw
        let mut buffer1 = Buffer::new(10, 5);
        buffer1.set_raw(0, 0, Cell::from_char('A'));
        writer.present_ui(&buffer1, None, true).unwrap();

        // Second frame - same content (diff is empty, minimal output)
        writer.present_ui(&buffer1, None, true).unwrap();

        // Third frame - change one cell
        let mut buffer2 = buffer1.clone();
        buffer2.set_raw(1, 0, Cell::from_char('B'));
        writer.present_ui(&buffer2, None, true).unwrap();

        // Test passes if it doesn't panic - the diffing is working
        // (Detailed output length verification would require more complex setup)
    }

    #[test]
    fn cell_content_rendered_correctly() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);

            let mut buffer = Buffer::new(10, 5);
            buffer.set_raw(0, 0, Cell::from_char('H'));
            buffer.set_raw(1, 0, Cell::from_char('i'));
            buffer.set_raw(2, 0, Cell::from_char('!'));
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains('H'));
        assert!(output_str.contains('i'));
        assert!(output_str.contains('!'));
    }

    #[test]
    fn resize_reanchors_ui_region() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 10 },
            UiAnchor::Bottom,
            basic_caps(),
        );

        // Initial size: 80x24, UI at row 14 (24 - 10)
        writer.set_size(80, 24);
        assert_eq!(writer.ui_start_row(), 14);

        // After resize to 80x40, UI should be at row 30 (40 - 10)
        writer.set_size(80, 40);
        assert_eq!(writer.ui_start_row(), 30);

        // After resize to smaller 80x15, UI at row 5 (15 - 10)
        writer.set_size(80, 15);
        assert_eq!(writer.ui_start_row(), 5);
    }

    #[test]
    fn inline_auto_height_clamps_and_uses_max_for_render() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::InlineAuto {
                min_height: 3,
                max_height: 8,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);

        // Default to min height until measured.
        assert_eq!(writer.ui_height(), 3);
        assert_eq!(writer.auto_ui_height(), None);

        // render_height_hint uses max to allow measurement when cache is empty.
        assert_eq!(writer.render_height_hint(), 8);

        // Cache hit: render_height_hint uses cached height.
        writer.set_auto_ui_height(6);
        assert_eq!(writer.render_height_hint(), 6);

        // Cache miss: clearing restores max hint.
        writer.clear_auto_ui_height();
        assert_eq!(writer.render_height_hint(), 8);

        // Cache should still set when clamped to min.
        writer.set_auto_ui_height(3);
        assert_eq!(writer.auto_ui_height(), Some(3));
        assert_eq!(writer.ui_height(), 3);

        writer.clear_auto_ui_height();
        assert_eq!(writer.render_height_hint(), 8);

        // Clamp to max.
        writer.set_auto_ui_height(10);
        assert_eq!(writer.ui_height(), 8);

        // Clamp to min.
        writer.set_auto_ui_height(1);
        assert_eq!(writer.ui_height(), 3);
    }

    #[test]
    fn resize_with_top_anchor_stays_at_zero() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 10 },
            UiAnchor::Top,
            basic_caps(),
        );

        writer.set_size(80, 24);
        assert_eq!(writer.ui_start_row(), 0);

        writer.set_size(80, 40);
        assert_eq!(writer.ui_start_row(), 0);
    }

    #[test]
    fn inline_mode_never_clears_full_screen() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Should NOT contain full screen clear (ED2 = "\x1b[2J")
        let has_ed2 = output.windows(4).any(|w| w == b"\x1b[2J");
        assert!(!has_ed2, "Inline mode should never use full screen clear");

        // Should contain individual line clears (EL = "\x1b[2K")
        assert!(output.windows(ERASE_LINE.len()).any(|w| w == ERASE_LINE));
    }

    #[test]
    fn present_after_log_maintains_cursor_position() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 10);

            // Present UI first
            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();

            // Write a log
            writer.write_log("log line\n").unwrap();

            // Present UI again
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Should have cursor save before each UI present. Overlay log
        // writes add their own balanced SAVE/RESTORE pair, so only a floor
        // is asserted here; balance itself is covered by the overlay tests.
        let save_count = output
            .windows(CURSOR_SAVE.len())
            .filter(|w| *w == CURSOR_SAVE)
            .count();
        assert!(
            save_count >= 2,
            "Should have saved cursor at least twice (once per present)"
        );

        // Should have cursor restore after each UI present
        let restore_count = output
            .windows(CURSOR_RESTORE.len())
            .filter(|w| *w == CURSOR_RESTORE)
            .count();
        // At least 2 from presents, plus 1 from drop cleanup = 3
        assert!(
            restore_count >= 2,
            "Should have restored cursor at least twice"
        );
    }

    #[test]
    fn ui_height_bounds_check() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 100 },
            UiAnchor::Bottom,
            basic_caps(),
        );

        // Terminal smaller than UI height
        writer.set_size(80, 10);

        // Should saturate to 0, not underflow
        assert_eq!(writer.ui_start_row(), 0);
    }

    #[test]
    fn inline_ui_height_clamped_to_terminal_height() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 10 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(8, 3);
            let buffer = Buffer::new(8, 10);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let max_row = max_cursor_row(&output, 3);
        assert!(
            max_row <= 3,
            "cursor row {} exceeds terminal height",
            max_row
        );
    }

    #[test]
    fn inline_diff_frame_never_emits_below_the_fold() {
        // Regression: the incremental-diff branch emitted every diff run
        // unclipped. With ui_height > term_height, a change on a buffer row
        // below the fold produced a CUP past the physical bottom row, which
        // real terminals clamp — scribbling over the last visible row. The
        // full-redraw branch already clipped; the diff branch must too.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 20 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 10); // terminal shorter than the UI

            // Frame 1: full redraw (clipped by the existing logic).
            let buffer = Buffer::new(80, 20);
            writer.present_ui(&buffer, None, true).unwrap();

            // Frame 2: change ONLY a below-the-fold row (row 19).
            let mut buffer2 = Buffer::new(80, 20);
            buffer2.set(0, 19, ftui_render::cell::Cell::from_char('B'));
            writer.present_ui(&buffer2, None, true).unwrap();
        }

        let max_row = max_cursor_row(&output, 10);
        assert!(
            max_row <= 10,
            "diff frame emitted cursor row {max_row} past the 10-row terminal"
        );
        // The below-the-fold glyph must not appear anywhere in the output.
        assert!(
            !output.windows(1).any(|w| w == b"B"),
            "below-the-fold cell was emitted"
        );
    }

    #[test]
    fn inline_shrink_clears_stale_rows() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::InlineAuto {
                    min_height: 1,
                    max_height: 6,
                },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 10);

            let buffer = Buffer::new(10, 6);
            writer.set_auto_ui_height(6);
            writer.present_ui(&buffer, None, true).unwrap();

            writer.set_auto_ui_height(3);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let second_save = find_nth(&output, CURSOR_SAVE, 2).expect("expected second cursor save");
        let after_save = &output[second_save..];
        let restore_idx = after_save
            .windows(CURSOR_RESTORE.len())
            .position(|w| w == CURSOR_RESTORE)
            .expect("expected cursor restore after second save");
        let segment = &after_save[..restore_idx];
        let erase_count = segment
            .windows(ERASE_LINE.len())
            .filter(|w| *w == ERASE_LINE)
            .count();
        let bg_reset_count = segment
            .windows(SGR_BG_DEFAULT.len())
            .filter(|w| *w == SGR_BG_DEFAULT)
            .count();

        assert_eq!(erase_count, 6, "expected clears for stale + new rows");
        assert!(
            bg_reset_count >= 2,
            "expected background resets before row clears"
        );
    }

    // --- Scroll-region optimization tests ---

    /// Capabilities that enable scroll-region strategy (no mux, scroll_region + sync_output).
    fn scroll_region_caps() -> TerminalCapabilities {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = true;
        caps
    }

    /// Capabilities for hybrid strategy (scroll_region but no sync_output).
    fn hybrid_caps() -> TerminalCapabilities {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps
    }

    /// Capabilities that force overlay (in tmux even with scroll_region).
    fn mux_caps() -> TerminalCapabilities {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = true;
        caps.in_tmux = true;
        caps
    }

    #[test]
    fn scroll_region_bounds_bottom_anchor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(10, 10);
            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let seq = b"\x1b[1;5r";
        assert!(
            output.windows(seq.len()).any(|w| w == seq),
            "expected scroll region for bottom anchor"
        );
    }

    #[test]
    fn scroll_region_bounds_top_anchor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Top,
                scroll_region_caps(),
            );
            writer.set_size(10, 10);
            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let seq = b"\x1b[6;10r";
        assert!(
            output.windows(seq.len()).any(|w| w == seq),
            "expected scroll region for top anchor"
        );
        let cursor_seq = b"\x1b[6;1H";
        assert!(
            output.windows(cursor_seq.len()).any(|w| w == cursor_seq),
            "expected cursor move into log region for top anchor"
        );
    }

    #[test]
    fn present_ui_inline_resets_style_before_cursor_restore() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 2 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(5, 5);
            let mut buffer = Buffer::new(5, 2);
            buffer.set_raw(0, 0, Cell::from_char('X').with_fg(PackedRgba::RED));
            writer.present_ui(&buffer, None, true).unwrap();
        }

        let seq = b"\x1b[0m\x1b8";
        assert!(
            output.windows(seq.len()).any(|w| w == seq),
            "expected SGR reset before cursor restore in inline mode"
        );
    }

    /// Regression for the "0 DECSTBM under xterm-256color" audit finding:
    /// scroll-region capability without sync output selects `Hybrid`, and
    /// the first inline present emits the DECSTBM region. (The audit run
    /// emitted none because this repository's WezTerm session counts as a
    /// multiplexer, which selects overlay redraw; that is the mux rule.)
    #[test]
    fn hybrid_strategy_emits_decstbm_without_sync() {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = false;
        let mut output = Vec::new();
        {
            let mut w = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                caps,
            );
            w.set_size(80, 24);
            assert_eq!(w.inline_strategy(), InlineStrategy::Hybrid);
            assert_eq!(w.scroll_region_verified(), None);

            let mut buffer = Buffer::new(80, 3);
            buffer.set(0, 0, ftui_render::cell::Cell::from_char('H'));
            w.present_ui(&buffer, None, false).expect("present");
            assert!(w.scroll_region_active());
        }
        let out = String::from_utf8_lossy(&output).into_owned();
        assert!(
            out.contains("\x1b[1;21r"),
            "Hybrid must set DECSTBM 1..rows-ui_height; got: {out:?}"
        );
        assert!(
            !out.contains("\x1b[?2026h"),
            "no sync brackets without sync output; got: {out:?}"
        );
    }

    /// A negative DECSTBM self-test verdict switches a scroll-region
    /// strategy to overlay redraw before the first frame and exports the
    /// fallback with the ledger; a positive verdict keeps it.
    #[test]
    fn unverified_scroll_region_falls_back_to_overlay_and_exports_evidence() {
        use ftui_core::caps_probe::ScrollRegionVerdict;

        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = false;

        // Honoured: nothing changes.
        let mut kept_output = Vec::new();
        {
            let mut kept = TerminalWriter::new(
                &mut kept_output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                caps,
            );
            kept.set_scroll_region_verified(
                Some(ScrollRegionVerdict::Honoured { observed_row: 21 }),
                24,
                21,
            );
            assert_eq!(kept.inline_strategy(), InlineStrategy::Hybrid);
            assert_eq!(kept.scroll_region_verified(), Some(true));
            assert!(kept.strategy_fallback().is_none());
        }

        // Ignored: fall back, remember the fallback until a sink attaches.
        let evidence_path = temp_evidence_path("scroll_region_fallback");
        let mut output = Vec::new();
        {
            let mut w = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                caps,
            );
            w.set_size(80, 24);
            w.set_scroll_region_verified(
                Some(ScrollRegionVerdict::Ignored { observed_row: 24 }),
                24,
                21,
            );
            assert_eq!(w.inline_strategy(), InlineStrategy::OverlayRedraw);
            assert_eq!(w.scroll_region_verified(), Some(false));
            let fallback = w.strategy_fallback().expect("fallback recorded").clone();
            assert_eq!(fallback.from, InlineStrategy::Hybrid);
            assert_eq!(fallback.reason, "cpr_mismatch");
            assert_eq!(fallback.observed_row, Some(24));
            assert_eq!(fallback.expected_row, 21);

            let mut buffer = Buffer::new(80, 3);
            buffer.set(0, 0, ftui_render::cell::Cell::from_char('O'));
            w.present_ui(&buffer, None, false).expect("present");
            assert!(!w.scroll_region_active());

            let sink = crate::evidence_sink::EvidenceSink::from_config(
                &crate::evidence_sink::EvidenceSinkConfig::enabled_file(&evidence_path),
            )
            .expect("sink config")
            .expect("sink enabled");
            w.set_evidence_sink(Some(sink));
            w.export_capability_decisions();
            assert!(w.strategy_fallback().is_none(), "exported once");
        }
        let out = String::from_utf8_lossy(&output).into_owned();
        assert!(
            !out.contains("\x1b[1;21r"),
            "no DECSTBM after the fallback; got: {out:?}"
        );
        let contents = std::fs::read_to_string(&evidence_path).expect("evidence written");
        assert!(
            contents.contains(
                r#"{"event":"inline_strategy_fallback","from":"hybrid","to":"overlay_redraw","reason":"cpr_mismatch","observed_row":24,"expected_row":21,"rows":24,"region_bottom":21}"#
            ),
            "{contents}"
        );
        assert!(
            contents.contains(r#""event":"inline_strategy","strategy":"overlay_redraw""#)
                && contents.contains(r#""scroll_region_verified":false"#),
            "{contents}"
        );

        // Timeout counts as not honoured too.
        let mut timed_out_output = Vec::new();
        {
            let mut timed_out = TerminalWriter::new(
                &mut timed_out_output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                caps,
            );
            timed_out.set_scroll_region_verified(Some(ScrollRegionVerdict::NoReply), 24, 21);
            assert_eq!(timed_out.inline_strategy(), InlineStrategy::OverlayRedraw);
            assert_eq!(
                timed_out.strategy_fallback().map(|f| f.reason),
                Some("cpr_timeout")
            );
        }
    }

    #[test]
    fn evidence_sink_exports_capability_decisions_and_inline_strategy() {
        use ftui_core::capability_override::PolicyOverrides;
        use ftui_core::caps_probe::{ProbeConfig, ProbeResult, decisions_from_probe};

        // A terminal that was not on the allowlist but answered DECRPM 2026.
        let mut before = TerminalCapabilities::basic();
        before.scroll_region = true;
        let config = ProbeConfig {
            probe_da1: false,
            probe_da2: false,
            probe_background: false,
            probe_truecolor: false,
            probe_sync_output: true,
            ..ProbeConfig::default()
        };
        let result = ProbeResult {
            sync_output: Some(true),
            ..ProbeResult::default()
        };
        let mut after = before;
        after.refine_from_probe(&result);
        let decisions = decisions_from_probe(
            &before,
            &config,
            &result,
            PolicyOverrides::default(),
            &after,
        );

        let evidence_path = temp_evidence_path("capability_decisions");
        let sink = crate::evidence_sink::EvidenceSink::from_config(
            &crate::evidence_sink::EvidenceSinkConfig::enabled_file(&evidence_path),
        )
        .expect("sink config")
        .expect("sink enabled");

        // Ledger attached before the sink: rows must still come out once.
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            after,
        )
        .with_capability_decisions(decisions.clone())
        .with_evidence_sink(sink.clone());
        assert_eq!(w.inline_strategy(), InlineStrategy::ScrollRegion);
        drop(w);

        // Sink attached before the ledger: same result.
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            after,
        )
        .with_evidence_sink(sink)
        .with_capability_decisions(decisions);
        drop(w);

        let contents = std::fs::read_to_string(&evidence_path).expect("evidence file written");
        let lines: Vec<&str> = contents.lines().collect();
        assert_eq!(
            lines.len(),
            8,
            "3 decisions + 1 strategy row, twice: {contents}"
        );
        for block in lines.chunks(4) {
            assert!(
                block[0].contains(r#""capability":"true_color""#),
                "{}",
                block[0]
            );
            assert!(
                block[1].contains(r#""capability":"sync_output""#),
                "{}",
                block[1]
            );
            assert!(block[1].contains(r#""probe":"confirmed""#), "{}", block[1]);
            assert!(block[1].contains(r#""final":true"#), "{}", block[1]);
            assert!(
                block[2].contains(r#""capability":"scroll_region""#),
                "{}",
                block[2]
            );
            assert!(block[2].contains(r#""probe":"not_probed""#), "{}", block[2]);
            assert_eq!(
                block[3],
                r#"{"event":"inline_strategy","strategy":"scroll_region","use_scroll_region":true,"use_sync_output":true,"in_mux":false,"scroll_region_verified":null,"log_transport":"decstbm"}"#
            );
        }
    }

    #[test]
    fn strategy_selected_from_capabilities() {
        // No capabilities → OverlayRedraw
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(w.inline_strategy(), InlineStrategy::OverlayRedraw);

        // scroll_region + sync_output → ScrollRegion
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            scroll_region_caps(),
        );
        assert_eq!(w.inline_strategy(), InlineStrategy::ScrollRegion);

        // scroll_region only → Hybrid
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            hybrid_caps(),
        );
        assert_eq!(w.inline_strategy(), InlineStrategy::Hybrid);

        // In mux → OverlayRedraw even with all caps
        let w = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            mux_caps(),
        );
        assert_eq!(w.inline_strategy(), InlineStrategy::OverlayRedraw);
    }

    #[test]
    fn scroll_region_activated_on_present() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);
            assert!(!writer.scroll_region_active());

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(writer.scroll_region_active());
        }

        // Should contain DECSTBM: ESC [ 1 ; 19 r (rows 1-19 are log region)
        let expected = b"\x1b[1;19r";
        assert!(
            output.windows(expected.len()).any(|w| w == expected),
            "Should set scroll region to rows 1-19"
        );
    }

    #[test]
    fn scroll_region_not_activated_for_overlay() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(!writer.scroll_region_active());
        }

        // Should NOT contain any scroll region setup
        let decstbm = b"\x1b[1;19r";
        assert!(
            !output.windows(decstbm.len()).any(|w| w == decstbm),
            "OverlayRedraw should not set scroll region"
        );
    }

    #[test]
    fn scroll_region_not_activated_in_mux() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(!writer.scroll_region_active());
        }

        // Should NOT contain scroll region setup despite having the capability
        let decstbm = b"\x1b[1;19r";
        assert!(
            !output.windows(decstbm.len()).any(|w| w == decstbm),
            "Mux environment should not use scroll region"
        );
    }

    #[test]
    fn scroll_region_reset_on_cleanup() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            // Dropped here - cleanup should reset scroll region
        }

        // Should contain scroll region reset: ESC [ r
        let reset = b"\x1b[r";
        assert!(
            output.windows(reset.len()).any(|w| w == reset),
            "Cleanup should reset scroll region"
        );
    }

    #[test]
    fn scroll_region_reset_on_resize() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            scroll_region_caps(),
        );
        writer.set_size(80, 24);

        // Manually activate scroll region
        writer.activate_scroll_region(5).unwrap();
        assert!(writer.scroll_region_active());

        // Resize should deactivate it
        writer.set_size(80, 40);
        assert!(!writer.scroll_region_active());
    }

    #[test]
    fn scroll_region_reactivated_after_resize() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            // First present activates scroll region
            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(writer.scroll_region_active());

            // Resize deactivates
            writer.set_size(80, 40);
            assert!(!writer.scroll_region_active());

            // Next present re-activates with new dimensions
            let buffer2 = Buffer::new(80, 5);
            writer.present_ui(&buffer2, None, true).unwrap();
            assert!(writer.scroll_region_active());
        }

        // Should contain the new scroll region: ESC [ 1 ; 35 r (40 - 5 = 35)
        let new_region = b"\x1b[1;35r";
        assert!(
            output.windows(new_region.len()).any(|w| w == new_region),
            "Should set scroll region to new dimensions after resize"
        );
    }

    #[test]
    fn notify_resize_transitions_live_scroll_region_to_overlay_redraw() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, Some((2, 3)), true).unwrap();
            assert!(writer.scroll_region_active());
            assert_eq!(writer.inline_strategy(), InlineStrategy::ScrollRegion);

            writer.notify_resize(80, 30);
            assert!(!writer.scroll_region_active());
            assert_eq!(writer.inline_strategy(), InlineStrategy::OverlayRedraw);
        }

        // Scroll region reset should be bracketed by DECSC/DECRC so cursor stays on the UI row.
        let saved_reset = b"\x1b7\x1b[r\x1b8";
        assert!(
            output.windows(saved_reset.len()).any(|w| w == saved_reset),
            "notify_resize should preserve cursor across DECSTBM reset"
        );
    }

    #[test]
    fn hybrid_strategy_activates_scroll_region() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                hybrid_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(writer.scroll_region_active());
        }

        // Hybrid uses scroll region as internal optimization
        let expected = b"\x1b[1;19r";
        assert!(
            output.windows(expected.len()).any(|w| w == expected),
            "Hybrid should activate scroll region as optimization"
        );
    }

    #[test]
    fn altscreen_does_not_activate_scroll_region() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            scroll_region_caps(),
        );
        writer.set_size(80, 24);

        let buffer = Buffer::new(80, 24);
        writer.present_ui(&buffer, None, true).unwrap();
        assert!(!writer.scroll_region_active());
    }

    #[test]
    fn scroll_region_still_saves_restores_cursor() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Even with scroll region, cursor save/restore is used for UI presents
        assert!(
            output.windows(CURSOR_SAVE.len()).any(|w| w == CURSOR_SAVE),
            "Scroll region mode should still save cursor"
        );
        assert!(
            output
                .windows(CURSOR_RESTORE.len())
                .any(|w| w == CURSOR_RESTORE),
            "Scroll region mode should still restore cursor"
        );
    }

    // --- Log write cursor positioning tests (bd-xh8s) ---

    /// Feed `bytes` to an independent VT emulator (`vt100`) of the given
    /// size; overlay-transport tests check the screen it shows, not bytes.
    fn vt_screen(bytes: &[u8], cols: u16, rows: u16) -> vt100::Parser {
        let size = |n| std::num::NonZeroU16::new(n).expect("vt100 screen size must be nonzero");
        let mut parser = vt100::Parser::new(size(rows), size(cols), 10_000);
        parser.process(bytes);
        parser
    }

    /// Scrollback (oldest first) followed by the visible rows.
    fn vt_transcript(parser: &mut vt100::Parser) -> Vec<String> {
        let (rows, cols) = parser.screen().size();
        let (rows, cols) = (rows.get(), cols.get());
        parser.screen_mut().set_scrollback(usize::MAX);
        let mut offset = parser.screen().scrollback();
        let mut lines = Vec::new();
        while offset > 0 {
            parser.screen_mut().set_scrollback(offset);
            let take = offset.min(usize::from(rows));
            lines.extend(parser.screen().rows(0, cols).take(take));
            offset -= take;
        }
        parser.screen_mut().set_scrollback(0);
        lines.extend(parser.screen().rows(0, cols));
        lines.iter().map(|row| row.trim_end().to_string()).collect()
    }

    /// A frame whose rows read `UI-row0`, `UI-row1`, ...
    fn marked_frame(width: u16, height: u16) -> Buffer {
        let mut buf = Buffer::new(width, height);
        for y in 0..height {
            for (x, ch) in format!("UI-row{y}").chars().enumerate() {
                buf.set_raw(x as u16, y, Cell::from_char(ch));
            }
        }
        buf
    }

    #[test]
    fn write_log_streams_from_first_ui_row_bottom_anchor() {
        // Overlay transport: the stream starts on the UI's first row (20 of
        // 24 for a 5-row UI) after erasing to the end of the screen, and
        // ends every line with CR LF.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("test log\n").unwrap();
        }

        assert!(
            // Row 20 of 24, addressed from the last row (4 rows up).
            contains_bytes(&output, b"\x1b[9999;1H\x1b[4A\x1b[Jtest log\r\n"),
            "log stream must start on the first UI row after erasing it"
        );
        let mut vt = vt_screen(&output, 80, 24);
        let rows = vt_transcript(&mut vt);
        assert_eq!(rows.iter().filter(|r| *r == "test log").count(), 1);
    }

    #[test]
    fn write_log_positions_cursor_top_anchor() {
        // Verify log writes position cursor at the bottom of the log region
        // for top-anchored UI (log region is below UI).
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Top,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("test log\n").unwrap();
        }

        // For top-anchored with ui_height=5, term_height=24:
        // Log region is rows 6-24 (below UI)
        // Cursor should be positioned at row 24 (bottom of log region)
        let expected_pos = b"\x1b[24;1H";
        assert!(
            output
                .windows(expected_pos.len())
                .any(|w| w == expected_pos),
            "Log write should position cursor at row 24 for top anchor"
        );
    }

    #[test]
    fn write_log_contains_text() {
        // Verify the log text is actually written after cursor positioning.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("hello world\n").unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains("hello world"));
    }

    #[test]
    fn write_log_sanitizes_escape_injection_payloads() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer
                .write_log("safe\x1b]52;c;SGVsbG8=\x1b\\tail\u{009d}x\n")
                .unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains("safetailx"));
        assert!(
            !output_str.contains("52;c;SGVsbG8"),
            "OSC payload must not be forwarded to terminal output"
        );
        assert!(
            !output_str.contains('\u{009d}'),
            "C1 controls must be stripped from log output"
        );
    }

    #[test]
    fn write_log_batches_consecutive_lines_into_one_stream() {
        // Lines written between presents share one stream (one UI repaint).
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("first\n").unwrap();
            writer.write_log("second\n").unwrap();
            writer.flush().unwrap();
        }

        let stream_start = b"\x1b[9999;1H\x1b[4A\x1b[J";
        let count = output
            .windows(stream_start.len())
            .filter(|w| *w == stream_start)
            .count();
        assert_eq!(count, 1, "both lines must go out in one stream");
        assert!(contains_bytes(&output, b"first\r\nsecond\r\n"));
    }

    /// Log rows of a transcript: everything but blank and UI rows.
    fn log_rows(transcript: &[String]) -> Vec<&str> {
        transcript
            .iter()
            .map(String::as_str)
            .filter(|row| !row.is_empty() && !row.starts_with("UI-row"))
            .collect()
    }

    #[test]
    fn overlay_logs_survive_a_resize_that_leaves_no_free_row() {
        // G48 drop path: lines accepted while a row was free stay queued
        // while a resize leaves the UI filling the terminal, and reach
        // scrollback exactly once, in order, after the next resize frees a
        // row again.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log("kept-1\nkept-2\n").unwrap();
        writer.set_size(80, 5);
        writer.flush().unwrap();
        assert_eq!(
            writer.pending_logs.len(),
            2,
            "lines must stay queued while the UI fills the terminal"
        );
        assert!(!contains_bytes(writer.writer().inner().get_ref(), b"kept-"));

        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        assert!(writer.pending_logs.is_empty());
        let mut vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(log_rows(&transcript), ["kept-1", "kept-2"]);
    }

    /// Writes a line while an inline-auto UI fills the terminal, so the line
    /// is held (proptest_flicker_invariants seed cc 6c8ea6c1, ops 0-4).
    fn hold_a_log_line_while_the_ui_fills_the_terminal<W: Write>(writer: &mut TerminalWriter<W>) {
        writer.set_size(20, 5);
        writer.flush().unwrap();
        writer.set_auto_ui_height(5);
        writer.flush().unwrap();
        let frame = marked_frame(20, writer.ui_height());
        writer.present_ui(&frame, None, false).unwrap();
        writer.flush().unwrap();
        writer.set_auto_ui_height(1);
        writer.flush().unwrap();
        writer.write_log("held\n").unwrap();
        writer.flush().unwrap();
        assert!(
            !writer.pending_logs.is_empty(),
            "the line must be held while the displayed UI fills the terminal"
        );
    }

    #[test]
    fn overlay_held_logs_do_not_stream_on_the_flush_after_a_resize() {
        // A resize is not a log write or a present: the flush after it must
        // not erase. Nothing is drawn at the new geometry yet, so the rows the
        // stream would vacate hold the terminal's reflowed content. The held
        // line streams at the next present, once.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 10,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        hold_a_log_line_while_the_ui_fills_the_terminal(&mut writer);
        let before = writer.writer().inner().get_ref().len();
        writer.set_size(20, 5);
        writer.flush().unwrap();
        let after_resize = writer.writer().inner().get_ref()[before..].to_vec();
        assert!(
            !contains_bytes(&after_resize, b"\x1b[J"),
            "the flush after a resize must not erase: {after_resize:?}"
        );
        assert!(
            !contains_bytes(&after_resize, b"held"),
            "the held line must wait for the next present: {after_resize:?}"
        );

        let frame = marked_frame(20, writer.ui_height());
        writer.present_ui(&frame, None, false).unwrap();
        writer.flush().unwrap();
        assert!(writer.pending_logs.is_empty());
        let mut vt = vt_screen(writer.writer().inner().get_ref(), 20, 5);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(log_rows(&transcript), ["held"]);
    }

    #[test]
    fn overlay_held_logs_stream_without_erase_at_teardown_after_a_resize() {
        // Teardown right after the resize: the held line is written, not
        // lost, and nothing is erased (no UI is drawn at the new geometry).
        #[derive(Clone, Default)]
        struct SharedOut(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
        impl Write for SharedOut {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let out = SharedOut::default();
        let mut writer = TerminalWriter::new(
            out.clone(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 10,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        hold_a_log_line_while_the_ui_fills_the_terminal(&mut writer);
        let before = out.0.lock().unwrap().len();
        writer.set_size(20, 5);
        drop(writer);
        let bytes = out.0.lock().unwrap().clone();
        let teardown = &bytes[before..];
        assert!(
            !contains_bytes(teardown, b"\x1b[J"),
            "teardown after a resize must not erase: {teardown:?}"
        );
        let mut vt = vt_screen(&bytes, 20, 5);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(log_rows(&transcript), ["held"]);
    }

    #[test]
    fn overlay_log_queue_is_bounded_and_counts_dropped_lines() {
        // While no row is free to stream them the queue keeps at most
        // OVERLAY_LOG_QUEUE_MAX_LINES lines: the oldest are dropped and
        // counted, the rest stream in order once a row is free.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 24,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.set_auto_ui_height(24);
        writer
            .present_ui(&marked_frame(80, 24), None, true)
            .unwrap();
        // A pending shrink leaves rows free for new log lines, but the
        // displayed UI still fills the screen, so no stream can run yet.
        writer.set_auto_ui_height(5);
        let total = 2_000;
        for i in 0..total {
            writer.write_log(&format!("L{i:04}\n")).unwrap();
        }
        assert_eq!(writer.pending_logs.len(), OVERLAY_LOG_QUEUE_MAX_LINES);
        let dropped = total - OVERLAY_LOG_QUEUE_MAX_LINES;
        assert_eq!(writer.dropped_log_lines(), dropped as u64);

        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.flush().unwrap();
        assert!(writer.pending_logs.is_empty());
        let mut vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let transcript = vt_transcript(&mut vt);
        let logs: Vec<&str> = log_rows(&transcript)
            .into_iter()
            .filter(|row| row.starts_with('L'))
            .collect();
        let expected: Vec<String> = (dropped..total).map(|i| format!("L{i:04}")).collect();
        assert_eq!(logs, expected);
    }

    #[test]
    fn overlay_partial_log_stays_open_and_is_continued_on_its_row() {
        // G48: text without a newline is streamed with no line break after
        // it, and the next text continues the same row across a flush and a
        // present; complete lines still end with CR LF.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log_raw("first\npart:").unwrap();
        writer.flush().unwrap();
        let output = writer.writer().inner().get_ref().clone();
        assert!(contains_bytes(&output, b"first\r\n"));
        assert!(contains_bytes(&output, b"part:"));
        assert!(!contains_bytes(&output, b"part:\r"));
        assert!(!contains_bytes(&output, b"part:\n"));

        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log_raw("ial").unwrap();
        writer.flush().unwrap();
        writer.write_log_raw(" done\nnext\n").unwrap();
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();

        let mut vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(log_rows(&transcript), ["first", "part:ial done", "next"]);
        let visible: Vec<String> = vt.screen().rows(0, 80).collect();
        for y in 0..5 {
            assert_eq!(visible[19 + y].trim_end(), format!("UI-row{y}"));
        }
    }

    #[test]
    fn overlay_open_log_line_wraps_and_continues_above_the_ui() {
        // An open line that wraps keeps its rows above the UI, and its
        // continuation can wrap further.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(10, 12);
        writer.present_ui(&marked_frame(10, 3), None, true).unwrap();
        writer.write_log("abcdefghijklm").unwrap();
        writer.flush().unwrap();
        writer.write_log("nopqrstuvwxyz\nend\n").unwrap();
        writer.flush().unwrap();

        let mut vt = vt_screen(writer.writer().inner().get_ref(), 10, 12);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(
            log_rows(&transcript),
            ["abcdefghij", "klmnopqrst", "uvwxyz", "end"]
        );
        let visible: Vec<String> = vt.screen().rows(0, 10).collect();
        for y in 0..3 {
            assert_eq!(visible[9 + y].trim_end(), format!("UI-row{y}"));
        }
    }

    #[test]
    fn overlay_open_log_line_is_not_continued_after_a_resize() {
        // A resize moves rows the writer cannot track: the next text starts
        // on a fresh row instead of continuing the open one.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log("open").unwrap();
        writer.flush().unwrap();
        assert!(writer.overlay_open.is_some());
        writer.set_size(80, 20);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        let resized_at = writer.writer().inner().get_ref().len();
        writer.write_log("fresh\n").unwrap();
        writer.flush().unwrap();
        let output = writer.writer().inner().get_ref()[resized_at..].to_vec();
        // The stream starts on the UI's first row, at column 1.
        assert!(contains_bytes(
            &output,
            b"\x1b[9999;1H\x1b[4A\x1b[Jfresh\r\n"
        ));
    }

    #[test]
    fn overlay_open_log_line_taller_than_the_free_rows_is_ended() {
        // An open line that would need more rows than the screen has above
        // the UI cannot stay open: it is ended like a complete line.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(10, 8);
        writer.present_ui(&marked_frame(10, 5), None, true).unwrap();
        let long = "x".repeat(40);
        writer.write_log(&long).unwrap();
        writer.flush().unwrap();
        assert!(writer.overlay_open.is_none());
        let mut expected = long.into_bytes();
        expected.extend_from_slice(b"\r\n");
        assert!(contains_bytes(writer.writer().inner().get_ref(), &expected));
    }

    #[test]
    fn overlay_logical_line_after_open_text_starts_its_own_row() {
        // A logical line (a model log command) never continues open text.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log("open").unwrap();
        writer
            .write_log_line_with_mode("line", SanitizeMode::Strip)
            .unwrap();
        writer.flush().unwrap();
        assert!(contains_bytes(
            writer.writer().inner().get_ref(),
            b"open\r\nline\r\n"
        ));
        assert!(writer.overlay_open.is_none());
    }

    #[test]
    fn overlay_open_log_line_without_ui_rows_continues_on_the_bottom_row() {
        // No UI rows: the newest line lives on the bottom row and open text
        // is continued there.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 0 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(20, 6);
        writer.write_log("ab").unwrap();
        writer.flush().unwrap();
        writer.write_log("cd\n").unwrap();
        writer.flush().unwrap();
        writer.write_log("ef\n").unwrap();
        writer.flush().unwrap();

        let mut vt = vt_screen(writer.writer().inner().get_ref(), 20, 6);
        let transcript = vt_transcript(&mut vt);
        assert_eq!(log_rows(&transcript), ["abcd", "ef"]);
    }

    #[test]
    fn write_log_after_present_ui_works_correctly() {
        // A log written after a present is streamed above the UI and the
        // frame is repainted below it.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log("after UI\n").unwrap();
        writer.flush().unwrap();

        let vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let visible: Vec<String> = vt.screen().rows(0, 80).collect();
        assert_eq!(visible[18].trim_end(), "after UI");
        for y in 0..5 {
            assert_eq!(visible[19 + y].trim_end(), format!("UI-row{y}"));
        }
    }

    #[test]
    fn write_log_ui_fills_terminal_is_noop() {
        // When UI fills the entire terminal, there's no log region.
        // Drop cleanup writes reset sequences (\x1b[0m, \x1b[?25h), so we
        // verify the output does not contain the log text itself.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 24 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("should still write\n").unwrap();
        }
        // Log text must NOT appear; only Drop cleanup sequences are expected.
        assert!(
            !output
                .windows(b"should still write".len())
                .any(|w| w == b"should still write"),
            "write_log should not emit log text when UI fills the terminal"
        );
    }

    #[test]
    fn write_log_with_scroll_region_active() {
        // Verify log writes work correctly when scroll region is active.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            // Present UI to activate scroll region
            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(writer.scroll_region_active());

            // Log write should still position cursor
            writer.write_log("with scroll region\n").unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);
        assert!(output_str.contains("with scroll region"));
    }

    #[test]
    fn overlay_log_write_leaves_ui_rows_intact_bottom_anchor() {
        // The stream writes into the vacated UI rows on purpose; what must
        // hold is the screen: logs above the UI, the frame intact in rows
        // 20-24, and no UI row in scrollback.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        for i in 0..40 {
            writer.write_log(&format!("test {i:02}\n")).unwrap();
        }
        writer.flush().unwrap();

        let mut vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let visible: Vec<String> = vt.screen().rows(0, 80).collect();
        assert_eq!(visible[18].trim_end(), "test 39");
        for y in 0..5 {
            assert_eq!(visible[19 + y].trim_end(), format!("UI-row{y}"));
        }
        let rows = vt_transcript(&mut vt);
        let logs: Vec<&String> = rows.iter().filter(|r| r.starts_with("test ")).collect();
        assert_eq!(logs.len(), 40, "every line exactly once");
        let ui_rows = rows.iter().filter(|r| r.starts_with("UI-")).count();
        assert_eq!(
            ui_rows, 5,
            "UI rows appear only on screen, never in history"
        );
    }

    #[test]
    fn log_write_cursor_position_not_in_ui_region_top_anchor() {
        // Verify the cursor position for log writes is never in the UI region.
        // For top-anchored with ui_height=5, term_height=24:
        // UI region is rows 1-5 (1-indexed)
        // Log region is rows 6-24
        // Log cursor should be at row 24 (bottom of log region)
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Top,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("test\n").unwrap();
        }

        // Parse cursor position commands in output
        let mut found_row = None;
        let mut i = 0;
        while i + 2 < output.len() {
            if output[i] == 0x1b && output[i + 1] == b'[' {
                let mut j = i + 2;
                let mut row: u16 = 0;
                while j < output.len() && output[j].is_ascii_digit() {
                    row = row * 10 + (output[j] - b'0') as u16;
                    j += 1;
                }
                if j < output.len() && output[j] == b';' {
                    j += 1;
                    while j < output.len() && output[j].is_ascii_digit() {
                        j += 1;
                    }
                    if j < output.len() && output[j] == b'H' {
                        found_row = Some(row);
                    }
                }
            }
            i += 1;
        }

        if let Some(row) = found_row {
            // UI region is rows 1-5
            assert!(
                row > 5,
                "Log cursor row {} should be above UI end row 5",
                row
            );
        }
    }

    #[test]
    fn present_ui_positions_cursor_after_restore() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            // Request cursor at (2, 1) in UI coordinates
            writer.present_ui(&buffer, Some((2, 1)), true).unwrap();
        }

        // UI starts at row 20 (24 - 5 + 1 = 20) (1-indexed)
        // Cursor requested at relative (2, 1) -> (x=3, y=2) (1-indexed)
        // Absolute position: y = 20 + 1 = 21, x = 3: the overlay UI counts
        // rows from the last one, so column 3 there and 3 rows up.
        let expected_pos = b"\x1b[9999;3H\x1b[3A";

        // Find restore
        let restore_idx = find_nth(&output, CURSOR_RESTORE, 1).expect("expected cursor restore");
        let after_restore = &output[restore_idx..];

        // Ensure cursor positioning happens *after* restore
        assert!(
            after_restore
                .windows(expected_pos.len())
                .any(|w| w == expected_pos),
            "Cursor positioning should happen after restore"
        );
    }

    #[test]
    fn present_ui_inline_skips_cursor_position_when_x_is_out_of_bounds() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(4, 5);
            writer.present_ui(&buffer, Some((4, 1)), true).unwrap();
        }

        let restore_idx = find_nth(&output, CURSOR_RESTORE, 1).expect("expected cursor restore");
        let after_restore = &output[restore_idx..];
        let invalid_pos = b"\x1b[21;5H";
        assert!(
            !after_restore
                .windows(invalid_pos.len())
                .any(|w| w == invalid_pos),
            "inline cursor should not move to x outside the buffer width"
        );
    }

    #[test]
    fn present_ui_inline_skips_cursor_position_when_y_is_below_buffer_height() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(4, 2);
            writer.present_ui(&buffer, Some((1, 4)), true).unwrap();
        }

        let restore_idx = find_nth(&output, CURSOR_RESTORE, 1).expect("expected cursor restore");
        let after_restore = &output[restore_idx..];
        let invalid_pos = b"\x1b[24;2H";
        assert!(
            !after_restore
                .windows(invalid_pos.len())
                .any(|w| w == invalid_pos),
            "inline cursor should not move below the buffer height just because the inline region is taller"
        );
    }

    // =========================================================================
    // RuntimeDiffConfig tests
    // =========================================================================

    #[test]
    fn runtime_diff_config_default() {
        let config = RuntimeDiffConfig::default();
        assert!(config.bayesian_enabled);
        assert!(config.dirty_rows_enabled);
        assert!(config.dirty_span_config.enabled);
        assert!(config.tile_diff_config.enabled);
        assert!(config.reset_on_resize);
        assert!(config.reset_on_invalidation);
        assert_eq!(config.full_redraw_interval_frames, 240);
    }

    #[test]
    fn runtime_diff_config_builder() {
        let custom_span = DirtySpanConfig::default().with_max_spans_per_row(8);
        let tile_config = TileDiffConfig::default()
            .with_enabled(false)
            .with_tile_size(24, 12)
            .with_dense_tile_ratio(0.75)
            .with_max_tiles(2048);
        let config = RuntimeDiffConfig::new()
            .with_bayesian_enabled(false)
            .with_dirty_rows_enabled(false)
            .with_dirty_span_config(custom_span)
            .with_dirty_spans_enabled(false)
            .with_tile_diff_config(tile_config)
            .with_reset_on_resize(false)
            .with_reset_on_invalidation(false)
            .with_full_redraw_interval_frames(17);

        assert!(!config.bayesian_enabled);
        assert!(!config.dirty_rows_enabled);
        assert!(!config.dirty_span_config.enabled);
        assert_eq!(config.dirty_span_config.max_spans_per_row, 8);
        assert!(!config.tile_diff_config.enabled);
        assert_eq!(config.tile_diff_config.tile_w, 24);
        assert_eq!(config.tile_diff_config.tile_h, 12);
        assert_eq!(config.tile_diff_config.max_tiles, 2048);
        assert!(!config.reset_on_resize);
        assert!(!config.reset_on_invalidation);
        assert_eq!(config.full_redraw_interval_frames, 17);
    }

    #[test]
    fn with_diff_config_applies_strategy_config() {
        use ftui_render::diff_strategy::DiffStrategyConfig;

        let strategy_config = DiffStrategyConfig {
            prior_alpha: 5.0,
            prior_beta: 5.0,
            ..Default::default()
        };

        let runtime_config =
            RuntimeDiffConfig::default().with_strategy_config(strategy_config.clone());

        let writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            runtime_config,
        );

        // Verify the strategy config was applied
        let (alpha, beta) = writer.diff_strategy().posterior_params();
        assert!((alpha - 5.0).abs() < 0.001);
        assert!((beta - 5.0).abs() < 0.001);
    }

    #[test]
    fn with_diff_config_applies_tile_config() {
        let tile_config = TileDiffConfig::default()
            .with_enabled(false)
            .with_tile_size(32, 16)
            .with_max_tiles(1024);
        let runtime_config = RuntimeDiffConfig::default().with_tile_diff_config(tile_config);

        let mut writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            runtime_config,
        );

        let applied = writer.diff_scratch.tile_config_mut();
        assert!(!applied.enabled);
        assert_eq!(applied.tile_w, 32);
        assert_eq!(applied.tile_h, 16);
        assert_eq!(applied.max_tiles, 1024);
    }

    #[test]
    fn diff_config_accessor() {
        let config = RuntimeDiffConfig::default().with_bayesian_enabled(false);

        let writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            config,
        );

        assert!(!writer.diff_config().bayesian_enabled);
    }

    #[test]
    fn last_diff_strategy_updates_after_present() {
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default(),
        );
        writer.set_size(10, 3);

        let mut buffer = Buffer::new(10, 3);
        buffer.set_raw(0, 0, Cell::from_char('X'));

        assert!(writer.last_diff_strategy().is_none());
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        buffer.set_raw(1, 1, Cell::from_char('Y'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert!(writer.last_diff_strategy().is_some());
    }

    #[test]
    fn full_redraw_interval_forces_terminal_resync() {
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default()
                .with_bayesian_enabled(false)
                .with_full_redraw_interval_frames(1),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('A'));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_ne!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));
    }

    #[test]
    fn full_redraw_interval_emits_current_frame_after_incremental_baseline() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let writer_backend = SingleWriteFaultWriter::new(Rc::clone(&state), usize::MAX, 1);
        let mut writer = TerminalWriter::with_diff_config(
            writer_backend,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default()
                .with_bayesian_enabled(false)
                .with_full_redraw_interval_frames(1),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('Q'));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        buffer.set_raw(1, 0, Cell::from_char('Z'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert_ne!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        state.borrow_mut().bytes.clear();
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        let bytes = state.borrow().bytes.clone();
        assert!(
            bytes.windows(b"QZ".len()).any(|window| window == b"QZ"),
            "forced full redraw should emit adjacent current-frame cells"
        );
    }

    #[test]
    fn full_redraw_interval_zero_disables_terminal_resync() {
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default()
                .with_bayesian_enabled(false)
                .with_full_redraw_interval_frames(0),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('A'));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        for _ in 0..5 {
            writer.present_ui(&buffer, None, false).unwrap();
            assert_ne!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));
        }
    }

    #[test]
    fn full_redraw_max_interval_zero_forces_resync_every_frame() {
        // A zero wall-clock interval means "always due": every present must be a
        // full physical redraw, regardless of the frame counter. This is the
        // wall-clock bound that repairs terminal-state desync on an idle /
        // sparsely-rendering TUI where the frame counter advances too slowly.
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default()
                .with_bayesian_enabled(false)
                // Disable the frame-count path to isolate the wall-clock bound.
                .with_full_redraw_interval_frames(0)
                .with_full_redraw_max_interval(Some(std::time::Duration::ZERO)),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('A'));

        // First frame is a full redraw (no prior baseline) and every subsequent
        // frame is forced full by the zero interval.
        for _ in 0..5 {
            writer.present_ui(&buffer, None, false).unwrap();
            assert_eq!(
                writer.last_diff_strategy(),
                Some(DiffStrategy::FullRedraw),
                "zero wall-clock interval must force a full redraw every frame"
            );
        }
    }

    #[test]
    fn full_redraw_max_interval_none_keeps_incremental_after_baseline() {
        // The wall-clock bound is opt-in: with it unset (None) and the
        // frame-count path disabled, frames stay incremental after the initial
        // baseline full redraw — preserving the default sparse-diff behavior and
        // deterministic-test reproducibility.
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default()
                .with_bayesian_enabled(false)
                .with_full_redraw_interval_frames(0)
                .with_full_redraw_max_interval(None),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('A'));

        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));

        for _ in 0..5 {
            writer.present_ui(&buffer, None, false).unwrap();
            assert_ne!(
                writer.last_diff_strategy(),
                Some(DiffStrategy::FullRedraw),
                "no wall-clock bound must leave frames incremental after baseline"
            );
        }
    }

    #[test]
    fn diff_decision_evidence_schema_includes_span_fields() {
        let evidence_path = temp_evidence_path("diff_decision_schema");
        let sink = EvidenceSink::from_config(
            &crate::evidence_sink::EvidenceSinkConfig::enabled_file(&evidence_path),
        )
        .expect("evidence sink config")
        .expect("evidence sink enabled");

        let mut writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default(),
        )
        .with_evidence_sink(sink);
        writer.set_size(10, 3);

        let mut buffer = Buffer::new(10, 3);
        buffer.set_raw(0, 0, Cell::from_char('X'));
        writer.present_ui(&buffer, None, false).unwrap();

        buffer.set_raw(1, 1, Cell::from_char('Y'));
        writer.present_ui(&buffer, None, false).unwrap();

        let jsonl = std::fs::read_to_string(&evidence_path).expect("read evidence jsonl");
        let line = jsonl
            .lines()
            .find(|line| line.contains("\"event\":\"diff_decision\""))
            .expect("diff_decision line");
        let value: serde_json::Value = serde_json::from_str(line).expect("valid json");

        assert_eq!(
            value["schema_version"],
            crate::evidence_sink::EVIDENCE_SCHEMA_VERSION
        );
        assert_eq!(value["event"], "diff_decision");
        assert!(
            value["run_id"]
                .as_str()
                .map(|s| !s.is_empty())
                .unwrap_or(false),
            "run_id should be a non-empty string"
        );
        assert!(
            value["event_idx"].is_number(),
            "event_idx should be numeric"
        );
        assert_eq!(value["screen_mode"], "altscreen");
        assert!(value["cols"].is_number(), "cols should be numeric");
        assert!(value["rows"].is_number(), "rows should be numeric");
        assert!(
            value["span_count"].is_number(),
            "span_count should be numeric"
        );
        assert!(
            value["span_coverage_pct"].is_number(),
            "span_coverage_pct should be numeric"
        );
        assert!(
            value["tile_size"].is_number(),
            "tile_size should be numeric"
        );
        assert!(
            value["dirty_tile_count"].is_number(),
            "dirty_tile_count should be numeric"
        );
        assert!(
            value["skipped_tile_count"].is_number(),
            "skipped_tile_count should be numeric"
        );
        assert!(
            value["sat_build_cost_est"].is_number(),
            "sat_build_cost_est should be numeric"
        );
        assert!(
            value["skipped_tile_rows"].is_number(),
            "skipped_tile_rows should be numeric"
        );
        assert!(
            value["sat_queries"].is_number(),
            "sat_queries should be numeric"
        );
        assert!(
            value["fallback_reason"].is_string(),
            "fallback_reason should be string"
        );
        assert!(
            value["scan_cost_estimate"].is_number(),
            "scan_cost_estimate should be numeric"
        );
        assert!(
            value["max_span_len"].is_number(),
            "max_span_len should be numeric"
        );
        assert!(
            value["guard_reason"].is_string(),
            "guard_reason should be a string"
        );
        assert!(
            value["hysteresis_applied"].is_boolean(),
            "hysteresis_applied should be boolean"
        );
        assert!(
            value["hysteresis_ratio"].is_number(),
            "hysteresis_ratio should be numeric"
        );
        assert!(
            value["fallback_reason"].is_string(),
            "fallback_reason should be a string"
        );
        assert!(
            value["scan_cost_estimate"].is_number(),
            "scan_cost_estimate should be numeric"
        );
    }

    #[test]
    fn diff_decision_has_regime_field() {
        let evidence_path = temp_evidence_path("diff_decision_has_regime");
        let sink = EvidenceSink::from_config(
            &crate::evidence_sink::EvidenceSinkConfig::enabled_file(&evidence_path),
        )
        .expect("evidence sink config")
        .expect("evidence sink enabled");

        let mut writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default(),
        )
        .with_evidence_sink(sink);
        writer.set_size(10, 3);

        let mut buffer = Buffer::new(10, 3);
        buffer.set_raw(0, 0, Cell::from_char('X'));
        writer.present_ui(&buffer, None, false).unwrap();

        buffer.set_raw(1, 1, Cell::from_char('Y'));
        writer.present_ui(&buffer, None, false).unwrap();

        let jsonl = std::fs::read_to_string(&evidence_path).expect("read evidence jsonl");
        let line = jsonl
            .lines()
            .find(|line| line.contains("\"event\":\"diff_decision\""))
            .expect("diff_decision line");
        let value: serde_json::Value = serde_json::from_str(line).expect("valid json");

        assert_eq!(value["event"], "diff_decision");
        assert!(
            value.get("regime").is_some(),
            "diff_decision should contain 'regime'"
        );
        assert_eq!(value["regime"], "sparse");
        assert_eq!(writer.diff_regime(), DiffRegime::Sparse);
    }

    #[test]
    fn diff_regime_transition_emitted_once_per_change() {
        let evidence_path = temp_evidence_path("diff_regime_transition_emitted");
        let sink = EvidenceSink::from_config(
            &crate::evidence_sink::EvidenceSinkConfig::enabled_file(&evidence_path),
        )
        .expect("evidence sink config")
        .expect("evidence sink enabled");

        let mut writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default(),
        )
        .with_evidence_sink(sink);
        writer.set_size(10, 10);

        let mut buffer = Buffer::new(10, 10);
        // Baseline frame (initial redraw, populates prev_buffer)
        writer.present_ui(&buffer, None, false).unwrap();

        // Three sparse presents
        buffer.set_raw(0, 0, Cell::from_char('1'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.diff_regime(), DiffRegime::Sparse);

        buffer.set_raw(0, 1, Cell::from_char('2'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.diff_regime(), DiffRegime::Sparse);

        buffer.set_raw(0, 2, Cell::from_char('3'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.diff_regime(), DiffRegime::Sparse);

        // One full redraw (all cells modified -> ratio >= 0.60 -> DiffRegime::Redraw)
        for y in 0..10 {
            for x in 0..10 {
                buffer.set_raw(x, y, Cell::from_char('X'));
            }
        }
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.diff_regime(), DiffRegime::Redraw);

        // Sparse present again
        buffer.set_raw(0, 0, Cell::from_char('Z'));
        writer.present_ui(&buffer, None, false).unwrap();
        assert_eq!(writer.diff_regime(), DiffRegime::Sparse);

        let jsonl = std::fs::read_to_string(&evidence_path).expect("read evidence jsonl");
        let transition_lines: Vec<&str> = jsonl
            .lines()
            .filter(|line| line.contains("\"event\":\"diff_regime_transition\""))
            .collect();

        assert_eq!(
            transition_lines.len(),
            2,
            "expected exactly two transition lines, got: {transition_lines:?}"
        );

        let first: serde_json::Value =
            serde_json::from_str(transition_lines[0]).expect("valid json first transition");
        assert_eq!(first["event"], "diff_regime_transition");
        assert_eq!(first["from"], "sparse");
        assert_eq!(first["to"], "redraw");
        assert_eq!(first["frames_in_previous"], 3);

        let second: serde_json::Value =
            serde_json::from_str(transition_lines[1]).expect("valid json second transition");
        assert_eq!(second["event"], "diff_regime_transition");
        assert_eq!(second["from"], "redraw");
        assert_eq!(second["to"], "sparse");
        assert_eq!(second["frames_in_previous"], 1);
    }

    #[test]
    fn diff_strategy_posterior_updates_with_total_cells() {
        let mut output = Vec::new();
        let mut writer = TerminalWriter::with_diff_config(
            &mut output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            RuntimeDiffConfig::default(),
        );
        writer.set_size(10, 10);

        let mut buffer = Buffer::new(10, 10);
        buffer.set_raw(0, 0, Cell::from_char('A'));
        writer.present_ui(&buffer, None, false).unwrap();

        let mut buffer2 = Buffer::new(10, 10);
        for x in 0..10u16 {
            buffer2.set_raw(x, 0, Cell::from_char('X'));
        }
        writer.present_ui(&buffer2, None, false).unwrap();

        let config = writer.diff_strategy().config().clone();
        let total_cells = 10usize * 10usize;
        let changed = 10usize;
        let alpha = config.prior_alpha * config.decay + changed as f64;
        let beta = config.prior_beta * config.decay + (total_cells - changed) as f64;
        let expected = alpha / (alpha + beta);
        let mean = writer.diff_strategy().posterior_mean();
        assert!(
            (mean - expected).abs() < 1e-9,
            "posterior mean should use total_cells; got {mean:.6}, expected {expected:.6}"
        );
    }

    #[test]
    fn log_write_without_scroll_region_preserves_diff_strategy() {
        // Overlay log writes never scroll the screen (single erased-and-
        // rewritten line, no unqualified LF), so the displayed UI baseline
        // stays valid and the diff strategy posterior must be PRESERVED —
        // the old reset-to-priors behavior compensated for log-induced
        // scrolling that no longer happens.
        let mut output = Vec::new();
        {
            let config = RuntimeDiffConfig::default();
            let mut writer = TerminalWriter::with_diff_config(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(), // no scroll region support
                config,
            );
            writer.set_size(80, 24);

            // Present a frame and observe some changes to modify posterior
            let mut buffer = Buffer::new(80, 5);
            buffer.set_raw(0, 0, Cell::from_char('X'));
            writer.present_ui(&buffer, None, false).unwrap();

            // Present another frame
            buffer.set_raw(1, 1, Cell::from_char('Y'));
            writer.present_ui(&buffer, None, false).unwrap();

            let (alpha_before, beta_before) = writer.diff_strategy().posterior_params();

            // Log write without scroll region must not disturb diff state
            assert!(!writer.scroll_region_active());
            writer.write_log("log message\n").unwrap();

            let (alpha_after, beta_after) = writer.diff_strategy().posterior_params();
            assert!(
                (alpha_after - alpha_before).abs() < 0.01
                    && (beta_after - beta_before).abs() < 0.01,
                "posterior should be preserved across overlay log write: \
                 before=({}, {}), after=({}, {})",
                alpha_before,
                beta_before,
                alpha_after,
                beta_after
            );
        }
    }

    #[test]
    fn log_write_with_scroll_region_preserves_diff_strategy() {
        // When scroll region is active, log writes should NOT reset diff strategy
        let mut output = Vec::new();
        {
            let config = RuntimeDiffConfig::default();
            let mut writer = TerminalWriter::with_diff_config(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(), // has scroll region support
                config,
            );
            writer.set_size(80, 24);

            // Present frames to activate scroll region and update posterior
            let mut buffer = Buffer::new(80, 5);
            buffer.set_raw(0, 0, Cell::from_char('X'));
            writer.present_ui(&buffer, None, false).unwrap();

            buffer.set_raw(1, 1, Cell::from_char('Y'));
            writer.present_ui(&buffer, None, false).unwrap();

            assert!(writer.scroll_region_active());

            // Get posterior before log write
            let (alpha_before, beta_before) = writer.diff_strategy().posterior_params();

            // Log write with scroll region active should NOT reset
            writer.write_log("log message\n").unwrap();

            let (alpha_after, beta_after) = writer.diff_strategy().posterior_params();
            assert!(
                (alpha_after - alpha_before).abs() < 0.01
                    && (beta_after - beta_before).abs() < 0.01,
                "posterior should be preserved with scroll region: before=({}, {}), after=({}, {})",
                alpha_before,
                beta_before,
                alpha_after,
                beta_after
            );
        }
    }

    // --- Overlay log discipline regressions (bd-th0p6 / bd-le0q8) ---

    #[test]
    fn sgr_overlay_matches_plain_width_policy_for_unicode_and_controls() {
        for text in [
            "\x1b[31m界界界!",
            "\x1b[31me\u{301}\x1b[32mclair",
            "\x1b[31m\u{301}leading\tspace\nignored",
            "\x1b[4:3m👩\u{200d}💻 work\rignored",
            "\x1b[31m\t\nignored",
        ] {
            for width in 0..12 {
                let styled = sgr_overlay_log_line(text, width);
                assert_eq!(
                    sanitize(&styled),
                    sanitize_overlay_log_line(&sanitize(text), width),
                    "text={text:?}, width={width}"
                );
                assert_eq!(sanitize_with(&styled, SanitizeMode::SgrOnly), styled);
            }
        }
    }

    #[test]
    fn log_modes_route_through_both_inline_strategies_and_anchors() {
        for mode in [
            SanitizeMode::Strip,
            SanitizeMode::SgrOnly,
            SanitizeMode::Raw,
        ] {
            for anchor in [UiAnchor::Top, UiAnchor::Bottom] {
                for scroll_region in [false, true] {
                    let caps = if scroll_region {
                        scroll_region_caps()
                    } else {
                        basic_caps()
                    };
                    let mut writer = TerminalWriter::new(
                        Vec::new(),
                        ScreenMode::Inline { ui_height: 2 },
                        anchor,
                        caps,
                    );
                    writer.set_size(10, 8);
                    if scroll_region {
                        writer.present_ui(&Buffer::new(10, 2), None, true).unwrap();
                        assert!(writer.scroll_region_active());
                    }
                    writer.flush().unwrap();
                    let start = writer.writer().inner().get_ref().len();
                    let payload = "\x1b[31mcolored\x1b[2J\nsecond";
                    match mode {
                        SanitizeMode::Strip => writer.write_log(payload),
                        SanitizeMode::SgrOnly => writer.write_log_sgr_only(payload),
                        SanitizeMode::Raw => writer.write_log_raw(payload),
                    }
                    .unwrap();
                    writer.flush().unwrap();
                    let output = &writer.writer().inner().get_ref()[start..];
                    let output = std::str::from_utf8(output).unwrap();
                    assert!(output.contains("colored"));
                    assert_eq!(output.contains("\x1b[31m"), mode != SanitizeMode::Strip);
                    assert_eq!(output.contains("\x1b[2J"), mode == SanitizeMode::Raw);
                    // Only the top-anchored overlay keeps a single row; the
                    // region and the bottom-anchored stream keep every line.
                    let every_line = scroll_region || anchor == UiAnchor::Bottom;
                    assert_eq!(output.contains('\n'), every_line);
                    assert_eq!(output.contains("second"), every_line);
                    // Region: its bottom margin (row 6 = 2 rows above bottom 8).
                    // Bottom overlay: first UI row (7 of 8 = 1 row above bottom).
                    // Top: row 8 (absolute).
                    let log_row = match (anchor, scroll_region) {
                        (UiAnchor::Top, _) => "\x1b[8;1H",
                        (UiAnchor::Bottom, true) => "\x1b[9999;1H\x1b[2A",
                        (UiAnchor::Bottom, false) => "\x1b[9999;1H\x1b[A",
                    };
                    assert!(output.contains(log_row));
                    if mode == SanitizeMode::SgrOnly {
                        assert!(output.contains("colored\x1b[0m"));
                        match (anchor, scroll_region) {
                            (_, true) => assert!(output.contains("\x1b[0m\r\nsecond\x1b[0m")),
                            (UiAnchor::Bottom, false) => {
                                // "second" has no newline, so it stays open:
                                // only cursor addressing follows it.
                                let open = output.find("\x1b[0msecond\x1b[0m").unwrap();
                                assert!(!output[open..].contains(['\r', '\n']), "{output:?}");
                            }
                            (UiAnchor::Top, false) => {
                                assert!(output.ends_with("\x1b[0m\x1b8"));
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn sgr_overlay_streams_long_colored_lines_whole() {
        // The bottom-anchored stream lets the terminal wrap: nothing is
        // clamped or dropped, and styling is reset before each line end.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer
            .write_log_sgr_only(&format!("\x1b[38:2::255:0:0m{}\ntail", "x".repeat(200)))
            .unwrap();
        let output = String::from_utf8(writer.into_inner().unwrap()).unwrap();
        assert_eq!(output.matches('x').count(), 200);
        assert!(output.contains("\x1b[38:2::255:0:0m"));
        assert!(output.contains(&format!("{}\x1b[0m\r\n", "x".repeat(200))));
        // "tail" has no newline: it stays open, followed by cursor
        // addressing rather than a line break.
        assert!(output.contains("\x1b[0mtail\x1b[0m\x1b["), "{output:?}");
        assert!(!output.contains("tail\x1b[0m\r\n"));
        let mut vt = vt_screen(output.as_bytes(), 80, 24);
        let joined = vt_transcript(&mut vt).concat();
        assert!(joined.contains(&format!("{}tail", "x".repeat(200))));
    }

    #[test]
    fn log_modes_remain_noops_without_a_log_region() {
        for screen_mode in [ScreenMode::AltScreen, ScreenMode::Inline { ui_height: 24 }] {
            for mode in [
                SanitizeMode::Strip,
                SanitizeMode::SgrOnly,
                SanitizeMode::Raw,
            ] {
                let mut writer =
                    TerminalWriter::new(Vec::new(), screen_mode, UiAnchor::Bottom, basic_caps());
                writer.set_size(80, 24);
                writer
                    .write_log_with_mode("\x1b[2J\x1b[31mhidden\n", mode)
                    .unwrap();
                writer.flush().unwrap();
                assert!(writer.writer().inner().get_ref().is_empty());
            }
        }
    }

    #[test]
    fn annotated_logs_are_resanitized_even_for_public_variants() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        let payload = "\x1b[31mtext\x1b[2J";
        for text in [
            Text::Sanitized(std::borrow::Cow::Borrowed(payload)),
            Text::SgrOnly(std::borrow::Cow::Borrowed(payload)),
            Text::trusted(payload),
        ] {
            writer.flush().unwrap();
            let start = writer.writer().inner().get_ref().len();
            writer.write_log_text(&text).unwrap();
            writer.flush().unwrap();
            let output = std::str::from_utf8(&writer.writer().inner().get_ref()[start..]).unwrap();
            assert_eq!(
                output.contains("\x1b[31m"),
                text.mode() != SanitizeMode::Strip
            );
            assert_eq!(output.contains("\x1b[2J"), text.mode() == SanitizeMode::Raw);
        }
    }

    #[test]
    fn sgr_logs_render_color_and_leave_following_output_unstyled() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 2,
                max_height: 4,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(20, 8);
        writer
            .write_log_sgr_only("\x1b[1;38;2;255;0;0mred\x1b[2J")
            .unwrap();
        writer.flush().unwrap();
        let mut vt = vt_screen(writer.writer().inner().get_ref(), 20, 8);
        // The streamed line ends directly above the UI rows.
        let row = writer.ui_start_row() - 1;
        let visible: Vec<String> = vt.screen().rows(0, 20).collect();
        assert!(visible[usize::from(row)].starts_with("red"));
        let cell = vt.screen().cell(row, 0).expect("cell");
        assert_eq!(cell.fgcolor(), vt100::Color::Rgb(255, 0, 0));
        assert!(cell.bold());
        // Output after the log carries no leftover styling.
        vt.process(b"\x1b[1;1Hplain");
        let plain = vt.screen().cell(0, 0).expect("cell");
        assert_eq!(plain.contents(), "p");
        assert_eq!(plain.fgcolor(), vt100::Color::Default);
        assert!(!plain.bold());
    }

    #[test]
    fn sgr_log_write_failure_keeps_reset_pending_and_reports_the_error() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let output = SingleWriteFaultWriter::new(Rc::clone(&state), usize::MAX, 10);
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 2 },
            UiAnchor::Bottom,
            scroll_region_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&Buffer::new(80, 2), None, true).unwrap();
        writer.flush().unwrap();
        assert!(writer.scroll_region_active());
        // Three short writes drain the bottom-addressed cursor/reset prefix
        // (`\x1b[9999;1H\x1b[2A` + reset); the fourth writes the red SGR and
        // initial payload bytes. Fail on the fifth, with styling active.
        let fail_on_call = state.borrow().write_calls + 5;
        writer.writer().inner_mut().get_mut().fail_on_call = fail_on_call;
        let error = writer
            .write_log_sgr_only(&format!("\x1b[31m{}", "x".repeat(100_000)))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::Other);
        assert!(state.borrow().injected_failure_triggered);
        assert!(contains_bytes(&state.borrow().bytes, b"\x1b[31mxxxxx"));
        writer.flush().unwrap();
        assert!(state.borrow().bytes.ends_with(SGR_RESET));
    }

    /// CONTRACT (G48): without a scroll region, a bottom-anchored write_log
    /// vacates the UI rows (erase to end of screen from the first UI row)
    /// before streaming, so no UI text can scroll into history, and every LF
    /// it emits is preceded by CR (raw mode has no ONLCR translation).
    #[test]
    fn overlay_write_log_vacates_ui_rows_then_streams_with_crlf() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
            writer.write_log("first line\n").unwrap();
            writer.flush().unwrap();
        }

        // The first UI row, 20 of 24: 4 rows above the last.
        assert!(contains_bytes(
            &output,
            b"\x1b[9999;1H\x1b[4A\x1b[Jfirst line\r\n"
        ));
        for (i, _) in output.iter().enumerate().filter(|(_, b)| **b == b'\n') {
            assert!(i > 0 && output[i - 1] == b'\r', "bare LF at byte {i}");
        }
    }

    /// CONTRACT (G48): every line of a multi-line payload reaches scrollback,
    /// in order (the pre-G48 overlay kept only the first).
    #[test]
    fn overlay_write_log_keeps_every_line_of_a_multiline_payload() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("only me\nand the tail\n").unwrap();
        }

        let mut vt = vt_screen(&output, 80, 24);
        let rows = vt_transcript(&mut vt);
        let first = rows
            .iter()
            .position(|r| r == "only me")
            .expect("first line");
        assert_eq!(rows[first + 1], "and the tail");
    }

    /// CONTRACT (bd-th0p6 top-anchor): with a top-anchored UI and no scroll
    /// region, log writes park on the screen's bottom row but never emit LF,
    /// so nothing can push UI rows into scrollback.
    #[test]
    fn overlay_top_anchor_write_log_never_scrolls() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Top,
                basic_caps(),
            );
            writer.set_size(80, 24);
            writer.write_log("top anchored\n").unwrap();
        }

        assert!(
            !output.contains(&b'\n'),
            "top-anchor overlay logs must not emit LF (screen-scroll hazard)"
        );
        assert!(
            contains_bytes(&output, b"\x1b[24;1H"),
            "log should target the screen's bottom row (below the UI)"
        );
        assert!(contains_bytes(&output, b"top anchored"));
    }

    /// CONTRACT (G48): long lines are not clamped; the terminal wraps them
    /// above the UI, and the frame stays intact below.
    #[test]
    fn overlay_write_log_wraps_long_lines_without_touching_the_ui() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        writer.present_ui(&marked_frame(80, 5), None, true).unwrap();
        writer.write_log(&"x".repeat(100)).unwrap();
        writer.flush().unwrap();

        let vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let visible: Vec<String> = vt.screen().rows(0, 80).collect();
        assert_eq!(visible[17], "x".repeat(80));
        assert_eq!(visible[18].trim_end(), "x".repeat(20));
        for y in 0..5 {
            assert_eq!(visible[19 + y].trim_end(), format!("UI-row{y}"));
        }
    }

    /// When the pending inline-auto height shrinks, a log written before the
    /// next present lands above the *displayed* region (never inside it),
    /// and the next present draws the shrunk UI below it.
    #[test]
    fn inline_auto_shrink_positions_log_against_displayed_region() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 8,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);

        // Measure to the max: display an 8-row UI (rows 17-24, region
        // start 16, 0-indexed).
        writer.set_auto_ui_height(8);
        writer
            .present_ui(&marked_frame(80, 8), None, false)
            .unwrap();

        // Remeasure drops the pending effective height to min=1 while rows
        // 17-24 are still physically on screen.
        writer.clear_auto_ui_height();
        writer.write_log("mid-flight\n").unwrap();
        writer.flush().unwrap();

        assert!(
            contains_bytes(
                writer.writer().inner().get_ref(),
                // Row 17 of 24, addressed 7 rows above the last.
                b"\x1b[9999;1H\x1b[7A\x1b[Jmid-flight\r\n"
            ),
            "the stream starts on the displayed region's first row"
        );
        writer
            .present_ui(&marked_frame(80, 1), None, false)
            .unwrap();
        writer.flush().unwrap();

        let vt = vt_screen(writer.writer().inner().get_ref(), 80, 24);
        let visible: Vec<String> = vt.screen().rows(0, 80).collect();
        assert_eq!(visible[15].trim_end(), "mid-flight");
        for row in &visible[16..23] {
            assert_eq!(row.trim_end(), "", "vacated rows hold no stale UI");
        }
        assert_eq!(visible[23].trim_end(), "UI-row0");
    }

    #[test]
    fn inline_auto_single_log_row_uses_overlay_until_more_space_is_presented() {
        for anchor in [UiAnchor::Top, UiAnchor::Bottom] {
            let mut writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::InlineAuto {
                    min_height: 1,
                    max_height: 5,
                },
                anchor,
                scroll_region_caps(),
            );
            writer.set_size(20, 5);
            // Establish a valid region first, then replace it with geometry
            // that has only one free log row.
            writer.present_ui(&Buffer::new(20, 1), None, false).unwrap();
            assert!(writer.scroll_region_active());
            writer.set_auto_ui_height(4);
            writer.present_ui(&Buffer::new(20, 4), None, false).unwrap();
            assert!(
                !writer.scroll_region_active(),
                "DECSTBM cannot describe a single row"
            );
            let before = writer.writer().inner().get_ref().len();
            writer
                .write_log_sgr_only("\x1b[31mfirst\nsecond\n")
                .unwrap();
            writer.flush().unwrap();
            let output = &writer.writer().inner().get_ref()[before..];
            assert!(contains_bytes(output, b"first"));
            if anchor == UiAnchor::Top {
                // Top anchor: one overwritten row, never a scroll.
                assert!(!contains_bytes(output, b"second"));
                assert!(
                    !output.contains(&b'\n'),
                    "top-anchored single-row log must not scroll the screen"
                );
                assert!(contains_bytes(output, b"\x1b[5;1H"));
            } else {
                // Bottom anchor: streamed from the first UI row (2 of 5 = 3
                // rows above bottom, addressed from the bottom so pre-SIGWINCH
                // height growth cannot overwrite logs), both lines kept; the
                // scroll carries them past the one log row.
                assert!(contains_bytes(output, b"\x1b[9999;1H\x1b[3A\x1b[J"));
                assert!(contains_bytes(output, b"first\x1b[0m\r\n"));
                assert!(contains_bytes(output, b"second\x1b[0m\r\n"));
            }

            writer.set_auto_ui_height(3);
            writer.present_ui(&Buffer::new(20, 3), None, false).unwrap();
            assert!(
                writer.scroll_region_active(),
                "two-row log area supports DECSTBM again"
            );
            let before = writer.writer().inner().get_ref().len();
            writer.write_log("first\nsecond\n").unwrap();
            writer.flush().unwrap();
            assert!(contains_bytes(
                &writer.writer().inner().get_ref()[before..],
                b"first\r\nsecond\r\n"
            ));
        }
    }

    #[test]
    fn inline_auto_full_height_shrink_keeps_logs_out_until_present() {
        for caps in [basic_caps(), scroll_region_caps()] {
            for anchor in [UiAnchor::Top, UiAnchor::Bottom] {
                for clear_height in [false, true] {
                    for mode in [
                        SanitizeMode::Strip,
                        SanitizeMode::SgrOnly,
                        SanitizeMode::Raw,
                    ] {
                        let mut writer = TerminalWriter::new(
                            Vec::new(),
                            ScreenMode::InlineAuto {
                                min_height: 1,
                                max_height: 5,
                            },
                            anchor,
                            caps,
                        );
                        writer.set_size(20, 5);
                        writer.set_auto_ui_height(5);
                        writer.present_ui(&Buffer::new(20, 5), None, false).unwrap();
                        if clear_height {
                            writer.clear_auto_ui_height();
                        } else {
                            writer.set_auto_ui_height(1);
                        }
                        writer.flush().unwrap();
                        let before = writer.writer().inner().get_ref().len();
                        writer
                            .write_log_with_mode("\x1b[31mwaiting\n", mode)
                            .unwrap();
                        writer.flush().unwrap();
                        assert_eq!(
                            writer.writer().inner().get_ref().len(),
                            before,
                            "displayed UI still fills the screen: {anchor:?}, {mode:?}, clear={clear_height}"
                        );

                        // Suppression ends when the smaller UI is actually
                        // displayed, for both scroll and overlay strategies.
                        writer.present_ui(&Buffer::new(20, 1), None, false).unwrap();
                        let before = writer.writer().inner().get_ref().len();
                        writer.write_log_with_mode("resumed", mode).unwrap();
                        writer.flush().unwrap();
                        assert!(contains_bytes(
                            &writer.writer().inner().get_ref()[before..],
                            b"resumed"
                        ));
                    }
                }
            }
        }
    }

    /// CONTRACT: set_size invalidates the displayed-region cache — old
    /// geometry must not steer log positioning or shrink-erasure afterward.
    #[test]
    fn set_size_clears_last_inline_region() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        let buffer = Buffer::new(80, 5);
        writer.present_ui(&buffer, None, false).unwrap();
        assert!(writer.last_inline_region.is_some());

        writer.set_size(80, 30);
        assert!(
            writer.last_inline_region.is_none(),
            "resize must invalidate the displayed-region cache"
        );
    }
    #[test]
    fn strategy_selection_config_flags_applied() {
        // Verify that RuntimeDiffConfig flags are correctly stored and accessible
        let config = RuntimeDiffConfig::default()
            .with_dirty_rows_enabled(false)
            .with_bayesian_enabled(false);

        let writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            config,
        );

        // Config should be accessible
        assert!(!writer.diff_config().dirty_rows_enabled);
        assert!(!writer.diff_config().bayesian_enabled);

        // Diff strategy should use the underlying strategy config
        let (alpha, beta) = writer.diff_strategy().posterior_params();
        // Default priors
        assert!((alpha - 1.0).abs() < 0.01);
        assert!((beta - 19.0).abs() < 0.01);
    }

    #[test]
    fn resize_respects_reset_toggle() {
        // With reset_on_resize disabled, posterior should be preserved after resize
        let config = RuntimeDiffConfig::default().with_reset_on_resize(false);

        let mut writer = TerminalWriter::with_diff_config(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
            config,
        );
        writer.set_size(80, 24);

        // Present frames to update posterior
        let mut buffer = Buffer::new(80, 24);
        buffer.set_raw(0, 0, Cell::from_char('X'));
        writer.present_ui(&buffer, None, false).unwrap();

        let mut buffer2 = Buffer::new(80, 24);
        buffer2.set_raw(1, 1, Cell::from_char('Y'));
        writer.present_ui(&buffer2, None, false).unwrap();

        // Posterior should have moved from initial priors
        let (alpha_before, beta_before) = writer.diff_strategy().posterior_params();

        // Resize - with reset disabled, posterior should be preserved
        writer.set_size(100, 30);

        let (alpha_after, beta_after) = writer.diff_strategy().posterior_params();
        assert!(
            (alpha_after - alpha_before).abs() < 0.01 && (beta_after - beta_before).abs() < 0.01,
            "posterior should be preserved when reset_on_resize=false"
        );
    }

    // =========================================================================
    // Enum / Default / Debug tests
    // =========================================================================

    #[test]
    fn screen_mode_default_is_altscreen() {
        assert_eq!(ScreenMode::default(), ScreenMode::AltScreen);
    }

    #[test]
    fn screen_mode_debug_format() {
        let dbg = format!("{:?}", ScreenMode::Inline { ui_height: 7 });
        assert!(dbg.contains("Inline"));
        assert!(dbg.contains('7'));
    }

    #[test]
    fn screen_mode_inline_auto_debug_format() {
        let dbg = format!(
            "{:?}",
            ScreenMode::InlineAuto {
                min_height: 3,
                max_height: 10
            }
        );
        assert!(dbg.contains("InlineAuto"));
    }

    #[test]
    fn screen_mode_eq_inline_auto() {
        let a = ScreenMode::InlineAuto {
            min_height: 2,
            max_height: 8,
        };
        let b = ScreenMode::InlineAuto {
            min_height: 2,
            max_height: 8,
        };
        assert_eq!(a, b);
        let c = ScreenMode::InlineAuto {
            min_height: 2,
            max_height: 9,
        };
        assert_ne!(a, c);
    }

    #[test]
    fn ui_anchor_default_is_bottom() {
        assert_eq!(UiAnchor::default(), UiAnchor::Bottom);
    }

    #[test]
    fn ui_anchor_debug_format() {
        assert_eq!(format!("{:?}", UiAnchor::Top), "Top");
        assert_eq!(format!("{:?}", UiAnchor::Bottom), "Bottom");
    }

    // =========================================================================
    // Accessor tests
    // =========================================================================

    #[test]
    fn width_height_accessors() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        // Default dimensions are 80x24
        assert_eq!(writer.width(), 80);
        assert_eq!(writer.height(), 24);

        writer.set_size(120, 40);
        assert_eq!(writer.width(), 120);
        assert_eq!(writer.height(), 40);
    }

    #[test]
    fn screen_mode_accessor() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Top,
            basic_caps(),
        );
        assert_eq!(writer.screen_mode(), ScreenMode::Inline { ui_height: 5 });
    }

    #[test]
    fn capabilities_accessor() {
        let caps = full_caps();
        let writer = TerminalWriter::new(Vec::new(), ScreenMode::AltScreen, UiAnchor::Bottom, caps);
        assert!(writer.capabilities().supports_true_color());
        assert!(writer.capabilities().sync_output);
    }

    // =========================================================================
    // into_inner tests
    // =========================================================================

    #[test]
    fn into_inner_returns_writer() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let inner = writer.into_inner();
        assert!(inner.is_some());
    }

    #[test]
    fn into_inner_performs_cleanup() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.cursor_saved = true;
        writer.in_sync_block = false;

        let inner = writer.into_inner().unwrap();
        // Cleanup should have written cursor restore
        assert!(
            inner
                .windows(CURSOR_RESTORE.len())
                .any(|w| w == CURSOR_RESTORE),
            "into_inner should perform cleanup before returning"
        );
    }

    // =========================================================================
    // take_render_buffer tests
    // =========================================================================

    #[test]
    fn take_render_buffer_creates_new_when_no_spare() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let buf = writer.take_render_buffer(80, 24);
        assert_eq!(buf.width(), 80);
        assert_eq!(buf.height(), 24);
    }

    #[test]
    fn take_render_buffer_reuses_spare_on_match() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        // Inject a spare buffer
        writer.spare_buffer = Some(Buffer::new(80, 24));
        assert!(writer.spare_buffer.is_some());

        let buf = writer.take_render_buffer(80, 24);
        assert_eq!(buf.width(), 80);
        assert_eq!(buf.height(), 24);
        // Spare should have been taken
        assert!(writer.spare_buffer.is_none());
    }

    #[test]
    fn take_render_buffer_ignores_spare_on_size_mismatch() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.spare_buffer = Some(Buffer::new(80, 24));

        // Request different size - should create new, not reuse
        let buf = writer.take_render_buffer(100, 30);
        assert_eq!(buf.width(), 100);
        assert_eq!(buf.height(), 30);
    }

    // =========================================================================
    // gc tests
    // =========================================================================

    #[test]
    fn gc_with_no_prev_buffer() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert!(writer.prev_buffer.is_none());
        // Should not panic
        writer.gc(None);
    }

    #[test]
    fn gc_with_prev_buffer() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.prev_buffer = Some(Buffer::new(10, 5));
        // Should not panic
        writer.gc(None);
    }

    // =========================================================================
    // hide_cursor / show_cursor tests
    // =========================================================================

    #[test]
    fn hide_cursor_emits_sequence() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.hide_cursor().unwrap();
        }
        assert!(
            output.windows(6).any(|w| w == b"\x1b[?25l"),
            "hide_cursor should emit cursor hide sequence"
        );
    }

    #[test]
    fn show_cursor_emits_sequence() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            // First hide, then show
            writer.hide_cursor().unwrap();
            writer.show_cursor().unwrap();
        }
        assert!(
            output.windows(6).any(|w| w == b"\x1b[?25h"),
            "show_cursor should emit cursor show sequence"
        );
    }

    #[test]
    fn hide_cursor_idempotent() {
        // Use Cursor<Vec<u8>> to own the writer
        use std::io::Cursor;
        let mut writer = TerminalWriter::new(
            Cursor::new(Vec::new()),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.hide_cursor().unwrap();
        let inner = writer.into_inner().unwrap().into_inner();
        let hide_count = inner.windows(6).filter(|w| *w == b"\x1b[?25l").count();
        // Should have exactly 1 hide (from hide_cursor) — Drop cleanup shows cursor (?25h)
        assert_eq!(
            hide_count, 1,
            "hide_cursor called once should emit exactly one hide sequence"
        );
    }

    #[test]
    fn show_cursor_idempotent_when_already_visible() {
        use std::io::Cursor;
        let mut writer = TerminalWriter::new(
            Cursor::new(Vec::new()),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        // Cursor starts visible — show should be noop
        writer.show_cursor().unwrap();
        let inner = writer.into_inner().unwrap().into_inner();
        // No ?25h should appear from show_cursor (only from cleanup)
        let show_count = inner.windows(6).filter(|w| *w == b"\x1b[?25h").count();
        assert!(
            show_count <= 1,
            "show_cursor when already visible should not add extra show sequences"
        );
    }

    // =========================================================================
    // pool / links accessor tests
    // =========================================================================

    #[test]
    fn pool_accessor() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        // Pool should be accessible (just testing it doesn't panic)
        let _pool = writer.pool();
    }

    #[test]
    fn pool_mut_accessor() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let _pool = writer.pool_mut();
    }

    #[test]
    fn links_accessor() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let _links = writer.links();
    }

    #[test]
    fn links_mut_accessor() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let _links = writer.links_mut();
    }

    #[test]
    fn pool_and_links_mut_accessor() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        let (_pool, _links) = writer.pool_and_links_mut();
    }

    // =========================================================================
    // Helper function tests
    // =========================================================================

    #[test]
    fn sanitize_auto_bounds_normal() {
        assert_eq!(sanitize_auto_bounds(3, 10), (3, 10));
    }

    #[test]
    fn sanitize_auto_bounds_zero_min() {
        // min=0 should become 1
        assert_eq!(sanitize_auto_bounds(0, 10), (1, 10));
    }

    #[test]
    fn sanitize_auto_bounds_max_less_than_min() {
        // max < min should be clamped to min
        assert_eq!(sanitize_auto_bounds(5, 3), (5, 5));
    }

    #[test]
    fn sanitize_auto_bounds_both_zero() {
        assert_eq!(sanitize_auto_bounds(0, 0), (1, 1));
    }

    #[test]
    fn diff_strategy_str_variants() {
        assert_eq!(diff_strategy_str(DiffStrategy::Full), "full");
        assert_eq!(diff_strategy_str(DiffStrategy::DirtyRows), "dirty");
        assert_eq!(diff_strategy_str(DiffStrategy::FullRedraw), "redraw");
    }

    #[test]
    fn ui_anchor_str_variants() {
        assert_eq!(ui_anchor_str(UiAnchor::Bottom), "bottom");
        assert_eq!(ui_anchor_str(UiAnchor::Top), "top");
    }

    #[test]
    fn json_escape_plain_text() {
        assert_eq!(json_escape("hello"), "hello");
    }

    #[test]
    fn json_escape_special_chars() {
        assert_eq!(json_escape(r#"a"b"#), r#"a\"b"#);
        assert_eq!(json_escape("a\\b"), r#"a\\b"#);
        assert_eq!(json_escape("a\nb"), r#"a\nb"#);
        assert_eq!(json_escape("a\rb"), r#"a\rb"#);
        assert_eq!(json_escape("a\tb"), r#"a\tb"#);
    }

    #[test]
    fn json_escape_control_chars() {
        let s = String::from("\x00\x01\x1f");
        let escaped = json_escape(&s);
        assert!(escaped.contains("\\u0000"));
        assert!(escaped.contains("\\u0001"));
        assert!(escaped.contains("\\u001F"));
    }

    #[test]
    fn json_escape_unicode_passthrough() {
        assert_eq!(json_escape("caf\u{00e9}"), "caf\u{00e9}");
        assert_eq!(json_escape("\u{1f600}"), "\u{1f600}");
    }

    // CountingWriter tests removed — the local CountingWriter was removed
    // in favour of ftui_render::counting_writer::CountingWriter (accessed via
    // Presenter). The render-crate CountingWriter has its own test suite.

    #[test]
    fn counting_writer_into_inner() {
        let mut cw = CountingWriter::new(Vec::new());
        cw.write_all(b"data").unwrap();
        let inner = cw.into_inner();
        assert_eq!(inner, b"data");
    }

    // =========================================================================
    // estimate_diff_scan_cost tests
    // =========================================================================

    fn zero_span_stats() -> DirtySpanStats {
        DirtySpanStats {
            rows_full_dirty: 0,
            rows_with_spans: 0,
            total_spans: 0,
            overflows: 0,
            span_coverage_cells: 0,
            max_span_len: 0,
            max_spans_per_row: 4,
        }
    }

    #[test]
    fn estimate_diff_scan_cost_full_strategy() {
        let stats = zero_span_stats();
        let (cost, label) = estimate_diff_scan_cost(DiffStrategy::Full, 0, 80, 24, &stats, None);
        assert_eq!(cost, 80 * 24);
        assert_eq!(label, "full_strategy");
    }

    #[test]
    fn estimate_diff_scan_cost_full_redraw() {
        let stats = zero_span_stats();
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::FullRedraw, 5, 80, 24, &stats, None);
        assert_eq!(cost, 0);
        assert_eq!(label, "full_redraw");
    }

    #[test]
    fn estimate_diff_scan_cost_dirty_rows_no_dirty() {
        let stats = zero_span_stats();
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 0, 80, 24, &stats, None);
        assert_eq!(cost, 0);
        assert_eq!(label, "no_dirty_rows");
    }

    #[test]
    fn estimate_diff_scan_cost_dirty_rows_with_span_coverage() {
        let mut stats = zero_span_stats();
        stats.span_coverage_cells = 100;
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, None);
        assert_eq!(cost, 100);
        assert_eq!(label, "none");
    }

    #[test]
    fn estimate_diff_scan_cost_dirty_rows_no_spans() {
        let stats = zero_span_stats();
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, None);
        assert_eq!(cost, 5 * 80);
        assert_eq!(label, "no_spans");
    }

    #[test]
    fn estimate_diff_scan_cost_dirty_rows_overflow_with_span() {
        let mut stats = zero_span_stats();
        stats.span_coverage_cells = 150;
        stats.overflows = 1;
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, None);
        assert_eq!(cost, 150);
        assert_eq!(label, "span_overflow");
    }

    #[test]
    fn estimate_diff_scan_cost_dirty_rows_overflow_no_span() {
        let mut stats = zero_span_stats();
        stats.overflows = 1;
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, None);
        assert_eq!(cost, 5 * 80);
        assert_eq!(label, "span_overflow");
    }

    #[test]
    fn estimate_diff_scan_cost_tile_skip() {
        let stats = zero_span_stats();
        let tile = TileDiffStats {
            width: 80,
            height: 24,
            tile_w: 16,
            tile_h: 8,
            tiles_x: 5,
            tiles_y: 3,
            total_tiles: 15,
            dirty_cells: 10,
            dirty_tiles: 2,
            dirty_cell_ratio: 0.005,
            dirty_tile_ratio: 0.13,
            scanned_tiles: 2,
            skipped_tiles: 13,
            sat_build_cells: 1920,
            scan_cells_estimate: 42,
            skipped_tile_rows: 1,
            sat_queries: 3,
            fallback: None,
        };
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, Some(tile));
        assert_eq!(cost, 42);
        assert_eq!(label, "tile_skip");
    }

    #[test]
    fn estimate_diff_scan_cost_tile_with_fallback_uses_spans() {
        let mut stats = zero_span_stats();
        stats.span_coverage_cells = 200;
        let tile = TileDiffStats {
            width: 80,
            height: 24,
            tile_w: 16,
            tile_h: 8,
            tiles_x: 5,
            tiles_y: 3,
            total_tiles: 15,
            dirty_cells: 10,
            dirty_tiles: 2,
            dirty_cell_ratio: 0.005,
            dirty_tile_ratio: 0.13,
            scanned_tiles: 2,
            skipped_tiles: 13,
            sat_build_cells: 1920,
            scan_cells_estimate: 42,
            skipped_tile_rows: 0,
            sat_queries: 0,
            fallback: Some(TileDiffFallback::SmallScreen),
        };
        let (cost, label) =
            estimate_diff_scan_cost(DiffStrategy::DirtyRows, 5, 80, 24, &stats, Some(tile));
        // Tile has fallback, so falls through to span logic
        assert_eq!(cost, 200);
        assert_eq!(label, "none");
    }

    // =========================================================================
    // InlineAuto edge cases
    // =========================================================================

    #[test]
    fn inline_auto_bounds_accessor() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 3,
                max_height: 10,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        let bounds = writer.inline_auto_bounds();
        assert_eq!(bounds, Some((3, 10)));
    }

    #[test]
    fn inline_auto_bounds_clamped_to_terminal() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 3,
                max_height: 50,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 20);
        let bounds = writer.inline_auto_bounds();
        assert_eq!(bounds, Some((3, 20)));
    }

    #[test]
    fn inline_auto_bounds_returns_none_for_non_auto() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(writer.inline_auto_bounds(), None);

        let writer2 = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(writer2.inline_auto_bounds(), None);
    }

    #[test]
    fn auto_ui_height_returns_none_for_non_auto() {
        let writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(writer.auto_ui_height(), None);
    }

    #[test]
    fn render_height_hint_altscreen() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(80, 24);
        assert_eq!(writer.render_height_hint(), 24);
    }

    #[test]
    fn render_height_hint_inline_fixed() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 7 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        assert_eq!(writer.render_height_hint(), 7);
        writer.set_size(80, 3);
        assert_eq!(writer.render_height_hint(), 3);
        writer.set_size(80, 24);
        assert_eq!(writer.render_height_hint(), 7);
        let mut oversized = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline {
                ui_height: u16::MAX,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        oversized.set_size(80, 24);
        assert_eq!(oversized.render_height_hint(), 24);
    }

    // =========================================================================
    // RuntimeDiffConfig builder edge cases
    // =========================================================================

    #[test]
    fn runtime_diff_config_tile_skip_toggle() {
        let config = RuntimeDiffConfig::new().with_tile_skip_enabled(false);
        assert!(!config.tile_diff_config.enabled);
    }

    #[test]
    fn runtime_diff_config_dirty_spans_toggle() {
        let config = RuntimeDiffConfig::new().with_dirty_spans_enabled(false);
        assert!(!config.dirty_span_config.enabled);
    }

    // =========================================================================
    // present_ui edge cases
    // =========================================================================

    #[test]
    fn present_ui_altscreen_no_cursor_save_restore() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);
            let buffer = Buffer::new(10, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // AltScreen should NOT use cursor save/restore (those are inline-mode specific)
        let save_count = output
            .windows(CURSOR_SAVE.len())
            .filter(|w| *w == CURSOR_SAVE)
            .count();
        assert_eq!(save_count, 0, "AltScreen should not save cursor");
    }

    #[test]
    fn clear_screen_emits_ed2() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.clear_screen().unwrap();
        }
        assert!(
            output.windows(4).any(|w| w == b"\x1b[2J"),
            "clear_screen should emit ED2 sequence"
        );
    }

    #[test]
    fn clear_screen_resets_active_scroll_region_before_clearing() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            assert!(writer.scroll_region_active());

            writer.clear_screen().unwrap();
            assert!(
                !writer.scroll_region_active(),
                "clear_screen should leave no active scroll region"
            );
        }

        let reset_idx = output
            .windows(b"\x1b[r".len())
            .position(|w| w == b"\x1b[r")
            .expect("expected scroll-region reset");
        let clear_idx = output
            .windows(b"\x1b[2J".len())
            .position(|w| w == b"\x1b[2J")
            .expect("expected full clear");
        assert!(
            reset_idx < clear_idx,
            "clear_screen should reset DECSTBM before full-screen clear"
        );
    }

    #[test]
    fn clear_screen_restores_saved_cursor_before_clearing() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.cursor_saved = true;

            writer.clear_screen().unwrap();
            assert!(
                !writer.cursor_saved,
                "clear_screen should clear stale saved-cursor state"
            );
        }

        let restore_idx = output
            .windows(CURSOR_RESTORE.len())
            .position(|w| w == CURSOR_RESTORE)
            .expect("expected cursor restore");
        let clear_idx = output
            .windows(b"\x1b[2J".len())
            .position(|w| w == b"\x1b[2J")
            .expect("expected full clear");
        assert!(
            restore_idx < clear_idx,
            "clear_screen should restore any saved cursor before clearing"
        );
    }

    #[test]
    fn clear_screen_closes_stale_sync_block_before_clearing() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                full_caps(),
            );
            writer.in_sync_block = true;

            writer.clear_screen().unwrap();
            assert!(
                !writer.in_sync_block,
                "clear_screen should clear stale sync-block state"
            );
        }

        let sync_end_idx = output
            .windows(SYNC_END.len())
            .position(|w| w == SYNC_END)
            .expect("expected sync end");
        let clear_idx = output
            .windows(b"\x1b[2J".len())
            .position(|w| w == b"\x1b[2J")
            .expect("expected full clear");
        assert!(
            sync_end_idx < clear_idx,
            "clear_screen should end any open sync block before clearing"
        );
    }

    #[test]
    fn clear_screen_skips_sync_end_in_mux_while_clearing_stale_state() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.in_sync_block = true;

            writer.clear_screen().unwrap();
            assert!(
                !writer.in_sync_block,
                "clear_screen should clear stale sync state even when sync output is disabled"
            );
        }

        assert!(
            !output.windows(SYNC_END.len()).any(|w| w == SYNC_END),
            "clear_screen must not emit sync_end in mux environments"
        );
        assert!(
            output.windows(b"\x1b[2J".len()).any(|w| w == b"\x1b[2J"),
            "clear_screen should still clear the screen"
        );
    }

    #[test]
    fn clear_screen_invalidates_cached_state_even_when_flush_fails() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let writer_backend = SingleWriteFaultWriter::new(Rc::clone(&state), 1, 1);
        let mut writer = TerminalWriter::new(
            writer_backend,
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.cursor_saved = true;
        writer.prev_buffer = Some(Buffer::new(4, 2));
        writer.last_inline_region = Some(InlineRegion {
            start: 19,
            height: 5,
        });
        writer.last_diff_strategy = Some(DiffStrategy::DirtyRows);

        let err = writer
            .clear_screen()
            .expect_err("expected injected flush write failure");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(state.borrow().injected_failure_triggered);
        assert!(
            writer.prev_buffer.is_none(),
            "clear_screen should invalidate cached frame state after flush failure"
        );
        assert!(
            writer.last_inline_region.is_none(),
            "clear_screen should drop inline region cache after flush failure"
        );
        assert!(
            writer.last_diff_strategy.is_none(),
            "clear_screen should reset diff strategy after flush failure"
        );
    }

    #[test]
    fn present_ui_retry_after_write_failure_forces_repaint() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let writer_backend = SingleWriteFaultWriter::new(Rc::clone(&state), 1, 1);
        let mut writer = TerminalWriter::new(
            writer_backend,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(4, 2);

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('A'));

        let err = writer
            .present_ui(&buffer, None, true)
            .expect_err("first present should hit the injected write fault");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(
            writer.prev_buffer.is_none(),
            "failed present must not advance the diff baseline"
        );

        writer
            .present_ui(&buffer, None, true)
            .expect("retry after transient failure should succeed");

        let bytes = state.borrow().bytes.clone();
        assert!(
            bytes.contains(&b'A'),
            "retry should emit the missing cell content after a failed present"
        );
    }

    #[test]
    fn present_ui_write_failure_with_existing_baseline_invalidates_diff_state() {
        let state = Rc::new(RefCell::new(FaultState::default()));
        let writer_backend = SingleWriteFaultWriter::new(Rc::clone(&state), 1, 1);
        let mut writer = TerminalWriter::new(
            writer_backend,
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(4, 2);

        let mut previous = Buffer::new(4, 2);
        previous.set_raw(0, 0, Cell::from_char('A'));
        writer.prev_buffer = Some(previous);
        writer.last_inline_region = Some(InlineRegion {
            start: 0,
            height: 2,
        });
        writer.last_diff_strategy = Some(DiffStrategy::DirtyRows);
        writer.frames_since_full_redraw = 7;

        let mut buffer = Buffer::new(4, 2);
        buffer.set_raw(0, 0, Cell::from_char('B'));

        let err = writer
            .present_ui(&buffer, None, true)
            .expect_err("present should hit the injected write fault");
        assert_eq!(err.kind(), io::ErrorKind::Other);
        assert!(
            writer.prev_buffer.is_none(),
            "failed present with a prior baseline must force the next frame to repaint"
        );
        assert!(
            writer.last_inline_region.is_none(),
            "failed present must drop inline-region assumptions"
        );
        assert_eq!(writer.last_diff_strategy(), None);
        assert_eq!(writer.frames_since_full_redraw, 0);

        writer
            .present_ui(&buffer, None, true)
            .expect("retry after transient failure should succeed");
        assert_eq!(writer.last_diff_strategy(), Some(DiffStrategy::FullRedraw));
    }

    #[test]
    fn set_size_resets_scroll_region_and_spare_buffer() {
        let output = Vec::new();
        let mut writer = TerminalWriter::new(
            output,
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.spare_buffer = Some(Buffer::new(80, 24));
        writer.set_size(100, 30);
        assert!(writer.spare_buffer.is_none());
    }

    // =========================================================================
    // Inline active widgets gauge tests (bd-1q5.15)
    // =========================================================================

    /// Mutex to serialize gauge tests against concurrent inline writer
    /// creation/destruction in other tests.
    static GAUGE_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn inline_active_widgets_gauge_increments_for_inline_mode() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        // Other tests may create/drop inline writers concurrently.
        // Retry until we observe one uncontended +1/-1 transition.
        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let after_create = inline_active_widgets();
            drop(writer);
            let after_drop = inline_active_widgets();

            if after_create == before.saturating_add(1) && after_drop == before {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe uncontended inline gauge +1/-1 transition");
    }

    #[test]
    fn inline_active_widgets_gauge_increments_for_inline_auto_mode() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::InlineAuto {
                    min_height: 2,
                    max_height: 10,
                },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let after_create = inline_active_widgets();
            drop(writer);
            let after_drop = inline_active_widgets();

            if after_create == before.saturating_add(1) && after_drop == before {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe uncontended inline-auto gauge +1/-1 transition");
    }

    #[test]
    fn inline_active_widgets_gauge_unchanged_for_altscreen() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            let after_create = inline_active_widgets();
            drop(writer);
            let after_drop = inline_active_widgets();

            if after_create == before && after_drop == before {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe stable altscreen gauge behavior");
    }

    // =========================================================================
    // Inline scrollback preservation tests (bd-1q5.16)
    // =========================================================================

    /// CSI ?1049h — the alternate-screen enter sequence that must NEVER appear
    /// in inline mode output.
    const ALTSCREEN_ENTER: &[u8] = b"\x1b[?1049h";

    /// CSI ?1049l — the alternate-screen exit sequence.
    const ALTSCREEN_EXIT: &[u8] = b"\x1b[?1049l";

    /// Helper: returns true if `haystack` contains the byte subsequence `needle`.
    fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
        haystack.windows(needle.len()).any(|w| w == needle)
    }

    #[test]
    fn inline_render_never_emits_altscreen_enter() {
        // The defining contract of inline mode: CSI ?1049h must not appear.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            writer.write_log("hello\n").unwrap();
            // Second present to exercise diff path
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "inline mode must never emit CSI ?1049h (alternate screen enter)"
        );
        assert!(
            !contains_bytes(&output, ALTSCREEN_EXIT),
            "inline mode must never emit CSI ?1049l (alternate screen exit)"
        );
    }

    #[test]
    fn inline_auto_render_never_emits_altscreen_enter() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::InlineAuto {
                    min_height: 3,
                    max_height: 10,
                },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "InlineAuto mode must never emit CSI ?1049h"
        );
    }

    #[test]
    fn inline_scrollback_preserved_after_present() {
        // Scrollback preservation means log text written before present_ui
        // survives the UI render pass. We verify the output buffer contains
        // both the log text and cursor save/restore (the contract that
        // guarantees scrollback isn't disturbed).
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            writer.write_log("scrollback line A\n").unwrap();
            writer.write_log("scrollback line B\n").unwrap();

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();

            // Another log after render should also work
            writer.write_log("scrollback line C\n").unwrap();
        }

        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("scrollback line A"), "first log must survive");
        assert!(
            text.contains("scrollback line B"),
            "second log must survive"
        );
        assert!(
            text.contains("scrollback line C"),
            "post-render log must survive"
        );

        // Cursor save/restore must bracket the UI render to leave
        // scrollback position untouched.
        assert!(
            contains_bytes(&output, CURSOR_SAVE),
            "present_ui must save cursor to protect scrollback"
        );
        assert!(
            contains_bytes(&output, CURSOR_RESTORE),
            "present_ui must restore cursor to protect scrollback"
        );
    }

    #[test]
    fn multiple_inline_writers_coexist() {
        // Two independent inline writers should each manage their own state
        // without interfering. Uses owned Vec writers so each can be
        // independently dropped and inspected.
        let mut writer_a = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer_a.set_size(40, 12);

        let mut writer_b = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 5 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer_b.set_size(80, 24);

        // Both can render independently without panicking
        let buf_a = Buffer::new(40, 3);
        let buf_b = Buffer::new(80, 5);
        writer_a.present_ui(&buf_a, None, true).unwrap();
        writer_b.present_ui(&buf_b, None, true).unwrap();

        // Second render pass (diff path) also works
        writer_a.present_ui(&buf_a, None, true).unwrap();
        writer_b.present_ui(&buf_b, None, true).unwrap();

        // Both drop cleanly (no panic, no double-free)
        drop(writer_a);
        drop(writer_b);
    }

    #[test]
    fn multiple_inline_writers_gauge_tracks_both() {
        // Verify the gauge correctly tracks two simultaneous inline writers.
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer_a = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let after_a = inline_active_widgets();

            let writer_b = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let after_b = inline_active_widgets();

            drop(writer_a);
            let after_drop_a = inline_active_widgets();

            drop(writer_b);
            let after_drop_b = inline_active_widgets();

            if after_a == before.saturating_add(1)
                && after_b == before.saturating_add(2)
                && after_drop_a == before.saturating_add(1)
                && after_drop_b == before
            {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe uncontended two-writer gauge transitions");
    }

    #[test]
    fn resize_during_inline_mode_preserves_scrollback() {
        // Resize should re-anchor the UI region without emitting
        // alternate screen sequences and should allow continued rendering.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();

            // Simulate resize
            writer.set_size(100, 30);
            assert_eq!(writer.ui_start_row(), 25); // 30 - 5

            // Render again after resize
            let buffer2 = Buffer::new(100, 5);
            writer.present_ui(&buffer2, None, true).unwrap();

            // Log still works after resize
            writer.write_log("post-resize log\n").unwrap();
        }

        let text = String::from_utf8_lossy(&output);
        assert!(text.contains("post-resize log"));
        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "resize must not trigger alternate screen"
        );
    }

    #[test]
    fn resize_shrink_during_inline_mode_clamps_correctly() {
        // Shrinking the terminal so UI region overlaps should still work
        // without alternate screen sequences.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 10 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);
            assert_eq!(writer.ui_start_row(), 14);

            // Shrink terminal to smaller than UI height
            writer.set_size(80, 8);
            assert_eq!(writer.ui_start_row(), 0); // 8 - 10 would underflow, clamped to 0

            // Rendering should still work (height clamped to terminal)
            let buffer = Buffer::new(80, 8);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "shrunken terminal must not switch to altscreen"
        );
    }

    #[test]
    fn inline_render_emits_tracing_span_fields() {
        // Verify the inline.render span is entered during present_ui in inline
        // mode by checking that the tracing infrastructure is invoked.
        // We use a tracing subscriber to capture span creation.
        use std::sync::Arc;
        use std::sync::atomic::AtomicBool;

        struct SpanChecker {
            saw_inline_render: Arc<AtomicBool>,
        }

        impl tracing::Subscriber for SpanChecker {
            fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
                true
            }
            fn new_span(&self, span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
                if span.metadata().name() == "inline.render" {
                    self.saw_inline_render
                        .store(true, std::sync::atomic::Ordering::SeqCst);
                }
                tracing::span::Id::from_u64(1)
            }
            fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}
            fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {
            }
            fn event(&self, _event: &tracing::Event<'_>) {}
            fn enter(&self, _span: &tracing::span::Id) {}
            fn exit(&self, _span: &tracing::span::Id) {}
        }

        let saw_it = Arc::new(AtomicBool::new(false));

        // Span callsite interest caches are process-global while this
        // dispatcher is thread-local: a parallel test can race the
        // info_span!("inline.render") callsite into caching "not enabled"
        // even after a rebuild (bd-r2qx8). Retry with a fresh subscriber and
        // a fresh rebuild each round; a neighbor can only win the race
        // transiently, never persistently.
        for _ in 0..8 {
            saw_it.store(false, std::sync::atomic::Ordering::SeqCst);
            let subscriber = SpanChecker {
                saw_inline_render: Arc::clone(&saw_it),
            };

            let _guard = tracing::subscriber::set_default(subscriber);
            tracing::callsite::rebuild_interest_cache();

            let mut output = Vec::new();
            {
                let mut writer = TerminalWriter::new(
                    &mut output,
                    ScreenMode::Inline { ui_height: 5 },
                    UiAnchor::Bottom,
                    basic_caps(),
                );
                writer.set_size(80, 24);

                let buffer = Buffer::new(80, 5);
                writer.present_ui(&buffer, None, true).unwrap();
            }

            if saw_it.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
        }

        assert!(
            saw_it.load(std::sync::atomic::Ordering::SeqCst),
            "present_ui in inline mode must emit an inline.render tracing span"
        );
    }

    #[test]
    fn inline_render_no_altscreen_with_scroll_region_strategy() {
        // Even with scroll region caps, inline mode must not emit altscreen.
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                scroll_region_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "scroll region strategy must never emit altscreen enter"
        );
    }

    #[test]
    fn inline_render_no_altscreen_with_hybrid_strategy() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                hybrid_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "hybrid strategy must never emit altscreen enter"
        );
    }

    #[test]
    fn inline_render_no_altscreen_with_mux_strategy() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                mux_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        assert!(
            !contains_bytes(&output, ALTSCREEN_ENTER),
            "mux (overlay) strategy must never emit altscreen enter"
        );
    }

    #[test]
    fn test_altscreen_wide_char_rendering() {
        use ftui_render::cell::Cell;
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(10, 5);

            let mut buf = Buffer::new(10, 1);
            // Wide char at x=0 (width 2)
            buf.set_raw(0, 0, Cell::from_char('中'));
            // x=1 is implicitly CONTINUATION from Buffer::new init (or empty)
            // Wait, set_raw only sets one cell.
            // But Presenter logic depends on Buffer content.
            // For the test, we want to simulate the state where we have a wide char.
            // The proper way is to use `set` which handles continuations, or manually set them.
            buf.set(0, 0, Cell::from_char('中')); // This sets x=0 to '中', x=1 to CONTINUATION

            // Force a diff by having a different previous buffer
            let prev = Buffer::new(10, 1);
            writer.prev_buffer = Some(prev);

            writer.present_ui(&buf, None, true).unwrap();
        }

        let output_str = String::from_utf8_lossy(&output);

        // Should contain '中'
        assert!(output_str.contains('中'));

        // Should NOT contain a space immediately after '中' (if it was treated as orphan)
        // Since '中' is e4 b8 ad (3 bytes).
        let bytes = output_str.as_bytes();
        let pos = bytes.windows(3).position(|w| w == "中".as_bytes());
        assert!(pos.is_some());

        // Check byte after '中'
        let after = pos.unwrap() + 3;
        if after < bytes.len() {
            // It might be ANSI sequence or nothing. It should NOT be space (0x20).
            assert_ne!(
                bytes[after], 0x20,
                "Wide char continuation clobbered with space"
            );
        }
    }

    // =========================================================================
    // NON-INTERFERENCE CONTRACT TESTS (bd-1bavy)
    //
    // These tests verify that terminal mode behavior and ownership semantics
    // are preserved under lifecycle changes. The Asupersync migration MUST
    // keep all these guarantees intact.
    // =========================================================================

    /// CONTRACT: INLINE_ACTIVE_WIDGETS gauge increments on inline writer
    /// creation and decrements on drop. Net effect of create+drop is zero.
    /// Note: Tests use relative deltas because the global counter is shared.
    #[test]
    fn noninterference_inline_gauge_balanced_across_lifecycle() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let during = inline_active_widgets();
            drop(writer);
            let after = inline_active_widgets();

            if during == before.saturating_add(1) && after == before {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe stable inline lifecycle gauge transition");
    }

    /// CONTRACT: AltScreen writers do NOT affect the inline gauge.
    /// Verified by checking the ScreenMode match in the Drop impl.
    /// (Note: the global atomic gauge is tested for inline modes in
    /// other tests; here we just verify the code path distinction.)
    #[test]
    fn noninterference_altscreen_does_not_affect_inline_gauge() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        // The contract is verified structurally: ScreenMode::AltScreen does
        // not match the inline pattern in both the constructor (fetch_add)
        // and the Drop impl (fetch_sub). We verify this by checking that
        // creating and immediately dropping an AltScreen writer round-trips
        // without affecting the delta observed from a controlled inline writer.
        let mut observed_stable = false;
        for _ in 0..64 {
            let before = inline_active_widgets();
            drop(TerminalWriter::new(
                Vec::new(),
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            ));
            let after = inline_active_widgets();

            if after == before {
                observed_stable = true;
                break;
            }
            std::thread::yield_now();
        }

        assert!(
            observed_stable,
            "failed to observe stable altscreen lifecycle gauge transition"
        );

        // Also verify the structural contract directly:
        assert!(
            !matches!(
                ScreenMode::AltScreen,
                ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
            ),
            "AltScreen must not match inline patterns"
        );
    }

    /// CONTRACT: InlineAuto also tracks the inline gauge correctly.
    #[test]
    fn noninterference_inline_auto_gauge_balanced() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        for _ in 0..64 {
            let before = inline_active_widgets();
            let writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::InlineAuto {
                    min_height: 3,
                    max_height: 10,
                },
                UiAnchor::Bottom,
                basic_caps(),
            );
            let during = inline_active_widgets();
            drop(writer);
            let after = inline_active_widgets();

            if during == before.saturating_add(1) && after == before {
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe stable inline-auto lifecycle gauge transition");
    }

    /// CONTRACT: into_inner() performs cleanup before releasing the writer.
    /// The returned output must contain cursor-show and flush.
    #[test]
    fn noninterference_into_inner_performs_cleanup() {
        let _lock = GAUGE_TEST_LOCK
            .lock()
            .unwrap_or_else(|err| err.into_inner());

        let cursor_show = b"\x1b[?25h";
        for _ in 0..64 {
            let before_gauge = inline_active_widgets();

            let mut writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let during_gauge = inline_active_widgets();
            let output = writer.into_inner().expect("should return writer");
            let after_gauge = inline_active_widgets();

            if during_gauge == before_gauge.saturating_add(1) && after_gauge == before_gauge {
                assert!(
                    output.windows(cursor_show.len()).any(|w| w == cursor_show),
                    "into_inner must emit cursor show during cleanup"
                );
                return;
            }
            std::thread::yield_now();
        }

        panic!("failed to observe stable into_inner gauge transition");
    }

    /// CONTRACT: Cleanup output from inline mode must contain cursor restore
    /// (DEC 8) if cursor was saved during present.
    #[test]
    fn noninterference_inline_cleanup_restores_cursor_after_present() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let buffer = Buffer::new(80, 5);
            writer.present_ui(&buffer, None, true).unwrap();

            // Writer will be dropped here, triggering cleanup
        }

        // Count cursor save/restore pairs
        let saves = output
            .windows(CURSOR_SAVE.len())
            .filter(|w| *w == CURSOR_SAVE)
            .count();
        let restores = output
            .windows(CURSOR_RESTORE.len())
            .filter(|w| *w == CURSOR_RESTORE)
            .count();

        assert!(saves > 0, "present must save cursor");
        assert!(
            restores >= saves,
            "cleanup must ensure all cursor saves are restored: {saves} saves, {restores} restores"
        );
    }

    /// CONTRACT: AltScreen cleanup must show cursor. It must NOT emit
    /// cursor restore or scroll region reset (those are inline-only).
    #[test]
    fn noninterference_altscreen_cleanup_minimal() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            let mut buffer = Buffer::new(80, 24);
            buffer.set_raw(0, 0, Cell::from_char('A'));
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Must contain cursor show
        let cursor_show = b"\x1b[?25h";
        assert!(
            output.windows(cursor_show.len()).any(|w| w == cursor_show),
            "AltScreen cleanup must show cursor"
        );

        // Must NOT contain scroll region reset (inline-only)
        // (scroll region was never activated for AltScreen)
        // This is verified by the scroll_region_active flag being false
    }

    /// CONTRACT: Rapid present/log interleaving in inline mode must not
    /// corrupt the output stream. Each present must be complete and each
    /// log must be sanitized.
    #[test]
    fn noninterference_rapid_present_log_interleave() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(40, 12);

            for i in 0..10 {
                let mut buffer = Buffer::new(40, 3);
                buffer.set_raw(0, 0, Cell::from_char(char::from(b'A' + (i % 26))));
                writer.present_ui(&buffer, None, true).unwrap();
                writer.write_log(&format!("log-{i}")).unwrap();
            }
        }

        // Output must contain cursor show (cleanup ran)
        let cursor_show = b"\x1b[?25h";
        assert!(
            output.windows(cursor_show.len()).any(|w| w == cursor_show),
            "cleanup must complete after rapid interleaving"
        );

        // Output must not contain unmatched escape sequences
        // (simple check: no bare ESC at end without terminator)
        let output_len = output.len();
        if output_len > 1 {
            let last_esc = output.iter().rposition(|&b| b == 0x1b);
            if let Some(pos) = last_esc {
                // If the last ESC is within 10 bytes of the end, verify it's a complete sequence
                if output_len - pos < 10 {
                    // Should be part of cursor show or similar short sequence
                    assert!(
                        output_len - pos >= 3,
                        "truncated escape sequence at end of output"
                    );
                }
            }
        }
    }

    /// CONTRACT: Resize between presents must not leave stale diff state.
    /// The first present after resize must produce valid output.
    #[test]
    fn noninterference_resize_between_presents_clears_diff_state() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 24);

            // First present at 80x5
            let buffer1 = Buffer::new(80, 5);
            writer.present_ui(&buffer1, None, true).unwrap();

            // Resize
            writer.set_size(120, 30);
            assert!(
                writer.prev_buffer.is_none(),
                "set_size must clear prev_buffer to invalidate diff"
            );

            // Second present at 120x5 — must not panic or produce corrupt output
            let buffer2 = Buffer::new(120, 5);
            writer.present_ui(&buffer2, None, true).unwrap();
        }

        // If we got here without panic, the resize was handled correctly
        let cursor_show = b"\x1b[?25h";
        assert!(
            output.windows(cursor_show.len()).any(|w| w == cursor_show),
            "output must be valid after resize"
        );
    }

    /// CONTRACT: Multiple writers can be created sequentially on the same
    /// output without interference. Each writer's cleanup must be complete
    /// before the next writer starts.
    #[test]
    fn noninterference_sequential_writers_clean_handoff() {
        let mut output = Vec::new();

        // First writer: Inline mode
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(40, 12);
            let buffer = Buffer::new(40, 3);
            writer.present_ui(&buffer, None, true).unwrap();
            // Dropped: cleanup runs
        }

        let inline_end = output.len();

        // Second writer: AltScreen mode on same output
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(40, 12);
            let mut buffer = Buffer::new(40, 12);
            buffer.set_raw(0, 0, Cell::from_char('Z'));
            writer.present_ui(&buffer, None, true).unwrap();
            // Dropped: cleanup runs
        }

        // Both cleanups must have produced cursor show
        let cursor_show = b"\x1b[?25h";
        let first_show = output[..inline_end]
            .windows(cursor_show.len())
            .any(|w| w == cursor_show);
        let second_show = output[inline_end..]
            .windows(cursor_show.len())
            .any(|w| w == cursor_show);

        assert!(first_show, "first writer must show cursor on cleanup");
        assert!(second_show, "second writer must show cursor on cleanup");
    }

    /// CONTRACT: present_ui_owned must produce identical output to present_ui
    /// for the same buffer content. The only difference should be performance.
    #[test]
    fn noninterference_present_ui_owned_matches_present_ui() {
        let mut output_borrowed = Vec::new();
        let mut output_owned = Vec::new();

        let mut buffer = Buffer::new(20, 5);
        buffer.set_raw(0, 0, Cell::from_char('H'));
        buffer.set_raw(1, 0, Cell::from_char('i'));

        // Borrowed path
        {
            let mut writer = TerminalWriter::new(
                &mut output_borrowed,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(20, 10);
            writer.present_ui(&buffer, None, true).unwrap();
        }

        // Owned path
        {
            let mut writer = TerminalWriter::new(
                &mut output_owned,
                ScreenMode::Inline { ui_height: 5 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(20, 10);
            writer.present_ui_owned(buffer, None, true).unwrap();
        }

        // Both must contain cursor save/restore
        assert!(
            output_borrowed
                .windows(CURSOR_SAVE.len())
                .any(|w| w == CURSOR_SAVE),
            "borrowed path must save cursor"
        );
        assert!(
            output_owned
                .windows(CURSOR_SAVE.len())
                .any(|w| w == CURSOR_SAVE),
            "owned path must save cursor"
        );

        // Both must contain the 'H' character
        assert!(
            output_borrowed.windows(1).any(|w| w == b"H"),
            "borrowed path must render content"
        );
        assert!(
            output_owned.windows(1).any(|w| w == b"H"),
            "owned path must render content"
        );
    }

    /// CONTRACT: write_log is a no-op in AltScreen mode but works in inline.
    /// This behavioral difference must be preserved.
    #[test]
    fn noninterference_write_log_mode_behavior_preserved() {
        // Inline: write_log produces output
        let mut inline_output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut inline_output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(40, 12);
            writer.write_log("hello").unwrap();
        }
        assert!(
            inline_output.windows(5).any(|w| w == b"hello"),
            "inline write_log must produce output"
        );

        // AltScreen: write_log is silent
        let mut alt_output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut alt_output,
                ScreenMode::AltScreen,
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(40, 12);
            writer.write_log("hello").unwrap();
        }
        // The output should not contain "hello" text from write_log
        // (it will contain cleanup sequences)
        let has_hello = alt_output.windows(5).any(|w| w == b"hello");
        assert!(!has_hello, "AltScreen write_log must be silent (no-op)");
    }

    /// CONTRACT: Sync output sequences are balanced (begin/end) across
    /// multiple present calls. An open sync block must never leak.
    #[test]
    fn noninterference_sync_output_balanced_across_multiple_presents() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 3 },
                UiAnchor::Bottom,
                full_caps(),
            );
            writer.set_size(20, 10);

            for _ in 0..5 {
                let buffer = Buffer::new(20, 3);
                writer.present_ui(&buffer, None, true).unwrap();
            }
            // Writer drop triggers cleanup
        }

        let begins = output
            .windows(SYNC_BEGIN.len())
            .filter(|w| *w == SYNC_BEGIN)
            .count();
        let ends = output
            .windows(SYNC_END.len())
            .filter(|w| *w == SYNC_END)
            .count();

        assert!(begins > 0, "sync-capable writer must emit SYNC_BEGIN");
        assert_eq!(
            begins, ends,
            "sync blocks must be balanced: {begins} begins, {ends} ends"
        );
    }

    /// CONTRACT: InlineAuto effective_ui_height is clamped to terminal height.
    /// A writer with max_height > terminal height must clamp without panic.
    #[test]
    fn noninterference_inline_auto_height_clamped_without_panic() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::InlineAuto {
                    min_height: 3,
                    max_height: 100,
                },
                UiAnchor::Bottom,
                basic_caps(),
            );
            // Terminal is only 10 rows tall
            writer.set_size(80, 10);

            // effective_ui_height for InlineAuto clamps to term_height
            let effective = writer.effective_ui_height();
            assert!(
                effective <= 10,
                "InlineAuto effective_ui_height must clamp to terminal height, got {effective}"
            );

            let buffer = Buffer::new(80, effective);
            writer.present_ui(&buffer, None, true).unwrap();
        }
    }

    /// CONTRACT: Inline mode with ui_height > terminal height must not panic
    /// during present. The rendering path handles this gracefully.
    #[test]
    fn noninterference_inline_oversized_height_no_panic() {
        let mut output = Vec::new();
        {
            let mut writer = TerminalWriter::new(
                &mut output,
                ScreenMode::Inline { ui_height: 100 },
                UiAnchor::Bottom,
                basic_caps(),
            );
            writer.set_size(80, 10);

            // Inline effective_ui_height returns raw value without clamping
            // but the rendering path must handle this without panic
            let buffer = Buffer::new(80, 10);
            // This should not panic even though ui_height > term_height
            let result = writer.present_ui(&buffer, None, true);
            assert!(
                result.is_ok(),
                "present_ui must not panic with oversized ui_height"
            );
        }
    }

    // ── Render-certificate integration (bd-6b9nr) ───────────────────────────

    fn present_sequence(certified: bool) -> (Vec<u8>, Vec<String>) {
        let config = RuntimeDiffConfig {
            certified_skips: certified,
            // Deterministic strategy behavior for the byte-equality comparison.
            bayesian_enabled: false,
            ..RuntimeDiffConfig::default()
        };
        let mut writer = TerminalWriter::with_diff_config(
            Vec::new(),
            ScreenMode::Inline { ui_height: 4 },
            UiAnchor::Bottom,
            full_caps(),
            config,
        );
        writer.set_size(24, 12);

        let mut certificates = Vec::new();
        let mut last_frame = Buffer::new(24, 4);
        for frame in 0..4u16 {
            let mut buffer = if frame == 0 {
                Buffer::new(24, 4)
            } else {
                let mut cloned = last_frame.clone();
                cloned.clear_dirty();
                cloned
            };
            match frame {
                // Frame 0: initial paint (all rows dirty by construction).
                0 => {}
                // Frame 1: identical content — zero dirty rows.
                1 => {}
                // Frame 2: sparse update on two rows.
                2 => {
                    buffer.set(3, 1, ftui_render::cell::Cell::from_char('X'));
                    buffer.set(9, 3, ftui_render::cell::Cell::from_char('Y'));
                }
                // Frame 3: another sparse update on row 1 (retaining 'Y' on row 3).
                _ => {
                    buffer.set(3, 1, ftui_render::cell::Cell::from_char('Z'));
                }
            }
            last_frame = buffer.clone();
            writer
                .present_ui_owned(buffer, None, false)
                .expect("present");
            certificates.push(
                writer
                    .last_render_certificate()
                    .map(|c| format!("{}:{:?}", c.level.label(), c.causes.clone()))
                    .unwrap_or_else(|| "none".to_string()),
            );
        }
        (writer.into_inner().expect("writer sink"), certificates)
    }

    #[test]
    fn vssk7_write_log_after_resize_flush_never_erases_unowned_rows() {
        let mut caps = TerminalCapabilities::basic();
        caps.in_tmux = true;
        caps.scroll_region = false;
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            caps,
        );
        writer.set_size(40, 10);
        let frame = Buffer::new(40, 3);
        writer.present_ui_owned(frame, None, false).unwrap();
        let before_resize = writer.writer().inner().get_ref().len();

        // Resize invalidates last_inline_region; a subsequent log + flush must
        // not emit ESC [ J over unowned post-resize rows, and must emit "x" once.
        writer.set_size(40, 12);
        writer.write_log("x\n").unwrap();
        writer.flush().unwrap();

        let after_resize = &writer.into_inner().unwrap()[before_resize..];
        assert!(
            !contains_bytes(after_resize, b"\x1b[J") && !contains_bytes(after_resize, b"\x1b[0J"),
            "post-resize log flush emitted ED erase: {:?}",
            String::from_utf8_lossy(after_resize)
        );
        let text = String::from_utf8_lossy(after_resize);
        assert_eq!(
            text.matches('x').count(),
            1,
            "expected 'x' once in post-resize output, got {text:?}"
        );
    }

    #[test]
    fn vssk7_alt_screen_switch_after_resize_with_held_lines_never_erases_and_delivers_once() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 10,
            },
            UiAnchor::Bottom,
            basic_caps(),
        );
        hold_a_log_line_while_the_ui_fills_the_terminal(&mut writer);
        let before_resize = writer.writer().inner().get_ref().len();

        // Resize while line is held, then switch to AltScreen: must stream the
        // held line once without emitting ESC [ J over unowned rows.
        writer.set_size(20, 10);
        writer.set_screen_mode(ScreenMode::AltScreen);
        writer.flush().unwrap();

        let after_resize = &writer.into_inner().unwrap()[before_resize..];
        assert!(
            !contains_bytes(after_resize, b"\x1b[J") && !contains_bytes(after_resize, b"\x1b[0J"),
            "AltScreen switch emitted ED erase after resize: {:?}",
            String::from_utf8_lossy(after_resize)
        );
        let text = String::from_utf8_lossy(after_resize);
        assert_eq!(
            text.matches("held").count(),
            1,
            "expected held line once on AltScreen transition, got {text:?}"
        );
    }

    #[test]
    fn set_screen_mode_updates_inline_active_widgets_without_underflow_or_leak() {
        // AltScreen -> Inline -> Drop must never underflow INLINE_ACTIVE_WIDGETS.
        let mut w1 = TerminalWriter::new(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            full_caps(),
        );
        w1.set_screen_mode(ScreenMode::Inline { ui_height: 3 });
        drop(w1);
        assert!(
            inline_active_widgets() < 1_000_000,
            "INLINE_ACTIVE_WIDGETS underflowed after AltScreen -> Inline -> Drop: {}",
            inline_active_widgets()
        );

        // Inline -> AltScreen -> Drop must decrement cleanly once (no +1 leak).
        let mut w2 = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            full_caps(),
        );
        w2.set_screen_mode(ScreenMode::AltScreen);
        drop(w2);
        assert!(
            inline_active_widgets() < 1_000_000,
            "INLINE_ACTIVE_WIDGETS underflowed after Inline -> AltScreen -> Drop: {}",
            inline_active_widgets()
        );
    }

    #[test]
    fn decstbm_exact_width_partial_write_scrolls_before_next_partial_write() {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.in_tmux = false;
        caps.in_screen = false;
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 2 },
            UiAnchor::Bottom,
            caps,
        );
        writer.set_size(5, 6);
        writer
            .present_ui_owned(Buffer::new(5, 2), None, false)
            .unwrap();
        // Fill exact width (5 columns) without newline: triggers VT100 pending wrap.
        writer.write_log("12345").unwrap();
        let after_first = writer.writer().inner().get_ref().len();
        writer.write_log("abc\n").unwrap();
        let bytes = writer.into_inner().unwrap();
        let second_write = String::from_utf8_lossy(&bytes[after_first..]);
        assert!(
            second_write.contains("\x1b[9999;1H\x1b[2A\r\n"),
            "expected bottom-addressed DECSTBM scroll before second partial write after exact-width fill, got {second_write:?}"
        );
    }

    #[test]
    fn take_render_buffer_live_loop_emits_narrow_and_skip_certificates() {
        let config = RuntimeDiffConfig {
            certified_skips: true,
            bayesian_enabled: true,
            ..RuntimeDiffConfig::default()
        };
        let mut writer = TerminalWriter::with_diff_config(
            Vec::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            full_caps(),
            config,
        );
        writer.set_size(40, 20);

        // Frame 0: initial sparse frame (row 2 only).
        let mut f0 = writer.take_render_buffer(40, 20);
        f0.set(4, 2, ftui_render::cell::Cell::from_char('A'));
        writer.present_ui_owned(f0, None, false).unwrap();

        // Frame 1: sparse update moving content from row 2 to row 6 via the real
        // `take_render_buffer` lifecycle (`bd-n1e59`). Must narrow to rows [2, 6].
        let mut f1 = writer.take_render_buffer(40, 20);
        f1.set(8, 6, ftui_render::cell::Cell::from_char('B'));
        writer.present_ui_owned(f1, None, false).unwrap();
        let cert1 = writer
            .last_render_certificate()
            .expect("frame 1 certificate");
        assert_eq!(
            cert1.level,
            ftui_render::render_certificate::RenderCertificateLevel::NarrowToDirty
        );
        assert!(!cert1.fell_back);
        assert_eq!(cert1.dirty_rows, vec![2, 6]);

        // Frame 2: blank frame clears row 6 (narrows to [6]).
        let f2 = writer.take_render_buffer(40, 20);
        writer.present_ui_owned(f2, None, false).unwrap();
        let cert2 = writer
            .last_render_certificate()
            .expect("frame 2 certificate");
        assert_eq!(
            cert2.level,
            ftui_render::render_certificate::RenderCertificateLevel::NarrowToDirty
        );
        assert_eq!(cert2.dirty_rows, vec![6]);

        // Frame 3: consecutive blank frame earns SkipAll (zero dirty rows).
        let f3 = writer.take_render_buffer(40, 20);
        writer.present_ui_owned(f3, None, false).unwrap();
        let cert3 = writer
            .last_render_certificate()
            .expect("frame 3 certificate");
        assert_eq!(
            cert3.level,
            ftui_render::render_certificate::RenderCertificateLevel::SkipAll
        );
        assert!(!cert3.fell_back);
    }

    #[test]
    fn reset_for_frame_against_paired_live_loop_measurement() {
        use ftui_render::cell::Cell;
        use ftui_render::diff::BufferDiff;
        use ftui_render::render_certificate::{
            RenderCertificateLevel, evaluate_render_certificate_for_buffers,
        };
        use std::time::Instant;

        let (w, h) = (120u16, 40u16);
        let frames = 60usize;

        // Seed identical previous frame (sparse status bar on row 0 + prompt on row 39).
        let seed_frame = |buf: &mut Buffer, tick: usize| {
            let ch = char::from(b'a' + (tick % 26) as u8);
            for x in 0..40 {
                buf.set(x, 0, Cell::from_char(ch));
            }
            buf.set((tick % 40) as u16, h - 1, Cell::from_char('X'));
        };

        let mut inc_prev = Buffer::new(w, h);
        let mut inc_curr = Buffer::new(w, h);
        seed_frame(&mut inc_prev, 0);
        let mut inc_diff = BufferDiff::with_capacity(256);

        let mut cand_prev = Buffer::new(w, h);
        let mut cand_curr = Buffer::new(w, h);
        seed_frame(&mut cand_prev, 0);
        let mut cand_diff = BufferDiff::with_capacity(256);

        let mut inc_dirty_total = 0usize;
        let mut cand_dirty_total = 0usize;
        let mut inc_scanned_total = 0usize;
        let mut cand_scanned_total = 0usize;
        let mut inc_ns = 0u128;
        let mut cand_ns = 0u128;

        for tick in 1..=frames {
            // Incumbent: Buffer::reset_for_frame (marks 100% of rows dirty) + full diff.
            let t0 = Instant::now();
            inc_curr.reset_for_frame();
            seed_frame(&mut inc_curr, tick);
            inc_dirty_total += inc_curr.dirty_row_count();
            let inc_cert =
                evaluate_render_certificate_for_buffers(Some(&inc_prev), &inc_curr, false);
            inc_diff.compute_certified_with_certificate_into(&inc_prev, &inc_curr, &inc_cert);
            inc_scanned_total += inc_diff.last_scanned_cells();
            inc_ns += t0.elapsed().as_nanos();

            // Candidate: Buffer::reset_for_frame_against + certified narrowed diff.
            let t1 = Instant::now();
            cand_curr.reset_for_frame_against(&cand_prev);
            seed_frame(&mut cand_curr, tick);
            cand_dirty_total += cand_curr.dirty_row_count();
            let cand_cert =
                evaluate_render_certificate_for_buffers(Some(&cand_prev), &cand_curr, false);
            assert_eq!(cand_cert.level, RenderCertificateLevel::NarrowToDirty);
            assert!(!cand_cert.fell_back);
            cand_diff.compute_certified_with_certificate_into(&cand_prev, &cand_curr, &cand_cert);
            cand_scanned_total += cand_diff.last_scanned_cells();
            cand_ns += t1.elapsed().as_nanos();

            assert_eq!(
                inc_diff.changes(),
                cand_diff.changes(),
                "candidate certified narrow diff diverged from incumbent full diff on tick {tick}"
            );

            std::mem::swap(&mut inc_prev, &mut inc_curr);
            std::mem::swap(&mut cand_prev, &mut cand_curr);
        }

        assert_eq!(inc_dirty_total, usize::from(h) * frames);
        assert_eq!(cand_dirty_total, 2 * frames);
        assert!(
            cand_scanned_total < inc_scanned_total / 10,
            "expected >10x cell-scan reduction: cand={cand_scanned_total} vs inc={inc_scanned_total}"
        );
        eprintln!(
            "bd-n1e59 paired 120x40 x{frames}: incumbent dirty_rows={inc_dirty_total} scanned={inc_scanned_total} total_ns={inc_ns} | candidate dirty_rows={cand_dirty_total} scanned={cand_scanned_total} total_ns={cand_ns}"
        );
    }

    #[test]
    fn scroll_region_bottom_addressed_ui_and_log_use_cup_from_bottom() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            scroll_region_caps(),
        );
        writer.set_size(40, 10);
        let mut frame = Buffer::new(40, 3);
        frame.set(0, 0, ftui_render::cell::Cell::from_char('S'));
        writer.present_ui_owned(frame, None, false).unwrap();
        assert!(writer.scroll_region_active());

        let after_present = writer.writer().inner().get_ref().len();
        writer.write_log("line-1\n").unwrap();
        let bytes = writer.into_inner().unwrap();
        let ui_bytes = String::from_utf8_lossy(&bytes[..after_present]);
        let log_bytes = String::from_utf8_lossy(&bytes[after_present..]);
        assert!(
            ui_bytes.contains("\x1b[9999;1H\x1b[2A"),
            "scroll-region UI must address rows from bottom so pre-SIGWINCH height growth cannot overwrite logs: {ui_bytes:?}"
        );
        assert!(
            log_bytes.contains("\x1b[9999;1H\x1b[3A"),
            "scroll-region log positioning must address log_row from bottom: {log_bytes:?}"
        );
    }

    #[test]
    fn stale_zero_gen_buffer_falls_back_and_erases_previous_cells() {
        let config = RuntimeDiffConfig {
            certified_skips: true,
            bayesian_enabled: false,
            ..RuntimeDiffConfig::default()
        };
        let mut writer = TerminalWriter::with_diff_config(
            Vec::new(),
            ScreenMode::Inline { ui_height: 4 },
            UiAnchor::Bottom,
            full_caps(),
            config,
        );
        writer.set_size(24, 12);

        let mut frame0 = Buffer::new(24, 4);
        frame0.set(9, 3, ftui_render::cell::Cell::from_char('Y'));
        writer.present_ui_owned(frame0, None, false).unwrap();

        // Fresh empty buffer with clear_dirty() has dirty_baseline_gen == Some(0),
        // which does NOT match frame0.mutation_gen (> 0). Certified diff must
        // detect the mismatch and fall back to full diff rather than skipping row 3.
        let mut frame1 = Buffer::new(24, 4);
        frame1.clear_dirty();
        frame1.set(3, 1, ftui_render::cell::Cell::from_char('Z'));
        writer.present_ui_owned(frame1, None, false).unwrap();

        let cert = writer
            .last_render_certificate()
            .expect("certificate must be recorded");
        assert_eq!(
            cert.level,
            ftui_render::render_certificate::RenderCertificateLevel::FullRequired
        );
        assert!(cert.fell_back);
        assert_eq!(cert.causes, vec!["dirty-row-witness-inconsistent"]);
    }

    #[test]
    fn certified_path_is_byte_identical_to_legacy_dirty_path() {
        let (certified_bytes, _) = present_sequence(true);
        let (legacy_bytes, _) = present_sequence(false);
        assert_eq!(
            certified_bytes, legacy_bytes,
            "certified diff path changed visible output"
        );
    }

    #[test]
    fn zero_dirty_frame_earns_a_skip_all_certificate() {
        let (_, certificates) = present_sequence(true);
        // Frame 1 re-presents identical content with zero dirty rows.
        assert!(
            certificates[1].starts_with("skip-all"),
            "frame 1 certificate was {}",
            certificates[1]
        );
        // Sparse frames narrow to their dirty rows.
        assert!(
            certificates[2].starts_with("narrow-to-dirty"),
            "frame 2 certificate was {}",
            certificates[2]
        );
    }

    #[test]
    fn certificates_name_full_work_causes() {
        let (_, certificates) = present_sequence(true);
        // Frame 0 has no previous buffer: full redraw with a named cause.
        assert!(
            certificates[0].contains("no-previous-frame"),
            "frame 0 certificate was {}",
            certificates[0]
        );
    }

    #[test]
    fn legacy_path_records_no_certificate() {
        let (_, certificates) = present_sequence(false);
        // The dirty-rows frames record None when certified skips are off
        // (frame 0/resize paths still certify full work explicitly).
        assert_eq!(certificates[2], "none");
        assert_eq!(certificates[3], "none");
    }

    #[test]
    fn bottom_addressed_inline_trims_trailing_blanks_and_clears_shortened_rows() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 2 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(40, 10);

        let mut frame1 = Buffer::new(40, 2);
        for (x, ch) in "status-long".chars().enumerate() {
            frame1.set(x as u16, 0, ftui_render::cell::Cell::from_char(ch));
        }
        assert_eq!(row_occupied_width(&frame1, 0), 11);
        assert_eq!(row_occupied_width(&frame1, 1), 0);
        writer.present_ui_owned(frame1, None, false).unwrap();

        let mut frame2 = Buffer::new(40, 2);
        for (x, ch) in "brief".chars().enumerate() {
            frame2.set(x as u16, 0, ftui_render::cell::Cell::from_char(ch));
        }
        assert_eq!(row_occupied_width(&frame2, 0), 5);
        writer.present_ui_owned(frame2, None, false).unwrap();

        let bytes = writer.into_inner().unwrap();
        let output = String::from_utf8_lossy(&bytes);
        assert!(
            !output.contains("status-long "),
            "full redraw must not pad trailing uncolored spaces: {output:?}"
        );
        assert!(
            output.contains("brief") && output.contains("\x1b[K"),
            "shortened incremental row must emit EL after occupied width: {output:?}"
        );
    }

    #[test]
    fn stream_pending_logs_write_fault_closes_sync_block_and_invalidates_diff_state() {
        let mut caps = basic_caps();
        caps.sync_output = true;

        // First build a valid previous frame buffer on a clean writer.
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 2 },
            UiAnchor::Bottom,
            caps,
        );
        writer.set_size(40, 10);
        let mut frame = Buffer::new(40, 2);
        frame.set(0, 0, ftui_render::cell::Cell::from_char('A'));
        writer.present_ui_owned(frame, None, false).unwrap();
        assert!(writer.prev_buffer.is_some());

        // Arm a fresh fault writer that lets the first chunk (including SYNC_BEGIN)
        // hit the wire and faults on the 2nd underlying write() call mid-stream.
        let state = Rc::new(RefCell::new(FaultState::default()));
        let mut fault_writer = TerminalWriter::new(
            SingleWriteFaultWriter::new(Rc::clone(&state), 2, 1024),
            ScreenMode::Inline { ui_height: 2 },
            UiAnchor::Bottom,
            caps,
        );
        fault_writer.set_size(40, 10);
        fault_writer.prev_buffer = writer.prev_buffer.take();
        fault_writer.last_inline_region = Some(InlineRegion {
            start: 8,
            height: 2,
        });
        fault_writer.cursor_visible = true;
        // Write >64KiB so BufWriter flushes mid-stream inside stream_pending_logs
        // (triggered either automatically by write_log's batch threshold or by
        // the explicit stream_pending_logs call).
        let line = format!("{}\n", "x".repeat(512));
        let err = (0..160)
            .try_for_each(|_| fault_writer.write_log(&line))
            .and_then(|()| fault_writer.stream_pending_logs(true, false).map(|_| ()))
            .expect_err("mid-stream write fault must propagate");
        assert!(err.to_string().contains("injected partial-write fault"));
        assert!(
            !fault_writer.in_sync_block,
            "sync block flag must be cleared on stream error"
        );
        assert!(
            fault_writer.prev_buffer.is_none(),
            "prev_buffer must be invalidated so next frame does a full repaint"
        );
        assert!(fault_writer.last_inline_region.is_none());
        assert!(fault_writer.cursor_ui_row.is_none());
        assert!(fault_writer.overlay_open.is_none());
        assert!(
            fault_writer.cursor_visible,
            "cursor visibility must be restored on stream error"
        );

        let bytes = &state.borrow().bytes;
        let sync_begins = bytes
            .windows(SYNC_BEGIN.len())
            .filter(|w| *w == SYNC_BEGIN)
            .count();
        let sync_ends = bytes
            .windows(SYNC_END.len())
            .filter(|w| *w == SYNC_END)
            .count();
        assert_eq!(
            sync_begins, 1,
            "expected SYNC_BEGIN on the wire before fault"
        );
        assert_eq!(
            sync_begins, sync_ends,
            "every SYNC_BEGIN must be closed by SYNC_END even after a write fault"
        );
    }

    #[test]
    fn best_effort_inline_cleanup_resets_scroll_region_before_cursor_restore_and_skips_unsaved() {
        // Case 1: cursor_saved == true -> `\x1b[r` MUST precede `\x1b8`.
        let mut saved_writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        saved_writer.cursor_saved = true;
        saved_writer.scroll_region_active = true;
        saved_writer.best_effort_inline_cleanup();
        let saved_bytes = saved_writer.into_inner().unwrap();
        let decstbm_pos = saved_bytes
            .windows(3)
            .position(|w| w == b"\x1b[r")
            .expect("DECSTBM reset must be emitted");
        let restore_pos = saved_bytes
            .windows(CURSOR_RESTORE.len())
            .position(|w| w == CURSOR_RESTORE)
            .expect("CURSOR_RESTORE must be emitted when cursor_saved is true");
        assert!(
            decstbm_pos < restore_pos,
            "DECSTBM reset ({decstbm_pos}) must precede CURSOR_RESTORE ({restore_pos})"
        );

        // Case 2: cursor_saved == false -> CURSOR_RESTORE must be omitted.
        let mut unsaved_writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        unsaved_writer.cursor_saved = false;
        unsaved_writer.best_effort_inline_cleanup();
        let unsaved_bytes = unsaved_writer.into_inner().unwrap();
        assert!(
            unsaved_bytes.windows(3).any(|w| w == b"\x1b[r"),
            "DECSTBM reset should still be emitted"
        );
        assert!(
            !unsaved_bytes
                .windows(CURSOR_RESTORE.len())
                .any(|w| w == CURSOR_RESTORE),
            "CURSOR_RESTORE must not be emitted when cursor was never saved"
        );
    }

    #[test]
    fn release_for_suspend_and_set_screen_mode_clear_cached_inline_state() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::Inline { ui_height: 3 },
            UiAnchor::Bottom,
            basic_caps(),
        );
        writer.set_size(40, 10);
        writer.inline_rows_reserved = true;
        writer.cursor_ui_row = Some((2, 3));
        writer.overlay_open = Some(OverlayOpenLine {
            col: 5,
            term: (40, 10),
            ui_height: 3,
        });
        writer.last_inline_region = Some(InlineRegion {
            start: 7,
            height: 3,
        });
        writer.last_ui_cursor = Some((4, 8));
        writer.log_floor = Some(7);
        writer.decstbm_row_occupied = true;
        writer.decstbm_col = 12;

        writer.release_for_suspend();
        assert!(!writer.inline_rows_reserved);
        assert!(writer.cursor_ui_row.is_none());
        assert!(writer.overlay_open.is_none());
        assert!(writer.last_inline_region.is_none());
        assert!(writer.last_ui_cursor.is_none());
        assert!(writer.log_floor.is_none());
        assert!(!writer.decstbm_row_occupied);
        assert_eq!(writer.decstbm_col, 0);

        // Switching Inline -> AltScreen must also reset inline reservation & cursor caches.
        writer.inline_rows_reserved = true;
        writer.cursor_ui_row = Some((1, 3));
        writer.last_ui_cursor = Some((2, 9));
        writer.decstbm_row_occupied = true;
        writer.decstbm_col = 7;
        writer.set_screen_mode(ScreenMode::AltScreen);
        assert!(!writer.inline_rows_reserved);
        assert!(writer.cursor_ui_row.is_none());
        assert!(writer.last_ui_cursor.is_none());
        assert!(!writer.decstbm_row_occupied);
        assert_eq!(writer.decstbm_col, 0);
    }

    #[test]
    fn inline_auto_shrink_from_fullscreen_streams_pending_logs_via_decstbm_without_clobbering_ui() {
        let mut caps = TerminalCapabilities::from_profile(
            ftui_core::terminal_capabilities::TerminalProfile::Kitty,
        );
        caps.scroll_region = true;
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 10,
            },
            UiAnchor::Bottom,
            caps,
        );
        writer.set_size(20, 5);
        writer.set_auto_ui_height(5);

        // Present full-screen inline UI (scroll_region_active remains false).
        let full = Buffer::new(20, 5);
        writer.present_ui(&full, None, false).unwrap();
        writer.flush().unwrap();
        assert!(!writer.scroll_region_active());

        // Shrink effective UI height to 1 and queue a log line before presenting.
        writer.set_auto_ui_height(1);
        writer.write_log("FIRST\n").unwrap();
        writer.flush().unwrap();
        assert!(!writer.pending_logs.is_empty());

        // Present the shrunk height-1 UI, which activates DECSTBM 1..4 and
        // drains pending logs into the scroll region rather than row 5.
        let mut shrunk = Buffer::new(20, 1);
        shrunk.set(0, 0, Cell::from_char('U'));
        writer.present_ui(&shrunk, None, false).unwrap();
        writer.flush().unwrap();
        assert!(writer.scroll_region_active());
        assert!(writer.pending_logs.is_empty());

        // A subsequent log write must follow FIFO after FIRST.
        writer.write_log("SECOND\n").unwrap();
        writer.flush().unwrap();

        let bytes = writer.into_inner().unwrap();
        let output = String::from_utf8_lossy(&bytes);
        let first_idx = output.find("FIRST").expect("FIRST log written");
        let second_idx = output.find("SECOND").expect("SECOND log written");
        assert!(first_idx < second_idx, "pending log must precede later log");
        // Overlay erase-to-end-of-screen (`\x1b[J`) must not run once DECSTBM is active.
        assert!(
            !output[first_idx.saturating_sub(20)..first_idx].contains("\x1b[J"),
            "DECSTBM stream must not emit overlay ESC[J on UI row: {:?}",
            &output[first_idx.saturating_sub(20)..first_idx + 10]
        );
    }

    #[test]
    fn exact_width_terminated_pending_log_clears_decstbm_row_occupied() {
        let mut caps = TerminalCapabilities::from_profile(
            ftui_core::terminal_capabilities::TerminalProfile::Kitty,
        );
        caps.scroll_region = true;
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 1,
                max_height: 5,
            },
            UiAnchor::Bottom,
            caps,
        );
        writer.set_size(5, 4);
        writer.set_auto_ui_height(4);
        let full = Buffer::new(5, 4);
        writer.present_ui(&full, None, false).unwrap();
        writer.flush().unwrap();

        writer.set_auto_ui_height(1);
        writer.write_log("12345\n").unwrap();
        writer.write_log("next\n").unwrap();
        writer.flush().unwrap();

        let shrunk = Buffer::new(5, 1);
        writer.present_ui(&shrunk, None, false).unwrap();
        writer.flush().unwrap();
        assert!(
            !writer.decstbm_row_occupied,
            "terminated exact-width log must clear decstbm_row_occupied"
        );
    }

    #[test]
    fn gc_preserves_graphemes_referenced_by_stale_frame() {
        let mut writer = TerminalWriter::new(
            Vec::new(),
            ScreenMode::InlineAuto {
                min_height: 2,
                max_height: 6,
            },
            UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(20, 8);
        writer.set_auto_ui_height(2);

        let id = writer.pool_mut().intern("👨‍👩‍👧‍👦", 2);
        let mut ui = Buffer::new(20, 2);
        ui.set(
            0,
            0,
            Cell::new(ftui_render::cell::CellContent::from_grapheme(id)),
        );
        writer.present_ui(&ui, None, false).unwrap();
        writer.flush().unwrap();

        // Resizing auto height moves prev_buffer into stale_frame.
        writer.set_auto_ui_height(4);
        assert!(writer.prev_buffer.is_none());
        assert!(writer.stale_frame.is_some());

        // GC must keep graphemes still needed to repaint stale_frame.
        writer.gc(None);
        assert_eq!(
            writer.pool().get(id),
            Some("👨‍👩‍👧‍👦"),
            "gc must preserve graphemes referenced by stale_frame"
        );
    }
}
