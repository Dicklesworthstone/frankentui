#![forbid(unsafe_code)]

//! Spotlight overlay widget for highlighting target widgets during tours.
//!
//! # Invariants
//!
//! 1. The spotlight creates a dimmed overlay with a "cutout" for the target.
//! 2. The info panel is positioned to avoid obscuring the target.
//! 3. Animation state is deterministic given elapsed time.
//!
//! # Example
//!
//! ```ignore
//! use ftui_extras::help::{Spotlight, SpotlightConfig};
//!
//! let spotlight = Spotlight::new()
//!     .target(Rect::new(10, 5, 20, 3))
//!     .title("Search Bar")
//!     .content("Use this to find items quickly.");
//! ```

use ftui_core::geometry::Rect;
// Measure as the buffer draws: see the note on the same import in charts.rs.
use ftui_core::text_width::{display_width, grapheme_width};
use ftui_render::cell::{Cell, PackedRgba};
use ftui_render::frame::Frame;
use ftui_style::Style;
use ftui_widgets::Widget;
use unicode_segmentation::UnicodeSegmentation;

use super::grapheme_content;

/// Spotlight configuration.
#[derive(Debug, Clone)]
pub struct SpotlightConfig {
    /// Overlay dim color (semi-transparent).
    pub overlay_color: PackedRgba,
    /// Info panel background color.
    pub panel_bg: PackedRgba,
    /// Info panel foreground color.
    pub panel_fg: PackedRgba,
    /// Title style.
    pub title_style: Style,
    /// Content style.
    pub content_style: Style,
    /// Navigation hint style.
    pub hint_style: Style,
    /// Padding around the target (spotlight "breathing room").
    pub target_padding: u16,
    /// Panel max width.
    pub panel_max_width: u16,
    /// Panel padding.
    pub panel_padding: u16,
    /// Show navigation hints.
    pub show_hints: bool,
}

impl Default for SpotlightConfig {
    fn default() -> Self {
        Self {
            overlay_color: PackedRgba::rgba(0, 0, 0, 180),
            panel_bg: PackedRgba::rgb(40, 44, 52),
            panel_fg: PackedRgba::rgb(220, 220, 220),
            title_style: Style::new().fg(PackedRgba::rgb(97, 175, 239)),
            content_style: Style::new().fg(PackedRgba::rgb(200, 200, 200)),
            hint_style: Style::new().fg(PackedRgba::rgb(140, 140, 140)),
            target_padding: 1,
            panel_max_width: 50,
            panel_padding: 1,
            show_hints: true,
        }
    }
}

impl SpotlightConfig {
    /// Set overlay color.
    #[must_use]
    pub fn overlay_color(mut self, color: PackedRgba) -> Self {
        self.overlay_color = color;
        self
    }

    /// Set panel background.
    #[must_use]
    pub fn panel_bg(mut self, color: PackedRgba) -> Self {
        self.panel_bg = color;
        self
    }

    /// Set panel foreground.
    #[must_use]
    pub fn panel_fg(mut self, color: PackedRgba) -> Self {
        self.panel_fg = color;
        self
    }

    /// Set title style.
    #[must_use]
    pub fn title_style(mut self, style: Style) -> Self {
        self.title_style = style;
        self
    }

    /// Set target padding.
    #[must_use]
    pub fn target_padding(mut self, padding: u16) -> Self {
        self.target_padding = padding;
        self
    }

    /// Set panel max width.
    #[must_use]
    pub fn panel_max_width(mut self, width: u16) -> Self {
        self.panel_max_width = width;
        self
    }

    /// Set whether to show navigation hints.
    #[must_use]
    pub fn show_hints(mut self, show: bool) -> Self {
        self.show_hints = show;
        self
    }
}

/// Position for the info panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelPosition {
    /// Above the target.
    Above,
    /// Below the target.
    Below,
    /// Left of the target.
    Left,
    /// Right of the target.
    Right,
}

/// Spotlight overlay widget.
#[derive(Debug, Clone)]
pub struct Spotlight {
    /// Target bounds to highlight.
    target: Option<Rect>,
    /// Step title.
    title: String,
    /// Step content.
    content: String,
    /// Progress indicator (e.g., "2 of 5").
    progress: Option<String>,
    /// Navigation hints (e.g., "Enter: Next | Esc: Skip").
    hints: Option<String>,
    /// Configuration.
    config: SpotlightConfig,
    /// Force panel position.
    forced_position: Option<PanelPosition>,
}

impl Default for Spotlight {
    fn default() -> Self {
        Self::new()
    }
}

impl Spotlight {
    /// Create a new spotlight.
    #[must_use]
    pub fn new() -> Self {
        Self {
            target: None,
            title: String::new(),
            content: String::new(),
            progress: None,
            hints: None,
            config: SpotlightConfig::default(),
            forced_position: None,
        }
    }

    /// Set the target bounds.
    #[must_use]
    pub fn target(mut self, bounds: Rect) -> Self {
        self.target = Some(bounds);
        self
    }

