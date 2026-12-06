#![forbid(unsafe_code)]

//! Inline Mode Spike: Validates correctness-first inline mode strategies.
//!
//! This module implements the Phase -1 spike (bd-10i.1.1) to validate inline mode
//! strategies for FrankenTUI. Inline mode preserves terminal scrollback while
//! rendering a stable UI region + streaming logs.
//!
//! # Strategies Implemented
//!
//! - **Strategy A (Scroll-Region)**: Uses DECSTBM to constrain scrolling to a region.
//! - **Strategy B (Overlay-Redraw)**: Save cursor, clear UI, write logs, redraw UI, restore.
//! - **Strategy C (Hybrid)**: Overlay-redraw baseline with scroll-region optimization where safe.
//!
//! # Key Invariants
//!
//! 1. Cursor is restored after each frame present.
//! 2. Terminal modes are restored on normal exit AND panic.
//! 3. No full-screen clears in inline mode (preserves scrollback).
//! 4. One writer owns terminal output (enforced by ownership).

use std::io::{self, Write};

use unicode_segmentation::UnicodeSegmentation;

use crate::terminal_capabilities::TerminalCapabilities;

// ============================================================================
// ANSI Escape Sequences
// ============================================================================

/// DEC cursor save (ESC 7) - more portable than CSI s.
const CURSOR_SAVE: &[u8] = b"\x1b7";

/// DEC cursor restore (ESC 8) - more portable than CSI u.
const CURSOR_RESTORE: &[u8] = b"\x1b8";

/// CSI sequence to move cursor to position (1-indexed).
fn cursor_position(row: u16, col: u16) -> Vec<u8> {
    format!("\x1b[{};{}H", row, col).into_bytes()
}

/// Set scroll region (DECSTBM): CSI top ; bottom r (1-indexed).
fn set_scroll_region(top: u16, bottom: u16) -> Vec<u8> {
    format!("\x1b[{};{}r", top, bottom).into_bytes()
}

/// Reset scroll region to full screen: CSI r.
const RESET_SCROLL_REGION: &[u8] = b"\x1b[r";

/// Erase line from cursor to end: CSI 0 K.
#[allow(dead_code)] // Kept for future use in inline mode optimization
const ERASE_TO_EOL: &[u8] = b"\x1b[0K";

/// Erase entire line: CSI 2 K.
const ERASE_LINE: &[u8] = b"\x1b[2K";

/// Synchronized output begin (DEC 2026): CSI ? 2026 h.
const SYNC_BEGIN: &[u8] = b"\x1b[?2026h";

/// Synchronized output end (DEC 2026): CSI ? 2026 l.
const SYNC_END: &[u8] = b"\x1b[?2026l";

// ============================================================================
// Inline Mode Strategy
// ============================================================================

/// Inline mode rendering strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum InlineStrategy {
    /// Use scroll regions (DECSTBM) to anchor UI while logs scroll.
    /// More efficient but less portable (muxes may misbehave).
    ScrollRegion,

    /// Overlay redraw: no scroll region. The runtime's `TerminalWriter`
    /// batches log lines, erases the UI rows, streams the lines with
    /// ordinary line feeds so the whole screen scrolls them into
    /// scrollback, then redraws the UI (bottom-anchored UI; a top-anchored
    /// UI keeps only the newest line). Works on any terminal; costs one UI
    /// redraw per batch.
    OverlayRedraw,

    /// Hybrid: the same DECSTBM scroll region as `ScrollRegion` but without
    /// synchronized-output brackets, verified at startup by the DECSTBM
    /// self-test (`caps_probe::probe_scroll_region`); a terminal that
    /// ignores the region is switched to `OverlayRedraw` before the first
    /// frame.
    #[default]
    Hybrid,
}

impl InlineStrategy {
    /// Select the strategy from capabilities, in this order:
    /// - inside a terminal multiplexer (tmux/screen/zellij/WezTerm mux):
    ///   `OverlayRedraw` (muxes may not handle scroll regions correctly);
    /// - scroll region and synchronized output: `ScrollRegion`;
    /// - scroll region without synchronized output: `Hybrid`;
    /// - otherwise `OverlayRedraw`.
    ///
    /// The runtime then runs the DECSTBM self-test for `ScrollRegion` and
    /// `Hybrid` and falls back to `OverlayRedraw` when the terminal does not
    /// honour the region (`TerminalWriter::set_scroll_region_verified`).
    #[must_use]
    pub fn select(caps: &TerminalCapabilities) -> Self {
        if caps.in_any_mux() {
            // Muxes may not handle scroll regions correctly
            InlineStrategy::OverlayRedraw
        } else if caps.use_scroll_region() && caps.use_sync_output() {
            // Modern terminal with full support
            InlineStrategy::ScrollRegion
        } else if caps.use_scroll_region() {
            // Scroll region available but no sync output - use hybrid
            InlineStrategy::Hybrid
        } else {
            // Fallback to most portable option
            InlineStrategy::OverlayRedraw
        }
    }
}