    /// Set the title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }

    /// Set the content.
    #[must_use]
    pub fn content(mut self, content: impl Into<String>) -> Self {
        self.content = content.into();
        self
    }

    /// Set progress text.
    #[must_use]
    pub fn progress(mut self, progress: impl Into<String>) -> Self {
        self.progress = Some(progress.into());
        self
    }

    /// Set navigation hints.
    #[must_use]
    pub fn hints(mut self, hints: impl Into<String>) -> Self {
        self.hints = Some(hints.into());
        self
    }

    /// Set configuration.
    #[must_use]
    pub fn config(mut self, config: SpotlightConfig) -> Self {
        self.config = config;
        self
    }

    /// Force panel position.
    #[must_use]
    pub fn force_position(mut self, position: PanelPosition) -> Self {
        self.forced_position = Some(position);
        self
    }

    /// Get padded target bounds.
    fn padded_target(&self) -> Option<Rect> {
        self.target.map(|t| {
            let pad = self.config.target_padding;
            Rect::new(
                t.x.saturating_sub(pad),
                t.y.saturating_sub(pad),
                t.width + pad * 2,
                t.height + pad * 2,
            )
        })
    }

    /// Wrap text into lines respecting max width.
    fn wrap_text(&self, text: &str, max_width: usize) -> Vec<String> {
        if max_width == 0 {
            return vec![];
        }

        let mut lines = Vec::new();
        for paragraph in text.lines() {
            if paragraph.is_empty() {
                lines.push(String::new());
                continue;
            }

            let mut current_line = String::new();
            let mut current_width: usize = 0;

            for word in paragraph.split_whitespace() {
                let word_width = display_width(word);

                if current_width == 0 {
                    current_line = word.to_string();
                    current_width = word_width;
                } else if current_width + 1 + word_width <= max_width {
                    current_line.push(' ');
                    current_line.push_str(word);
                    current_width += 1 + word_width;
                } else {
                    lines.push(current_line);
                    current_line = word.to_string();
                    current_width = word_width;
                }
            }

            if !current_line.is_empty() {
                lines.push(current_line);
            }
        }

        lines
    }

    /// Calculate panel dimensions.
    fn panel_size(&self, screen: Rect) -> (u16, u16) {
        let padding = self.config.panel_padding as usize;
        let inner_width = (self.config.panel_max_width as usize).saturating_sub(padding * 2);

        let title_lines = self.wrap_text(&self.title, inner_width);
        let content_lines = self.wrap_text(&self.content, inner_width);

        let mut height = padding * 2;
        height += title_lines.len();
        if !content_lines.is_empty() {
            height += 1; // Spacing
            height += content_lines.len();
        }
        if self.progress.is_some() {
            height += 1;
        }
        if self.config.show_hints && self.hints.is_some() {
            height += 1;
        }

        let max_line_width = title_lines
            .iter()
            .chain(content_lines.iter())
            .map(|l| display_width(l.as_str()))
            .max()
            .unwrap_or(0);

        let width = (max_line_width + padding * 2)
            .min(self.config.panel_max_width as usize)
            .min(screen.width as usize);

        (width as u16, height as u16)
    }

    /// Calculate panel position.
    fn panel_position(&self, screen: Rect) -> (u16, u16, PanelPosition) {
        let (width, height) = self.panel_size(screen);
        let target = self.padded_target().unwrap_or(Rect::new(
            screen.x.saturating_add(screen.width / 2),
            screen.y.saturating_add(screen.height / 2),
            0,
            0,
        ));

        let gap = 1u16;

        // Helper to check if position fits
        let fits = |x: i32, y: i32| -> bool {
            x >= screen.x as i32
                && y >= screen.y as i32
                && x + width as i32 <= screen.right() as i32
                && y + height as i32 <= screen.bottom() as i32
        };

        // Try positions in order: below, above, right, left
        let below = (target.x as i32, target.bottom() as i32 + gap as i32);
        let above = (
            target.x as i32,
            target.y as i32 - height as i32 - gap as i32,
        );
        let right = (target.right() as i32 + gap as i32, target.y as i32);
        let left = (target.x as i32 - width as i32 - gap as i32, target.y as i32);

        let (x, y, pos) = match self.forced_position {
            Some(PanelPosition::Below) => (below.0, below.1, PanelPosition::Below),
            Some(PanelPosition::Above) => (above.0, above.1, PanelPosition::Above),
            Some(PanelPosition::Right) => (right.0, right.1, PanelPosition::Right),
            Some(PanelPosition::Left) => (left.0, left.1, PanelPosition::Left),
            None => {
                if fits(below.0, below.1) {
                    (below.0, below.1, PanelPosition::Below)
                } else if fits(above.0, above.1) {
                    (above.0, above.1, PanelPosition::Above)
                } else if fits(right.0, right.1) {
                    (right.0, right.1, PanelPosition::Right)
                } else if fits(left.0, left.1) {
                    (left.0, left.1, PanelPosition::Left)
                } else {
                    // Default to below, clamped
                    (below.0, below.1, PanelPosition::Below)
                }
            }
        };

        // Clamp to screen bounds (upper bound first so narrow/short screens stay >= screen.x/y).
        let clamped_x = x
            .min((screen.right() as i32).saturating_sub(width as i32))
            .max(screen.x as i32);
        let clamped_y = y
            .min((screen.bottom() as i32).saturating_sub(height as i32))
            .max(screen.y as i32);

        (clamped_x.max(0) as u16, clamped_y.max(0) as u16, pos)
    }

    /// Render the dimmed overlay (excluding target area, clipped to active scissor).
    fn render_overlay(&self, frame: &mut Frame, area: Rect) {
        let target = self.padded_target();
        let overlay_color = self.config.overlay_color;
        let clipped = area.intersection(&frame.buffer.current_scissor());

        for y in clipped.y..clipped.bottom() {
            for x in clipped.x..clipped.right() {
                // Skip the target cutout area
                if let Some(t) = target
                    && x >= t.x
                    && x < t.right()
                    && y >= t.y
                    && y < t.bottom()
                {
                    continue;
                }

                if let Some(cell) = frame.buffer.get_mut(x, y) {
                    // Blend overlay color onto existing background
                    match overlay_color.a() {
                        0 => {}
                        255 => cell.bg = overlay_color,
                        _ => cell.bg = overlay_color.over(cell.bg),
                    }
                }
            }
        }
    }

    /// Render the info panel.
    fn render_panel(&self, frame: &mut Frame, area: Rect) {
        let (px, py, _pos) = self.panel_position(area);
        let (width, height) = self.panel_size(area);
        let panel_rect = Rect::new(px, py, width, height);

        if panel_rect.is_empty() || width < 2 || height < 2 {
            return;
        }

        let apply_styling = frame.buffer.degradation.apply_styling();
        let scissor = frame.buffer.current_scissor();
        let fill_rect = panel_rect.intersection(&scissor);

        // Fill panel background using set_raw so wide-char cleanup and scissor stay intact.
        let fill_cell = if apply_styling {
            Cell::from_char(' ')
                .with_fg(self.config.panel_fg)
                .with_bg(self.config.panel_bg)
        } else {
            Cell::from_char(' ')
        };
        for y in fill_rect.y..fill_rect.bottom() {
            for x in fill_rect.x..fill_rect.right() {
                frame.buffer.set_raw(x, y, fill_cell);
            }
        }

        let plain = Style::default();
        let title_style = if apply_styling {
            &self.config.title_style
        } else {
            &plain
        };
        let content_style = if apply_styling {
            &self.config.content_style
        } else {
            &plain
        };
        let hint_style = if apply_styling {
            &self.config.hint_style
        } else {
            &plain
        };

        let padding = self.config.panel_padding;
        let inner_width = (width as usize).saturating_sub(padding as usize * 2);
        let mut row = panel_rect.y.saturating_add(padding);
        let text_x = panel_rect.x.saturating_add(padding);
        let max_row = panel_rect.bottom().saturating_sub(padding);

        // Render title
        let title_lines = self.wrap_text(&self.title, inner_width);
        for line in &title_lines {
            if row >= max_row {
                break;
            }
            self.render_line(frame, text_x, row, line, title_style, inner_width);
            row = row.saturating_add(1);
        }

        // Render content
        let content_lines = self.wrap_text(&self.content, inner_width);
        if !content_lines.is_empty() {
            row = row.saturating_add(1); // Spacing
            for line in &content_lines {
                if row >= max_row {
                    break;
                }
                self.render_line(frame, text_x, row, line, content_style, inner_width);
                row = row.saturating_add(1);
            }
        }

        // Render progress
        if let Some(ref progress) = self.progress
            && row < max_row
        {
            self.render_line(frame, text_x, row, progress, hint_style, inner_width);
            row = row.saturating_add(1);
        }

        // Render hints
        if self.config.show_hints
            && let Some(ref hints) = self.hints
            && row < max_row
        {
            self.render_line(frame, text_x, row, hints, hint_style, inner_width);
        }

        if frame.a11y_enabled() {
            let clipped = panel_rect.intersection(&frame.buffer.current_scissor());
            if !clipped.is_empty() {
                use ftui_a11y::node::{A11yNodeInfo, A11yRole};
                let name = if self.title.trim().is_empty() {
                    "Spotlight"
                } else {
                    self.title.trim()
                };
                let mut desc_parts = Vec::new();
                let body: String = self
                    .content
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ");
                if !body.is_empty() {
                    desc_parts.push(body);
                }
                if let Some(ref progress) = self.progress
                    && !progress.trim().is_empty()
                {
                    desc_parts.push(progress.trim().to_string());
                }
                let joined = desc_parts.join(" — ");
                let mut chars = joined.chars();
                let truncated: String = chars.by_ref().take(200).collect();
                let desc = if chars.next().is_some() {
                    format!("{truncated}...")
                } else {
                    truncated
                };
                let mut node = A11yNodeInfo::new(
                    A11yNodeInfo::stable_id_for(A11yRole::Dialog, panel_rect),
                    A11yRole::Dialog,
                    clipped,
                )
                .with_name(name);
                if !desc.is_empty() {
                    node = node.with_description(desc);
                }
                frame.push_a11y(node);
            }
        }
    }