// ============================================================================
// Inline Mode Session
// ============================================================================

/// Configuration for inline mode rendering.
#[derive(Debug, Clone, Copy)]
pub struct InlineConfig {
    /// Height of the UI region (bottom N rows).
    pub ui_height: u16,

    /// Total terminal height.
    pub term_height: u16,

    /// Total terminal width.
    pub term_width: u16,

    /// Rendering strategy to use.
    pub strategy: InlineStrategy,

    /// Use synchronized output (DEC 2026) if available.
    pub use_sync_output: bool,
}

impl InlineConfig {
    /// Create config for a UI region of given height.
    #[must_use]
    pub fn new(ui_height: u16, term_height: u16, term_width: u16) -> Self {
        Self {
            ui_height,
            term_height,
            term_width,
            strategy: InlineStrategy::default(),
            use_sync_output: false,
        }
    }

    /// Set the rendering strategy.
    #[must_use]
    pub const fn with_strategy(mut self, strategy: InlineStrategy) -> Self {
        self.strategy = strategy;
        self
    }

    /// Enable synchronized output.
    #[must_use]
    pub const fn with_sync_output(mut self, enabled: bool) -> Self {
        self.use_sync_output = enabled;
        self
    }

    /// Row where the UI region starts (1-indexed for ANSI).
    ///
    /// Returns at least 1 (valid ANSI row).
    #[must_use]
    pub const fn ui_top_row(&self) -> u16 {
        let row = self
            .term_height
            .saturating_sub(self.ui_height)
            .saturating_add(1);
        // Ensure we return at least row 1 (valid ANSI row)
        if row == 0 { 1 } else { row }
    }

    /// Row where the log region ends (1-indexed for ANSI).
    ///
    /// Returns 0 if there's no room for logs (UI takes full height).
    /// Callers should check for 0 before using this value.
    #[must_use]
    pub const fn log_bottom_row(&self) -> u16 {
        self.ui_top_row().saturating_sub(1)
    }

    /// Check if the configuration is valid for inline mode.
    ///
    /// Returns `true` if there's room for both logs and UI.
    #[must_use]
    pub const fn is_valid(&self) -> bool {
        self.ui_height > 0 && self.ui_height < self.term_height && self.term_height > 1
    }
}

// ============================================================================
// Inline Mode Renderer
// ============================================================================

/// Inline mode renderer implementing the one-writer rule.
///
/// This struct owns terminal output and enforces that all writes go through it.
/// Cleanup is guaranteed via `Drop`.
pub struct InlineRenderer<W: Write> {
    writer: W,
    config: InlineConfig,
    scroll_region_set: bool,
    in_sync_block: bool,
    cursor_saved: bool,
}

impl<W: Write> InlineRenderer<W> {
    /// Create a new inline renderer.
    ///
    /// # Arguments
    /// * `writer` - The terminal output (takes ownership to enforce one-writer rule).
    /// * `config` - Inline mode configuration.
    pub fn new(writer: W, config: InlineConfig) -> Self {
        Self {
            writer,
            config,
            scroll_region_set: false,
            in_sync_block: false,
            cursor_saved: false,
        }
    }

    #[inline]
    fn sync_output_enabled(&self) -> bool {
        self.config.use_sync_output && TerminalCapabilities::with_overrides().use_sync_output()
    }

    /// Initialize inline mode on the terminal.
    ///
    /// For scroll-region strategy, this sets up DECSTBM.
    /// For overlay/hybrid strategy, this just prepares state.
    pub fn enter(&mut self) -> io::Result<()> {
        match self.config.strategy {
            InlineStrategy::ScrollRegion => {
                // Set scroll region to log area (top of screen to just above UI)
                let log_bottom = self.config.log_bottom_row();
                if log_bottom > 0 {
                    self.writer.write_all(&set_scroll_region(1, log_bottom))?;
                    self.scroll_region_set = true;
                }
            }
            InlineStrategy::OverlayRedraw | InlineStrategy::Hybrid => {
                // No setup needed for overlay-based modes.
                // Hybrid uses overlay as baseline; scroll-region would be an
                // internal optimization applied per-operation, not upfront.
            }
        }
        self.writer.flush()
    }

    /// Exit inline mode, restoring terminal state.
    pub fn exit(&mut self) -> io::Result<()> {
        self.cleanup_internal()
    }