    /// Render a single line of text (scissor-clipped, honoring `style.attrs`).
    fn render_line(
        &self,
        frame: &mut Frame,
        start_x: u16,
        y: u16,
        text: &str,
        style: &Style,
        max_width: usize,
    ) {
        let scissor = frame.buffer.current_scissor();
        if y < scissor.y || y >= scissor.bottom() {
            return;
        }
        let mut x = start_x;
        let mut width_used = 0usize;

        for grapheme in text.graphemes(true) {
            let w = grapheme_width(grapheme);
            if w == 0 {
                continue;
            }
            if width_used.saturating_add(w) > max_width {
                break;
            }

            let end_x = x.saturating_add(w as u16);
            if x >= scissor.x && end_x <= scissor.right() {
                let content = grapheme_content(frame, grapheme, w);
                let mut cell = frame.buffer.get(x, y).copied().unwrap_or_default();
                cell.content = content;
                if let Some(fg) = style.fg {
                    cell.fg = fg;
                }
                // Buffer::set alpha-composites cell.bg over the existing cell bg;
                // use TRANSPARENT when style.bg is None so translucent panel_bg
                // is preserved without double-compositing.
                cell.bg = style.bg.unwrap_or(PackedRgba::TRANSPARENT);
                if let Some(attrs) = style.attrs {
                    let flags: ftui_render::cell::StyleFlags = attrs.into();
                    cell.attrs = cell.attrs.merged_flags(flags);
                }
                frame.buffer.set(x, y, cell);
            }

            x = end_x;
            width_used = width_used.saturating_add(w);
        }
    }

    /// Get the panel bounds for hit testing.
    #[must_use]
    pub fn panel_bounds(&self, screen: Rect) -> Rect {
        let (px, py, _) = self.panel_position(screen);
        let (width, height) = self.panel_size(screen);
        Rect::new(px, py, width, height)
    }
}

impl Widget for Spotlight {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() {
            return;
        }
        let deg = frame.buffer.degradation;
        if !deg.render_content() {
            return;
        }

        // First render the overlay (skip alpha dimming under NoStyling+)
        if deg.apply_styling() {
            self.render_overlay(frame, area);
        }

        // Then render the info panel
        self.render_panel(frame, area);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::grapheme_pool::GraphemePool;

    // ── Configuration tests ──────────────────────────────────────────────

    #[test]
    fn config_builder() {
        let config = SpotlightConfig::default()
            .target_padding(2)
            .panel_max_width(60)
            .show_hints(false);

        assert_eq!(config.target_padding, 2);
        assert_eq!(config.panel_max_width, 60);
        assert!(!config.show_hints);
    }

    // ── Spotlight construction ───────────────────────────────────────────

    #[test]
    fn spotlight_construction() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test Title")
            .content("Test content here")
            .progress("Step 1 of 3")
            .hints("Enter: Next | Esc: Skip");

        assert_eq!(spotlight.title, "Test Title");
        assert_eq!(spotlight.content, "Test content here");
        assert_eq!(spotlight.progress, Some("Step 1 of 3".into()));
        assert_eq!(spotlight.hints, Some("Enter: Next | Esc: Skip".into()));
    }

    // ── Panel positioning ────────────────────────────────────────────────

    #[test]
    fn panel_prefers_below() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test")
            .content("Content");

        let screen = Rect::new(0, 0, 80, 24);
        let (_, py, pos) = spotlight.panel_position(screen);

        assert_eq!(pos, PanelPosition::Below);
        assert!(py > 5 + 3, "Panel should be below target");
    }

    #[test]
    fn panel_uses_above_when_no_space_below() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 18, 20, 3)) // Near bottom
            .title("Test")
            .content("Content");

        let screen = Rect::new(0, 0, 80, 24);
        let (_, py, pos) = spotlight.panel_position(screen);

        assert_eq!(pos, PanelPosition::Above);
        assert!(py < 18, "Panel should be above target");
    }

    #[test]
    fn panel_forced_position() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test")
            .force_position(PanelPosition::Right);

        let screen = Rect::new(0, 0, 80, 24);
        let (_, _, pos) = spotlight.panel_position(screen);

        assert_eq!(pos, PanelPosition::Right);
    }

    // ── Text wrapping ────────────────────────────────────────────────────

    #[test]
    fn text_wrap_respects_width() {
        let spotlight = Spotlight::new();
        let lines = spotlight.wrap_text("This is a long line that should wrap", 15);

        for line in &lines {
            assert!(
                display_width(line.as_str()) <= 15,
                "Line too wide: {:?}",
                line
            );
        }
    }

    #[test]
    fn text_wrap_empty() {
        let spotlight = Spotlight::new();
        let lines = spotlight.wrap_text("", 20);
        assert!(lines.is_empty());
    }

    // ── Render tests ─────────────────────────────────────────────────────

    #[test]
    fn render_does_not_panic() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Welcome")
            .content("This is a test spotlight.");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);

        spotlight.render(Rect::new(0, 0, 80, 24), &mut frame);
    }

    #[test]
    fn render_empty_area() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);

        // Should not panic
        spotlight.render(Rect::new(0, 0, 0, 0), &mut frame);
    }

    #[test]
    fn render_no_target() {
        let spotlight = Spotlight::new().title("Centered").content("No target");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);

        // Should render centered panel
        spotlight.render(Rect::new(0, 0, 80, 24), &mut frame);
    }

    // ── Panel bounds ─────────────────────────────────────────────────────

    #[test]
    fn panel_bounds_for_hit_testing() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test")
            .content("Content");

        let screen = Rect::new(0, 0, 80, 24);
        let bounds = spotlight.panel_bounds(screen);

        assert!(bounds.width > 0);
        assert!(bounds.height > 0);
    }

    // ── Width utility tests ─────────────────────────────────────────────

    #[test]
    fn display_width_counts_tab_newline_and_return_as_one_cell() {
        assert_eq!(display_width("a\tb\nc"), 5);
        assert_eq!(display_width("\r"), 1);
    }

    #[test]
    fn display_width_pure_ascii() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width(""), 0);
        assert_eq!(display_width(" "), 1);
    }

    #[test]
    fn display_width_ascii_with_control() {
        assert_eq!(display_width("a\tb"), 3);
    }

    #[test]
    fn zero_width_codepoints_measure_nothing() {
        for c in [
            '\u{0300}', '\u{0301}', '\u{200B}', '\u{200D}', '\u{FE0F}', '\u{FEFF}', '\u{00AD}',
            '\u{0000}', '\u{001F}', '\u{007F}', '\u{009F}', '\u{202A}', '\u{202E}', '\u{2066}',
            '\u{2069}', '\u{200E}', '\u{200F}',
        ] {
            assert_eq!(grapheme_width(&c.to_string()), 0, "{c:?}");
        }
        assert_eq!(grapheme_width("a"), 1);
        assert_eq!(grapheme_width(" "), 1);
    }

    // ── Text wrapping edge cases ────────────────────────────────────────

    #[test]
    fn text_wrap_zero_width_returns_empty() {
        let spotlight = Spotlight::new();
        let lines = spotlight.wrap_text("some text", 0);
        assert!(lines.is_empty());
    }

    #[test]
    fn text_wrap_preserves_paragraphs() {
        let spotlight = Spotlight::new();
        let lines = spotlight.wrap_text("first\n\nsecond", 40);
        assert_eq!(lines.len(), 3);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "");
        assert_eq!(lines[2], "second");
    }

    #[test]
    fn text_wrap_single_word_per_line() {
        let spotlight = Spotlight::new();
        let lines = spotlight.wrap_text("a b c d", 1);
        // Each word gets its own line
        assert_eq!(lines.len(), 4);
    }

    // ── Panel size/position edge cases ──────────────────────────────────

    #[test]
    fn panel_size_with_progress() {
        let without = Spotlight::new().title("T").content("C");
        let with_progress = Spotlight::new().title("T").content("C").progress("1/3");
        let screen = Rect::new(0, 0, 80, 24);
        let (_, h1) = without.panel_size(screen);
        let (_, h2) = with_progress.panel_size(screen);
        assert_eq!(h2, h1 + 1, "progress adds one line of height");
    }

    #[test]
    fn panel_size_with_hints() {
        let without = Spotlight::new().title("T").content("C");
        let with_hints = Spotlight::new().title("T").content("C").hints("Esc: Close");
        let screen = Rect::new(0, 0, 80, 24);
        let (_, h1) = without.panel_size(screen);
        let (_, h2) = with_hints.panel_size(screen);
        assert_eq!(h2, h1 + 1, "hints add one line of height");
    }

    #[test]
    fn panel_position_falls_back_to_right() {
        // Target in the middle, fill top and bottom
        // Screen too short for below or above, but wide enough for right
        let spotlight = Spotlight::new()
            .target(Rect::new(5, 3, 10, 14)) // Tall target in short screen
            .title("T");
        let screen = Rect::new(0, 0, 80, 20);
        let (_, _, pos) = spotlight.panel_position(screen);
        // Either right or left depending on space
        assert!(
            pos == PanelPosition::Right || pos == PanelPosition::Left,
            "should fall back to side position, got {pos:?}"
        );
    }

    #[test]
    fn panel_position_no_target_centers() {
        let spotlight = Spotlight::new().title("Centered");
        let screen = Rect::new(0, 0, 80, 24);
        let (px, py, _) = spotlight.panel_position(screen);
        // Without target, default target is center of screen
        // Panel should be near center
        assert!(px < 60, "panel x should be reasonable, got {px}");
        assert!(py < 20, "panel y should be reasonable, got {py}");
    }

    #[test]
    fn panel_forced_left_position() {
        let spotlight = Spotlight::new()
            .target(Rect::new(40, 10, 20, 3))
            .title("Test")
            .force_position(PanelPosition::Left);
        let screen = Rect::new(0, 0, 80, 24);
        let (_, _, pos) = spotlight.panel_position(screen);
        assert_eq!(pos, PanelPosition::Left);
    }

    // --- Additional edge case tests (bd-pl0rv) ---

    #[test]
    fn config_overlay_color_builder() {
        let color = PackedRgba::rgba(255, 0, 0, 128);
        let config = SpotlightConfig::default().overlay_color(color);
        assert_eq!(config.overlay_color, color);
    }

    #[test]
    fn config_panel_bg_fg_builders() {
        let bg = PackedRgba::rgb(10, 20, 30);
        let fg = PackedRgba::rgb(200, 210, 220);
        let config = SpotlightConfig::default().panel_bg(bg).panel_fg(fg);
        assert_eq!(config.panel_bg, bg);
        assert_eq!(config.panel_fg, fg);
    }

    #[test]
    fn config_title_style_builder() {
        let style = Style::new().fg(PackedRgba::rgb(255, 0, 0));
        let config = SpotlightConfig::default().title_style(style);
        assert_eq!(config.title_style.fg, Some(PackedRgba::rgb(255, 0, 0)));
    }

    #[test]
    fn config_debug_clone() {
        let config = SpotlightConfig::default();
        let cloned = config.clone();
        assert_eq!(cloned.target_padding, config.target_padding);
        assert!(!format!("{:?}", config).is_empty());
    }

    #[test]
    fn spotlight_default_equals_new() {
        let a = Spotlight::default();
        let b = Spotlight::new();
        assert_eq!(a.title, b.title);
        assert_eq!(a.content, b.content);
        assert!(a.target.is_none());
        assert!(a.progress.is_none());
        assert!(a.hints.is_none());
        assert!(a.forced_position.is_none());
    }

    #[test]
    fn spotlight_debug_clone() {
        let spotlight = Spotlight::new().title("Test").content("Body");
        let cloned = spotlight.clone();
        assert_eq!(cloned.title, "Test");
        assert_eq!(cloned.content, "Body");
        assert!(!format!("{:?}", spotlight).is_empty());
    }

    #[test]
    fn spotlight_config_method() {
        let config = SpotlightConfig::default().panel_max_width(30);
        let spotlight = Spotlight::new().config(config);
        assert_eq!(spotlight.config.panel_max_width, 30);
    }

    #[test]
    fn panel_position_debug_clone_copy_eq() {
        let pos = PanelPosition::Above;
        let copied = pos;
        assert_eq!(pos, copied);
        assert_ne!(PanelPosition::Above, PanelPosition::Below);
        assert_ne!(PanelPosition::Left, PanelPosition::Right);
        assert!(!format!("{:?}", pos).is_empty());
    }

    #[test]
    fn padded_target_applies_padding() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 10, 20, 5))
            .config(SpotlightConfig::default().target_padding(3));
        let padded = spotlight.padded_target().unwrap();
        assert_eq!(padded.x, 7);
        assert_eq!(padded.y, 7);
        assert_eq!(padded.width, 26);
        assert_eq!(padded.height, 11);
    }

    #[test]
    fn padded_target_saturates_at_zero() {
        let spotlight = Spotlight::new()
            .target(Rect::new(0, 0, 10, 5))
            .config(SpotlightConfig::default().target_padding(5));
        let padded = spotlight.padded_target().unwrap();
        assert_eq!(padded.x, 0); // saturating_sub
        assert_eq!(padded.y, 0);
    }

    #[test]
    fn padded_target_none_when_no_target() {
        let spotlight = Spotlight::new();
        assert!(spotlight.padded_target().is_none());
    }

    #[test]
    fn panel_size_title_only_no_content() {
        let spotlight = Spotlight::new().title("Hello");
        let screen = Rect::new(0, 0, 80, 24);
        let (w, h) = spotlight.panel_size(screen);
        assert!(w > 0, "width should be positive");
        assert!(h > 0, "height should be positive");
    }

    #[test]
    fn panel_size_narrow_screen_clamps_width() {
        let spotlight = Spotlight::new()
            .title("A very long title that exceeds narrow screen")
            .content("And some content too");
        let narrow = Rect::new(0, 0, 10, 30);
        let (w, _) = spotlight.panel_size(narrow);
        assert!(w <= 10, "panel width should not exceed screen, got {}", w);
    }

    #[test]
    fn panel_size_hints_disabled_no_extra_height() {
        let config = SpotlightConfig::default().show_hints(false);
        let s1 = Spotlight::new()
            .title("T")
            .hints("Esc: Close")
            .config(config);
        let s2 = Spotlight::new().title("T"); // No hints at all
        let screen = Rect::new(0, 0, 80, 24);
        let (_, h1) = s1.panel_size(screen);
        let (_, h2) = s2.panel_size(screen);
        assert_eq!(h1, h2, "disabled hints should not add height");
    }

    #[test]
    fn grapheme_width_ascii() {
        assert_eq!(grapheme_width("a"), 1);
        assert_eq!(grapheme_width(" "), 1);
    }

    #[test]
    fn render_overlay_dims_cells_outside_target() {
        let spotlight = Spotlight::new()
            .target(Rect::new(5, 5, 3, 3))
            .config(SpotlightConfig::default().overlay_color(PackedRgba::rgba(0, 0, 0, 255)));

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 20, &mut pool);
        let area = Rect::new(0, 0, 20, 20);

        spotlight.render_overlay(&mut frame, area);

        // Cell outside target should have been dimmed
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.bg, PackedRgba::rgba(0, 0, 0, 255));

        // Cell inside target should NOT have been dimmed (still default)
        let cell_inside = frame.buffer.get(6, 6).unwrap();
        // Should differ from the overlay color since it was skipped
        // (original bg is likely default black/transparent)
        assert_ne!(
            cell_inside.bg,
            PackedRgba::rgba(0, 0, 0, 255),
            "cell inside target should not be overlaid with opaque overlay"
        );
    }

    #[test]
    fn render_with_all_components() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Title")
            .content("Content text here")
            .progress("2 of 5")
            .hints("Enter: Next | Esc: Skip");

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        spotlight.render(Rect::new(0, 0, 80, 24), &mut frame);
        // Should not panic; just verify it completes
    }

    #[test]
    fn render_forced_above() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 10, 20, 3))
            .title("Above")
            .force_position(PanelPosition::Above);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        spotlight.render(Rect::new(0, 0, 80, 24), &mut frame);
    }

    #[test]
    fn panel_bounds_matches_size() {
        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 20, 3))
            .title("Test")
            .content("Body");
        let screen = Rect::new(0, 0, 80, 24);
        let bounds = spotlight.panel_bounds(screen);
        let (w, h) = spotlight.panel_size(screen);
        assert_eq!(bounds.width, w);
        assert_eq!(bounds.height, h);
    }

    #[test]
    fn panel_position_clamped_to_screen() {
        // Force panel to a position that would go off-screen
        let spotlight = Spotlight::new()
            .target(Rect::new(0, 0, 5, 3))
            .title("Test Title Here")
            .force_position(PanelPosition::Above); // Would go negative

        let screen = Rect::new(0, 0, 80, 24);
        let (px, py, _) = spotlight.panel_position(screen);
        // panel_position returns u16 so non-negative is guaranteed;
        // verify panel stays within the screen bounds
        let (w, h) = spotlight.panel_size(screen);
        assert!(
            px + w <= screen.right(),
            "panel should not exceed screen right"
        );
        assert!(
            py + h <= screen.bottom(),
            "panel should not exceed screen bottom"
        );
    }

    #[test]
    fn spotlight_narrow_offset_clamp_and_dialog_a11y() {
        use ftui_a11y::node::A11yRole;
        use ftui_a11y::tree::A11yTreeBuilder;

        let spotlight = Spotlight::new()
            .target(Rect::new(12, 6, 4, 1))
            .title("Command Palette")
            .content("Press Ctrl+P to search actions.")
            .progress("Step 1 of 3");

        let offset_screen = Rect::new(10, 5, 16, 4);
        let (px, py, _) = spotlight.panel_position(offset_screen);
        assert!(px >= offset_screen.x);
        assert!(py >= offset_screen.y);

        // Target-less spotlight on an offset screen should also center relative to screen.x/y.
        let centered = Spotlight::new().title("Welcome").content("Hello");
        let (cx, cy, _) = centered.panel_position(Rect::new(20, 10, 40, 12));
        assert!((20..60).contains(&cx));
        assert!((10..22).contains(&cy));

        let mut pool = GraphemePool::new();
        let mut builder = A11yTreeBuilder::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        frame.set_a11y(&mut builder);
        spotlight.render(Rect::new(0, 0, 80, 24), &mut frame);
        frame.finish_a11y();
        let tree = builder.build();

        let dialog = tree
            .nodes()
            .find(|n| n.role == A11yRole::Dialog && n.name.as_deref() == Some("Command Palette"))
            .expect("Spotlight should emit Dialog node");
        let desc = dialog.description.as_deref().unwrap_or("");
        assert!(desc.contains("Press Ctrl+P") && desc.contains("Step 1 of 3"));
    }

    #[test]
    fn spotlight_respects_degradation_levels() {
        use ftui_render::budget::DegradationLevel;
        use ftui_render::cell::CellAttrs;

        let spotlight = Spotlight::new()
            .target(Rect::new(10, 5, 4, 1))
            .title("Tour")
            .content("Step body");
        let area = Rect::new(0, 0, 50, 16);
        let mut pool = GraphemePool::new();

        // NoStyling skips backdrop dimming and clears underlying attrs inside the panel.
        let mut nostyle = Frame::new(50, 16, &mut pool);
        let panel = spotlight.panel_bounds(area);
        if let Some(cell) = nostyle.buffer.get_mut(panel.x, panel.y) {
            cell.fg = PackedRgba::rgb(200, 10, 10);
            cell.bg = PackedRgba::rgb(10, 200, 10);
            cell.attrs = CellAttrs::new(ftui_render::cell::StyleFlags::REVERSE, 42);
        }
        let original_bg = nostyle.buffer.get(0, 0).unwrap().bg;
        nostyle.buffer.degradation = DegradationLevel::NoStyling;
        spotlight.render(area, &mut nostyle);
        assert_eq!(nostyle.buffer.get(0, 0).unwrap().bg, original_bg);
        let panel_cell = nostyle.buffer.get(panel.x, panel.y).unwrap();
        assert_eq!(panel_cell.attrs, CellAttrs::default());
        assert_ne!(panel_cell.fg, PackedRgba::rgb(200, 10, 10));
        assert_ne!(panel_cell.bg, PackedRgba::rgb(10, 200, 10));

        // Skeleton suppresses spotlight completely.
        let mut skel = Frame::new(50, 16, &mut pool);
        skel.buffer.degradation = DegradationLevel::Skeleton;
        spotlight.render(area, &mut skel);
        assert!(skel.buffer.get(panel.x, panel.y).unwrap().is_empty());
    }

    #[test]
    fn spotlight_respects_scissor_and_preserves_title_style_attrs() {
        use ftui_render::cell::StyleFlags;

        let config = SpotlightConfig::default()
            .overlay_color(PackedRgba::rgba(0, 0, 0, 255))
            .title_style(Style::new().fg(PackedRgba::rgb(255, 220, 0)).bold());
        let spotlight = Spotlight::new()
            .target(Rect::new(4, 2, 6, 2))
            .title("BoldTitle")
            .content("Body text")
            .config(config);

        let area = Rect::new(0, 0, 50, 18);
        let panel = spotlight.panel_bounds(area);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(50, 18, &mut pool);

        // Sentinel outside the scissor must not be touched by overlay or panel.
        let sentinel_bg = PackedRgba::rgb(12, 34, 56);
        let mut sentinel = Cell::from_char('Z');
        sentinel.bg = sentinel_bg;
        frame.buffer.set(0, 0, sentinel);

        // Restrict scissor strictly to the panel's title row + top border.
        let scissor = Rect::new(panel.x, panel.y, panel.width, 2);
        frame.buffer.push_scissor(scissor);
        spotlight.render(area, &mut frame);
        frame.buffer.pop_scissor();

        let after_sentinel = frame.buffer.get(0, 0).unwrap();
        assert_eq!(after_sentinel.content.as_char(), Some('Z'));
        assert_eq!(after_sentinel.bg, sentinel_bg);
        // Bottom border of panel outside scissor must remain empty.
        assert!(
            frame
                .buffer
                .get(panel.x, panel.bottom().saturating_sub(1))
                .unwrap()
                .is_empty()
        );

        // In-scissor title text must preserve BOLD flag from title_style.
        let title_y = panel.y + 1;
        let has_bold_title = (panel.x..panel.right()).any(|x| {
            let c = frame.buffer.get(x, title_y).unwrap();
            c.content.as_char() == Some('B') && c.attrs.has_flag(StyleFlags::BOLD)
        });
        assert!(has_bold_title, "title cell must preserve StyleFlags::BOLD");

        // Translucent panel_bg must NOT be double-composited behind text cells.
        let translucent_bg = PackedRgba::rgba(40, 50, 60, 128);
        let trans_spot = Spotlight::new()
            .target(Rect::new(4, 2, 6, 2))
            .title("Hi")
            .config(
                SpotlightConfig::default()
                    .panel_bg(translucent_bg)
                    .title_style(Style::new().fg(PackedRgba::rgb(255, 255, 255))),
            );
        let mut tframe = Frame::new(50, 18, &mut pool);
        trans_spot.render(area, &mut tframe);
        let tpanel = trans_spot.panel_bounds(area);
        let pad_bg = tframe.buffer.get(tpanel.x + 1, tpanel.y + 1).unwrap().bg;
        let glyph_bg = (tpanel.x..tpanel.right())
            .find_map(|x| {
                let c = tframe.buffer.get(x, tpanel.y + 1).unwrap();
                (c.content.as_char() == Some('H')).then_some(c.bg)
            })
            .expect("title glyph 'H' should render");
        assert_eq!(
            glyph_bg, pad_bg,
            "translucent panel_bg must not be double-composited behind text glyphs"
        );
    }
}