    /// Write log output (goes to scrollback region).
    ///
    /// In scroll-region mode: writes to current cursor position in scroll region.
    /// In overlay mode: saves cursor, writes, then restores cursor.
    ///
    /// Returns `Ok(())` even if there's no log region (logs are silently dropped
    /// when UI takes the full terminal height).
    pub fn write_log(&mut self, text: &str) -> io::Result<()> {
        let log_row = self.config.log_bottom_row();

        // If there's no room for logs, silently drop
        if log_row == 0 {
            return Ok(());
        }

        match self.config.strategy {
            InlineStrategy::ScrollRegion => {
                // Cursor should be in scroll region; just write
                let safe_text = Self::sanitize_scroll_region_log_text(text);
                if !safe_text.is_empty() {
                    self.writer.write_all(safe_text.as_bytes())?;
                }
            }
            InlineStrategy::OverlayRedraw | InlineStrategy::Hybrid => {
                // Save cursor, move to log area, write, restore
                self.writer.write_all(CURSOR_SAVE)?;
                self.cursor_saved = true;

                // Move to bottom of log region
                self.writer.write_all(&cursor_position(log_row, 1))?;
                self.writer.write_all(ERASE_LINE)?;

                // Strip ANSI/C1 escape sequences first, then keep overlay logging
                // single-line so wraps/newlines never scribble into the UI region below.
                let stripped = Self::sanitize_scroll_region_log_text(text);
                let safe_line =
                    sanitize_overlay_log_line(&stripped, usize::from(self.config.term_width));
                if !safe_line.is_empty() {
                    self.writer.write_all(safe_line.as_bytes())?;
                }

                // Restore cursor
                self.writer.write_all(CURSOR_RESTORE)?;
                self.cursor_saved = false;
            }
        }
        self.writer.flush()
    }

    /// Present a UI frame.
    ///
    /// # Invariants
    /// - Cursor position is saved before and restored after.
    /// - UI region is redrawn without affecting scrollback.
    /// - Synchronized output wraps the operation if enabled.
    pub fn present_ui<F>(&mut self, render_fn: F) -> io::Result<()>
    where
        F: FnOnce(&mut W, &InlineConfig) -> io::Result<()>,
    {
        if !self.config.is_valid() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid inline mode configuration",
            ));
        }

        let sync_output_enabled = self.sync_output_enabled();

        // Begin sync output to prevent flicker.
        if sync_output_enabled && !self.in_sync_block {
            // Mark active before write so cleanup conservatively emits SYNC_END
            // even if begin write fails after partial bytes.
            self.in_sync_block = true;
            if let Err(err) = self.writer.write_all(SYNC_BEGIN) {
                // Best-effort immediate close to avoid leaving terminal state
                // in synchronized-output mode on begin-write failure.
                let _ = self.writer.write_all(SYNC_END);
                self.in_sync_block = false;
                let _ = self.writer.flush();
                return Err(err);
            }
        }

        // Save cursor position
        self.writer.write_all(CURSOR_SAVE)?;
        self.cursor_saved = true;

        let operation_result = (|| -> io::Result<()> {
            // Move to UI region
            let ui_row = self.config.ui_top_row();
            self.writer.write_all(&cursor_position(ui_row, 1))?;

            // Clear and render each UI line
            for row in 0..self.config.ui_height {
                self.writer
                    .write_all(&cursor_position(ui_row.saturating_add(row), 1))?;
                self.writer.write_all(ERASE_LINE)?;
            }

            // Move back to start of UI and let caller render
            self.writer.write_all(&cursor_position(ui_row, 1))?;
            render_fn(&mut self.writer, &self.config)?;
            Ok(())
        })();

        // Always attempt to restore terminal state even if rendering failed.
        let restore_result = self.writer.write_all(CURSOR_RESTORE);
        if restore_result.is_ok() {
            self.cursor_saved = false;
        }

        let sync_end_result = if sync_output_enabled && self.in_sync_block {
            let res = self.writer.write_all(SYNC_END);
            if res.is_ok() {
                self.in_sync_block = false;
            }
            Some(res)
        } else {
            if !sync_output_enabled {
                // Defensive stale-state cleanup: clear internal state without
                // emitting DEC 2026 when policy disables synchronized output.
                self.in_sync_block = false;
            }
            None
        };

        let flush_result = self.writer.flush();

        // If cleanup fails, surface that first so callers can treat terminal
        // state restoration issues as higher-severity than render errors.
        let cleanup_error = restore_result
            .err()
            .or_else(|| sync_end_result.and_then(Result::err))
            .or_else(|| flush_result.err());
        if let Some(err) = cleanup_error {
            return Err(err);
        }
        operation_result
    }

    fn sanitize_scroll_region_log_text(text: &str) -> String {
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(text.len());
        let mut i = 0;

        while i < bytes.len() {
            match bytes[i] {
                // ESC - strip full sequence payload (CSI/OSC/DCS/APC/single-char escapes).
                0x1B => {
                    i = Self::skip_escape_sequence(bytes, i);
                }
                // Preserve LF and normalize CR to LF.
                0x0A => {
                    out.push('\n');
                    i += 1;
                }
                0x0D => {
                    out.push('\n');
                    i += 1;
                }
                // Strip remaining C0 controls and DEL.
                0x00..=0x1F | 0x7F => {
                    i += 1;
                }
                // Printable ASCII.
                0x20..=0x7E => {
                    out.push(bytes[i] as char);
                    i += 1;
                }
                // UTF-8: decode and drop C1 controls (U+0080..U+009F), skipping C1 CSI payload.
                _ => {
                    if let Some((ch, len)) = Self::decode_utf8_char(&bytes[i..]) {
                        i += len;
                        if ch == '\u{009B}' {
                            // 8-bit C1 CSI: skip parameter/intermediate/final bytes.
                            while i < bytes.len() {
                                let b = bytes[i];
                                if (0x40..=0x7E).contains(&b) {
                                    i += 1;
                                    break;
                                }
                                if !(0x20..=0x3F).contains(&b) {
                                    break;
                                }
                                i += 1;
                            }
                        } else if !('\u{0080}'..='\u{009F}').contains(&ch) {
                            out.push(ch);
                        }
                    } else {
                        i += 1;
                    }
                }
            }
        }

        out
    }

    fn skip_escape_sequence(bytes: &[u8], start: usize) -> usize {
        let mut i = start + 1; // Skip ESC
        if i >= bytes.len() {
            return i;
        }

        match bytes[i] {
            // CSI sequence: ESC [ params... final_byte
            b'[' => {
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if (0x40..=0x7E).contains(&b) {
                        return i + 1;
                    }
                    if !(0x20..=0x3F).contains(&b) {
                        return i;
                    }
                    i += 1;
                }
            }
            // OSC sequence: ESC ] ... (BEL or ST)
            b']' => {
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == 0x07 {
                        return i + 1;
                    }
                    if b == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        return i + 2;
                    }
                    if b == 0x1B || b < 0x20 {
                        return i;
                    }
                    i += 1;
                }
            }
            // DCS/SOS/PM/APC: ESC P/X/^/_ ... ST
            b'P' | b'X' | b'^' | b'_' => {
                i += 1;
                while i < bytes.len() {
                    let b = bytes[i];
                    if b == 0x1B && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                        return i + 2;
                    }
                    if b == 0x1B || b < 0x20 {
                        return i;
                    }
                    i += 1;
                }
            }
            // Single-char escape sequences.
            0x20..=0x7E => return i + 1,
            _ => {}
        }

        i
    }

    fn decode_utf8_char(bytes: &[u8]) -> Option<(char, usize)> {
        if bytes.is_empty() {
            return None;
        }

        let first = bytes[0];
        let (expected_len, mut codepoint) = match first {
            0x00..=0x7F => return Some((first as char, 1)),
            0xC0..=0xDF => (2, (first & 0x1F) as u32),
            0xE0..=0xEF => (3, (first & 0x0F) as u32),
            0xF0..=0xF7 => (4, (first & 0x07) as u32),
            _ => return None,
        };

        if bytes.len() < expected_len {
            return None;
        }

        for &b in bytes.iter().take(expected_len).skip(1) {
            if (b & 0xC0) != 0x80 {
                return None;
            }
            codepoint = (codepoint << 6) | (b & 0x3F) as u32;
        }

        let min_codepoint = match expected_len {
            2 => 0x80,
            3 => 0x800,
            4 => 0x1_0000,
            _ => return None,
        };
        if codepoint < min_codepoint {
            return None;
        }

        char::from_u32(codepoint).map(|c| (c, expected_len))
    }

    /// Internal cleanup - guaranteed to run on drop.
    fn cleanup_internal(&mut self) -> io::Result<()> {
        let sync_output_enabled = self.sync_output_enabled();

        // End any pending sync block
        if self.in_sync_block {
            if sync_output_enabled {
                let _ = self.writer.write_all(SYNC_END);
            }
            self.in_sync_block = false;
        }

        // Reset scroll region if we set one
        if self.scroll_region_set {
            let _ = self.writer.write_all(RESET_SCROLL_REGION);
            self.scroll_region_set = false;
        }

        // Restore cursor only if we saved it (avoid restoring to stale position)
        if self.cursor_saved {
            let _ = self.writer.write_all(CURSOR_RESTORE);
            self.cursor_saved = false;
        }

        self.writer.flush()
    }
}

/// Reduce arbitrary (already escape-sanitized or raw) text to at most one
/// display line: everything from the first `\n`/`\r` onward is dropped,
/// remaining control characters are skipped, and the result is truncated to
/// `max_cols` terminal columns using Unicode display width.
///
/// Used by overlay-style inline logging ([`InlineRenderer::write_log`] and
/// `TerminalWriter::write_log`) where emitting a newline would scroll (and
/// corrupt) the displayed UI.
pub fn sanitize_overlay_log_line(text: &str, max_cols: usize) -> String {
    if max_cols == 0 {
        return String::new();
    }

    let mut out = String::new();
    let mut used_cols = 0usize;

    // Take the maximum of the workspace's grapheme-cluster width and the
    // per-scalar `wcwidth` sum. Grapheme-aware terminals and scalar-advancing
    // terminals disagree in both directions:
    // - A lone regional indicator is 2 columns to `grapheme_width` and 1 to
    //   `UnicodeWidthChar::width`.
    // - Prepend clusters like `U+0600 + ' '` are 1 column to `grapheme_width`
    //   and 2 (`1 + 1`) to scalar-advancing terminals (including xterm and
    //   `VirtualTerminal`), and ZWJ/modifier emoji similarly advance further on
    //   scalar terminals.
    // Taking the maximum ensures neither terminal class wraps on the bottom row
    // and scrolls a top-anchored UI away (bd-ojjqa).
    for grapheme in text.graphemes(true) {
        // One display line: `\r\n` is a single grapheme, so test the start.
        if grapheme.starts_with('\n') || grapheme.starts_with('\r') {
            break;
        }

        // Skip control characters so logs cannot inject cursor motion.
        if grapheme.chars().any(char::is_control) {
            continue;
        }

        let grapheme_w = crate::text_width::grapheme_width(grapheme);
        let scalar_w: usize = grapheme
            .chars()
            .map(|ch| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0))
            .sum();
        let width = grapheme_w.max(scalar_w);
        if width == 0 {
            // Keep a zero-width cluster only when it can attach to prior text.
            if !out.is_empty() {
                out.push_str(grapheme);
            }
            continue;
        }

        if used_cols.saturating_add(width) > max_cols {
            break;
        }

        out.push_str(grapheme);
        used_cols += width;
        if used_cols == max_cols {
            break;
        }
    }

    out
}

impl<W: Write> Drop for InlineRenderer<W> {
    fn drop(&mut self) {
        // Best-effort cleanup on drop (including panic)
        let _ = self.cleanup_internal();
    }
}

// ============================================================================
// Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    type TestWriter = Cursor<Vec<u8>>;

    fn test_writer() -> TestWriter {
        Cursor::new(Vec::new())
    }

    fn writer_contains_sequence(writer: &TestWriter, seq: &[u8]) -> bool {
        writer
            .get_ref()
            .windows(seq.len())
            .any(|window| window == seq)
    }

    fn writer_clear(writer: &mut TestWriter) {
        writer.get_mut().clear();
    }

    fn sync_policy_allows() -> bool {
        TerminalCapabilities::with_overrides().use_sync_output()
    }

    #[test]
    fn config_calculates_regions_correctly() {
        // 24 row terminal, 6 row UI
        let config = InlineConfig::new(6, 24, 80);
        assert_eq!(config.ui_top_row(), 19); // rows 19-24 are UI
        assert_eq!(config.log_bottom_row(), 18); // rows 1-18 are logs
    }

    #[test]
    fn strategy_selection_prefers_overlay_in_mux() {
        let mut caps = TerminalCapabilities::basic();
        caps.in_tmux = true;
        caps.scroll_region = true;
        caps.sync_output = true;

        assert_eq!(InlineStrategy::select(&caps), InlineStrategy::OverlayRedraw);
    }

    #[test]
    fn strategy_selection_uses_scroll_region_in_modern_terminal() {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = true;

        assert_eq!(InlineStrategy::select(&caps), InlineStrategy::ScrollRegion);
    }

    #[test]
    fn strategy_selection_uses_hybrid_without_sync() {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = true;
        caps.sync_output = false;

        assert_eq!(InlineStrategy::select(&caps), InlineStrategy::Hybrid);
    }

    #[test]
    fn enter_sets_scroll_region_for_scroll_strategy() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.enter().unwrap();

        // Should set scroll region: ESC [ 1 ; 18 r
        assert!(writer_contains_sequence(&renderer.writer, b"\x1b[1;18r"));
    }

    #[test]
    fn exit_resets_scroll_region() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.enter().unwrap();
        renderer.exit().unwrap();

        // Should reset scroll region: ESC [ r
        assert!(writer_contains_sequence(
            &renderer.writer,
            RESET_SCROLL_REGION
        ));
    }

    #[test]
    fn present_ui_saves_and_restores_cursor() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer
            .present_ui(|w, _| {
                w.write_all(b"UI Content")?;
                Ok(())
            })
            .unwrap();

        // Should save cursor (ESC 7)
        assert!(writer_contains_sequence(&renderer.writer, CURSOR_SAVE));
        // Should restore cursor (ESC 8)
        assert!(writer_contains_sequence(&renderer.writer, CURSOR_RESTORE));
    }

    #[test]
    fn present_ui_uses_sync_output_when_enabled() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80)
            .with_strategy(InlineStrategy::OverlayRedraw)
            .with_sync_output(true);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.present_ui(|_, _| Ok(())).unwrap();

        if sync_policy_allows() {
            assert!(writer_contains_sequence(&renderer.writer, SYNC_BEGIN));
            assert!(writer_contains_sequence(&renderer.writer, SYNC_END));
        } else {
            assert!(!writer_contains_sequence(&renderer.writer, SYNC_BEGIN));
            assert!(!writer_contains_sequence(&renderer.writer, SYNC_END));
        }
    }

    #[test]
    fn drop_cleans_up_scroll_region() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);

        {
            let mut renderer = InlineRenderer::new(writer, config);
            renderer.enter().unwrap();
            // Renderer dropped here
        }

        // Can't easily test drop output, but this verifies no panic
    }

    #[test]
    fn write_log_preserves_cursor_in_overlay_mode() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.write_log("test log\n").unwrap();

        // Should save and restore cursor
        assert!(writer_contains_sequence(&renderer.writer, CURSOR_SAVE));
        assert!(writer_contains_sequence(&renderer.writer, CURSOR_RESTORE));
    }

    #[test]
    fn write_log_overlay_truncates_to_single_safe_line() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 5).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.write_log("ABCDE\nSECOND").unwrap();

        let output = String::from_utf8_lossy(renderer.writer.get_ref());
        assert!(output.contains("ABCDE"));
        assert!(!output.contains("SECOND"));
        assert!(!output.contains('\n'));
    }

    #[test]
    fn write_log_overlay_truncates_wide_chars_by_display_width() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 3).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.write_log("ab界Z").unwrap();

        let output = String::from_utf8_lossy(renderer.writer.get_ref());
        assert!(output.contains("ab"));
        assert!(!output.contains('界'));
        assert!(!output.contains('Z'));
    }

    #[test]
    fn write_log_overlay_allows_wide_char_when_it_exactly_fits_width() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 4).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.write_log("ab界Z").unwrap();

        let output = String::from_utf8_lossy(renderer.writer.get_ref());
        assert!(output.contains("ab界"));
        assert!(!output.contains('Z'));
    }

    #[test]
    fn hybrid_does_not_set_scroll_region_in_enter() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::Hybrid);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.enter().unwrap();

        // Hybrid should NOT set scroll region (uses overlay baseline)
        assert!(!writer_contains_sequence(&renderer.writer, b"\x1b[1;18r"));
        assert!(!renderer.scroll_region_set);
    }

    #[test]
    fn config_is_valid_checks_boundaries() {
        // Valid config
        let valid = InlineConfig::new(6, 24, 80);
        assert!(valid.is_valid());

        // UI takes all rows (no room for logs)
        let full_ui = InlineConfig::new(24, 24, 80);
        assert!(!full_ui.is_valid());

        // Zero UI height
        let no_ui = InlineConfig::new(0, 24, 80);
        assert!(!no_ui.is_valid());

        // Single row terminal
        let tiny = InlineConfig::new(1, 1, 80);
        assert!(!tiny.is_valid());
    }

    #[test]
    fn log_bottom_row_zero_when_no_room() {
        // UI takes full height
        let config = InlineConfig::new(24, 24, 80);
        assert_eq!(config.log_bottom_row(), 0);
    }

    #[test]
    fn write_log_silently_drops_when_no_log_region() {
        let writer = test_writer();
        // UI takes full height - no room for logs
        let config = InlineConfig::new(24, 24, 80).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        // Should succeed but not write anything meaningful
        renderer.write_log("test log\n").unwrap();

        // Should not have written cursor save/restore since we bailed early
        assert!(!writer_contains_sequence(&renderer.writer, CURSOR_SAVE));
    }

    #[test]
    fn cleanup_does_not_restore_unsaved_cursor() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);
        let mut renderer = InlineRenderer::new(writer, config);

        // Just enter and exit, never save cursor explicitly
        renderer.enter().unwrap();
        writer_clear(&mut renderer.writer); // Clear output to check cleanup behavior
        renderer.exit().unwrap();

        // Should NOT restore cursor since we never saved it
        assert!(!writer_contains_sequence(&renderer.writer, CURSOR_RESTORE));
    }

    #[test]
    fn inline_strategy_default_is_hybrid() {
        assert_eq!(InlineStrategy::default(), InlineStrategy::Hybrid);
    }

    #[test]
    fn config_ui_top_row_clamps_to_1() {
        // ui_height >= term_height means saturating_sub yields 0, +1 = 1
        let config = InlineConfig::new(30, 24, 80);
        assert!(config.ui_top_row() >= 1);
    }

    #[test]
    fn strategy_select_fallback_no_scroll_no_sync() {
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = false;
        caps.sync_output = false;
        assert_eq!(InlineStrategy::select(&caps), InlineStrategy::OverlayRedraw);
    }

    #[test]
    fn write_log_in_scroll_region_mode() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.enter().unwrap();
        renderer.write_log("hello\n").unwrap();

        // In scroll-region mode, log is written directly without cursor save/restore
        let output = renderer.writer.get_ref();
        assert!(output.windows(b"hello\n".len()).any(|w| w == b"hello\n"));
    }

    #[test]
    fn write_log_in_scroll_region_mode_sanitizes_escape_payloads() {
        let writer = test_writer();
        let config = InlineConfig::new(6, 24, 80).with_strategy(InlineStrategy::ScrollRegion);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.enter().unwrap();
        renderer
            .write_log("safe\x1b]52;c;SGVsbG8=\x1b\\tail\u{009d}x\n")
            .unwrap();

        let output = String::from_utf8_lossy(renderer.writer.get_ref());
        assert!(output.contains("safetailx\n"));
        assert!(
            !output.contains("52;c;SGVsbG8"),
            "OSC payload should not survive scroll-region log sanitization"
        );
        assert!(
            !output.contains('\u{009d}'),
            "C1 controls must be stripped in scroll-region logging"
        );
    }

    #[test]
    fn present_ui_clears_ui_lines() {
        let writer = test_writer();
        let config = InlineConfig::new(2, 10, 80).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        renderer.present_ui(|_, _| Ok(())).unwrap();

        // Should contain ERASE_LINE sequences for the 2 UI rows
        let count = renderer
            .writer
            .get_ref()
            .windows(ERASE_LINE.len())
            .filter(|w| *w == ERASE_LINE)
            .count();
        assert_eq!(count, 2);
    }

    #[test]
    fn present_ui_render_error_still_restores_state() {
        let writer = test_writer();
        let config = InlineConfig::new(2, 10, 80)
            .with_strategy(InlineStrategy::OverlayRedraw)
            .with_sync_output(true);
        let mut renderer = InlineRenderer::new(writer, config);

        let err = renderer
            .present_ui(|_, _| Err(io::Error::other("boom")))
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Other);

        assert!(writer_contains_sequence(&renderer.writer, CURSOR_RESTORE));
        if sync_policy_allows() {
            assert!(writer_contains_sequence(&renderer.writer, SYNC_END));
        } else {
            assert!(!writer_contains_sequence(&renderer.writer, SYNC_END));
        }
        assert!(!renderer.cursor_saved);
        assert!(!renderer.in_sync_block);
    }

    #[test]
    fn cleanup_skips_sync_end_when_sync_output_disabled() {
        let writer = test_writer();
        let config = InlineConfig::new(2, 10, 80)
            .with_strategy(InlineStrategy::OverlayRedraw)
            .with_sync_output(false);
        let mut renderer = InlineRenderer::new(writer, config);
        renderer.in_sync_block = true;

        renderer.cleanup_internal().unwrap();

        assert!(
            !writer_contains_sequence(&renderer.writer, SYNC_END),
            "sync_end must not be emitted when synchronized output is disabled"
        );
        assert!(!renderer.in_sync_block);
    }

    #[test]
    fn present_ui_rejects_invalid_config() {
        let writer = test_writer();
        let config = InlineConfig::new(0, 24, 80).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(writer, config);

        let err = renderer.present_ui(|_, _| Ok(())).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(!writer_contains_sequence(&renderer.writer, CURSOR_SAVE));
    }

    #[test]
    fn config_new_defaults() {
        let config = InlineConfig::new(5, 20, 100);
        assert_eq!(config.ui_height, 5);
        assert_eq!(config.term_height, 20);
        assert_eq!(config.term_width, 100);
        assert_eq!(config.strategy, InlineStrategy::Hybrid);
        assert!(!config.use_sync_output);
    }

    /// The overlay clamp measured width by summing `UnicodeWidthChar` per
    /// scalar, which disagrees with every width function in this workspace on
    /// a lone regional indicator: one column there, two everywhere else. A
    /// two-column glyph therefore fit a one-column overlay, one past the
    /// clamp that exists to stop the line wrapping into the UI.
    #[test]
    fn the_overlay_clamp_measures_width_the_way_the_rest_of_the_crate_does() {
        let half_flag = "\u{1F1EB}";
        assert_eq!(crate::text_width::grapheme_width(half_flag), 2);
        assert_eq!(sanitize_overlay_log_line(half_flag, 1), "");
        assert_eq!(sanitize_overlay_log_line(half_flag, 2), half_flag);

        // Whatever survives never exceeds the width it was clamped to.
        for text in [
            "\u{1F1EB}\u{1F1F7}",
            "\u{1F1EB}a",
            "中中中",
            "a\u{301}bc",
            "🦀🦀",
            "ab",
        ] {
            for cols in 0..8usize {
                let out = sanitize_overlay_log_line(text, cols);
                assert!(
                    crate::text_width::display_width(&out) <= cols,
                    "{text:?} at {cols} columns produced {out:?}"
                );
            }
        }
    }

    /// The other half of the contract: one line, and nothing that can move
    /// the cursor.
    #[test]
    fn the_overlay_clamp_keeps_one_line_and_drops_cursor_motion() {
        assert_eq!(sanitize_overlay_log_line("a\nb", 40), "a");
        assert_eq!(sanitize_overlay_log_line("a\r\nb", 40), "a");
        assert_eq!(sanitize_overlay_log_line("a\u{1b}[2Jb\u{7}c", 40), "a[2Jbc");
        let out = sanitize_overlay_log_line("x\u{1b}[31my\nz", 40);
        assert!(
            !out.contains('\n') && !out.chars().any(char::is_control),
            "{out:?}"
        );
    }

    /// Regression test for bd-ojjqa: Prepend clusters such as `U+0600 + ' '`
    /// measure 1 column by `grapheme_width` but 2 columns on scalar-advancing
    /// terminals (`UnicodeWidthChar::width` per codepoint). Clamping must bound
    /// both grapheme width and scalar-sum width to `max_cols` so the bottom row
    /// cannot wrap and scroll a top-anchored UI away.
    #[test]
    fn overlay_clamp_bounds_scalar_and_grapheme_widths_for_prepend_clusters() {
        let minimal = format!(" \u{0600}{}\0{}", " ".repeat(7), " ".repeat(11));
        let clamped = sanitize_overlay_log_line(&minimal, 20);
        let grapheme_cols = crate::text_width::display_width(&clamped);
        let scalar_cols: usize = clamped
            .chars()
            .map(|ch| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0))
            .sum();
        assert!(
            grapheme_cols <= 20 && scalar_cols <= 20,
            "clamped={clamped:?} grapheme_cols={grapheme_cols} scalar_cols={scalar_cols}"
        );

        for text in [
            "\u{0600} abcdef",
            " \u{0600}       \0           ",
            "👍🏽👍🏽👍🏽",
            "👨\u{200D}👩\u{200D}👧\u{200D}👦",
            "\u{0600}中x",
        ] {
            for cols in 0..=12usize {
                let out = sanitize_overlay_log_line(text, cols);
                let gw = crate::text_width::display_width(&out);
                let sw: usize = out
                    .chars()
                    .map(|ch| unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0))
                    .sum();
                assert!(
                    gw <= cols && sw <= cols,
                    "{text:?} at {cols} cols -> {out:?} (gw={gw}, sw={sw})"
                );
            }
        }
    }

    #[test]
    fn overlay_write_log_strips_ansi_osc_and_c1_escape_payloads() {
        let mut buf = Vec::new();
        let cfg = InlineConfig::new(4, 10, 40).with_strategy(InlineStrategy::OverlayRedraw);
        let mut renderer = InlineRenderer::new(&mut buf, cfg);
        renderer
            .write_log("\x1b[31merror\x1b[0m \x1b]0;title\x07\u{009B}2Jmsg")
            .unwrap();
        drop(renderer);
        let out = String::from_utf8_lossy(&buf);
        assert!(out.contains("error msg"), "got: {out:?}");
        assert!(!out.contains("[31m"), "CSI payload leaked: {out:?}");
        assert!(!out.contains("]0;title"), "OSC payload leaked: {out:?}");
        assert!(!out.contains("2J"), "C1 CSI payload leaked: {out:?}");
    }
}
