#![forbid(unsafe_code)]

//! Status line widget for agent harness UIs.
//!
//! Provides a horizontal status bar with left, center, and right regions
//! that can contain text, spinners, progress indicators, and key hints.
//!
//! # Example
//!
//! ```ignore
//! use ftui_widgets::status_line::{StatusLine, StatusItem};
//!
//! let status = StatusLine::new()
//!     .left(StatusItem::text("[INSERT]"))
//!     .center(StatusItem::text("file.rs"))
//!     .right(StatusItem::key_hint("^C", "Quit"))
//!     .right(StatusItem::text("Ln 42, Col 10"));
//! ```

use crate::{Widget, apply_style, draw_text_span};
use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
use ftui_core::geometry::Rect;
use ftui_render::cell::Cell;
use ftui_render::frame::{Frame, HitData, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::display_width;

/// Which logical section of a [`StatusLine`] owns a rendered item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusSection {
    /// Logical start section (visual left in LTR, visual right in RTL).
    Left,
    /// Centered section.
    Center,
    /// Logical end section (visual right in LTR, visual left in RTL).
    Right,
}

/// An item that can be displayed in the status line.
#[derive(Debug, Clone)]
pub enum StatusItem<'a> {
    /// Plain text.
    Text(&'a str),
    /// A spinner showing activity (references spinner state by index).
    Spinner(usize),
    /// A progress indicator showing current/total.
    Progress {
        /// Current progress value.
        current: u64,
        /// Total progress value.
        total: u64,
    },
    /// A key hint showing a key and its action.
    KeyHint {
        /// Key binding label.
        key: &'a str,
        /// Description of the action.
        action: &'a str,
    },
    /// A flexible spacer that expands to fill available space.
    Spacer,
}

impl<'a> StatusItem<'a> {
    /// Create a text item.
    pub const fn text(s: &'a str) -> Self {
        Self::Text(s)
    }

    /// Create a key hint item.
    pub const fn key_hint(key: &'a str, action: &'a str) -> Self {
        Self::KeyHint { key, action }
    }

    /// Create a progress item.
    pub const fn progress(current: u64, total: u64) -> Self {
        Self::Progress { current, total }
    }

    /// Create a spacer item.
    pub const fn spacer() -> Self {
        Self::Spacer
    }

    /// Calculate the display width of this item.
    fn width(&self) -> usize {
        match self {
            Self::Text(s) => display_width(s),
            Self::Spinner(_) => 1, // Single char spinner
            Self::Progress { current, total } => {
                // Format: "42/100" or "100%"
                let pct = current.saturating_mul(100).checked_div(*total).unwrap_or(0);
                format!("{pct}%").len()
            }
            Self::KeyHint { key, action } => {
                // Format: "^C Quit"
                display_width(key) + 1 + display_width(action)
            }
            Self::Spacer => 0, // Spacer has no fixed width
        }
    }

    /// Render this item to a string (using Unicode spinner glyphs).
    fn render_to_string(&self) -> String {
        self.render_to_string_with_unicode(true)
    }

    /// Render this item to a string, selecting ASCII spinner glyphs when `use_unicode` is false.
    fn render_to_string_with_unicode(&self, use_unicode: bool) -> String {
        match self {
            Self::Text(s) => (*s).to_string(),
            Self::Spinner(idx) => {
                const UNICODE_FRAMES: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
                const ASCII_FRAMES: &[char] = &['|', '/', '-', '\\'];
                let frames = if use_unicode {
                    UNICODE_FRAMES
                } else {
                    ASCII_FRAMES
                };
                frames[*idx % frames.len()].to_string()
            }
            Self::Progress { current, total } => {
                let pct = current.saturating_mul(100).checked_div(*total).unwrap_or(0);
                format!("{pct}%")
            }
            Self::KeyHint { key, action } => {
                format!("{key} {action}")
            }
            Self::Spacer => String::new(),
        }
    }
}

/// A status line widget with left, center, and right regions.
#[derive(Debug, Clone, Default)]
pub struct StatusLine<'a> {
    left: Vec<StatusItem<'a>>,
    center: Vec<StatusItem<'a>>,
    right: Vec<StatusItem<'a>>,
    style: Style,
    separator: &'a str,
    hit_id: Option<HitId>,
}

impl<'a> StatusLine<'a> {
    /// Create a new empty status line.
    pub fn new() -> Self {
        Self {
            left: Vec::new(),
            center: Vec::new(),
            right: Vec::new(),
            style: Style::default(),
            separator: " ",
            hit_id: None,
        }
    }

    /// Set a hit ID for per-segment mouse hit registration.
    ///
    /// Each non-spacer item registers a `HitRegion::Content` span whose `data`
    /// is its flat logical index across `(left, center, right)` in order.
    #[must_use]
    pub fn hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    /// Decode a hit-test result produced by [`Frame::hit_test`] into the
    /// logical `(section, index)` of the hit item.
    ///
    /// Returns `None` if this status line has no [`hit_id`](Self::hit_id), the
    /// hit belongs to another widget or region, the index is out of range, or
    /// the indexed item is a [`StatusItem::Spacer`].
    #[must_use]
    pub fn decode_hit(
        &self,
        hit: Option<(HitId, HitRegion, HitData)>,
    ) -> Option<(StatusSection, usize)> {
        let expected_id = self.hit_id?;
        let (id, region, data) = hit?;
        if id != expected_id || region != HitRegion::Content {
            return None;
        }
        let flat_idx = usize::try_from(data).ok()?;
        if flat_idx < self.left.len() {
            return (!matches!(self.left[flat_idx], StatusItem::Spacer))
                .then_some((StatusSection::Left, flat_idx));
        }
        let center_idx = flat_idx - self.left.len();
        if center_idx < self.center.len() {
            return (!matches!(self.center[center_idx], StatusItem::Spacer))
                .then_some((StatusSection::Center, center_idx));
        }
        let right_idx = center_idx - self.center.len();
        if right_idx < self.right.len() {
            return (!matches!(self.right[right_idx], StatusItem::Spacer))
                .then_some((StatusSection::Right, right_idx));
        }
        None
    }

    /// Handle a mouse event paired with its [`Frame::hit_test`] result.
    ///
    /// Returns `Some((section, index))` when a primary (left) button press
    /// lands on a non-spacer item of this status line.
    #[must_use]
    pub fn handle_mouse(
        &self,
        event: &MouseEvent,
        hit: Option<(HitId, HitRegion, HitData)>,
    ) -> Option<(StatusSection, usize)> {
        if matches!(event.kind, MouseEventKind::Down(MouseButton::Left)) {
            self.decode_hit(hit)
        } else {
            None
        }
    }

    /// Add an item to the left region.
    #[must_use]
    pub fn left(mut self, item: StatusItem<'a>) -> Self {
        self.left.push(item);
        self
    }

    /// Add an item to the center region.
    #[must_use]
    pub fn center(mut self, item: StatusItem<'a>) -> Self {
        self.center.push(item);
        self
    }

    /// Add an item to the right region.
    #[must_use]
    pub fn right(mut self, item: StatusItem<'a>) -> Self {
        self.right.push(item);
        self
    }

    /// Set the overall style for the status line.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the separator between items (default: " ").
    #[must_use]
    pub fn separator(mut self, separator: &'a str) -> Self {
        self.separator = separator;
        self
    }

    /// Calculate total fixed width (non-spacers, with separators between non-spacers).
    fn items_fixed_width(&self, items: &[StatusItem]) -> usize {
        let sep_width = display_width(self.separator);
        let mut width = 0usize;
        let mut prev_item = false;

        for item in items {
            if matches!(item, StatusItem::Spacer) {
                prev_item = false;
                continue;
            }

            if prev_item {
                width += sep_width;
            }
            width += item.width();
            prev_item = true;
        }

        width
    }

    /// Count flexible spacers in an item list.
    fn spacer_count(&self, items: &[StatusItem]) -> usize {
        items
            .iter()
            .filter(|item| matches!(item, StatusItem::Spacer))
            .count()
    }

    /// Render a list of items starting at x position.
    #[allow(clippy::too_many_arguments)]
    fn render_items(
        &self,
        frame: &mut Frame,
        items: &[StatusItem],
        mut x: u16,
        y: u16,
        max_x: u16,
        style: Style,
        rtl: bool,
        use_unicode: bool,
        base_hit_index: usize,
    ) -> u16 {
        let available = max_x.saturating_sub(x) as usize;
        let fixed_width = self.items_fixed_width(items);
        let spacers = self.spacer_count(items);
        let extra = available.saturating_sub(fixed_width);
        let per_spacer = extra.checked_div(spacers).unwrap_or(0);
        let mut remainder = extra.checked_rem(spacers).unwrap_or(0);
        let mut prev_item = false;

        // When an RTL slot overflows its available span, lay out items in logical
        // order from the RTL start edge (visual right) leftward so logical-first
        // items keep priority and only trailing items truncate — mirroring LTR.
        if rtl && fixed_width > available {
            let mut cursor_right = max_x;
            for (idx, item) in items.iter().enumerate() {
                if cursor_right <= x {
                    break;
                }
                if matches!(item, StatusItem::Spacer) {
                    prev_item = false;
                    continue;
                }
                if prev_item && !self.separator.is_empty() {
                    let sep_w = display_width(self.separator).min(usize::from(u16::MAX)) as u16;
                    let avail = cursor_right.saturating_sub(x);
                    let sep_x = cursor_right.saturating_sub(sep_w).max(x);
                    draw_text_span(frame, sep_x, y, self.separator, style, cursor_right);
                    cursor_right = sep_x;
                    if sep_w >= avail || cursor_right <= x {
                        break;
                    }
                }
                let text = item.render_to_string_with_unicode(use_unicode);
                let text_w = display_width(&text).min(usize::from(u16::MAX)) as u16;
                let avail = cursor_right.saturating_sub(x);
                let item_x = cursor_right.saturating_sub(text_w).max(x);
                let end_x = draw_text_span(frame, item_x, y, &text, style, cursor_right);
                if let Some(id) = self.hit_id
                    && end_x > item_x
                {
                    frame.register_hit(
                        Rect::new(item_x, y, end_x.saturating_sub(item_x), 1),
                        id,
                        HitRegion::Content,
                        (base_hit_index + idx) as u64,
                    );
                }
                cursor_right = item_x;
                prev_item = true;
                if text_w >= avail {
                    break;
                }
            }
            return max_x;
        }

        let len = items.len();
        for step in 0..len {
            let logical_idx = if rtl { len - 1 - step } else { step };
            let item = &items[logical_idx];
            if x >= max_x {
                break;
            }

            if matches!(item, StatusItem::Spacer) {
                let mut space = per_spacer;
                if remainder > 0 {
                    space += 1;
                    remainder -= 1;
                }
                let advance = (space as u16).min(max_x.saturating_sub(x));
                x = x.saturating_add(advance);
                prev_item = false;
                continue;
            }

            // Add separator between non-spacer items
            if prev_item && !self.separator.is_empty() {
                x = draw_text_span(frame, x, y, self.separator, style, max_x);
                if x >= max_x {
                    break;
                }
            }

            let text = item.render_to_string_with_unicode(use_unicode);
            let start_x = x;
            x = draw_text_span(frame, x, y, &text, style, max_x);
            if let Some(id) = self.hit_id
                && x > start_x
            {
                frame.register_hit(
                    Rect::new(start_x, y, x.saturating_sub(start_x), 1),
                    id,
                    HitRegion::Content,
                    (base_hit_index + logical_idx) as u64,
                );
            }
            prev_item = true;
        }

        x
    }
}

impl Widget for StatusLine<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        #[cfg(feature = "tracing")]
        let _span = tracing::debug_span!(
            "widget_render",
            widget = "StatusLine",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        if area.is_empty()
            || area.height < 1
            || frame.buffer.degradation == ftui_render::budget::DegradationLevel::SkipFrame
        {
            return;
        }

        let deg = frame.buffer.degradation;

        let style = if deg.apply_styling() {
            self.style
        } else {
            Style::default()
        };

        // Fill the background
        for x in area.x..area.right() {
            let mut cell = Cell::from_char(' ');
            apply_style(&mut cell, style);
            frame.buffer.set_fast(x, area.y, cell);
        }

        let rtl = frame.text_direction.is_rtl();
        let use_unicode = deg.use_unicode_borders();
        let center_base = self.left.len();
        let right_base = self.left.len() + self.center.len();
        let width = area.width as usize;
        let left_width = self.items_fixed_width(&self.left);
        let center_width = self.items_fixed_width(&self.center);
        let right_width = self.items_fixed_width(&self.right);
        let center_spacers = self.spacer_count(&self.center);
        let available_center = width.saturating_sub(left_width).saturating_sub(right_width);
        let center_target_width = if center_width > 0 && center_spacers > 0 {
            available_center.max(center_width)
        } else {
            center_width
        };

        if rtl {
            let right_width_u16 = u16::try_from(right_width).unwrap_or(u16::MAX);
            let left_width_u16 = u16::try_from(left_width).unwrap_or(u16::MAX);
            let end_max = area.x.saturating_add(right_width_u16).min(area.right());
            let start_anchor = area.right().saturating_sub(left_width_u16).max(end_max);
            let center_x = if center_width > 0 || center_spacers > 0 {
                let center_start = right_width
                    .saturating_add(available_center.saturating_sub(center_target_width) / 2);
                area.x
                    .saturating_add(u16::try_from(center_start).unwrap_or(u16::MAX))
            } else {
                area.x
            };
            let center_can_render = (center_width > 0 || center_spacers > 0)
                && usize::from(center_x).saturating_add(center_target_width)
                    <= usize::from(start_anchor);
            let center_end = center_x
                .saturating_add(u16::try_from(center_target_width).unwrap_or(u16::MAX))
                .min(start_anchor);
            let start_min = if self.spacer_count(&self.left) > 0 {
                if center_can_render {
                    center_end
                } else {
                    end_max
                }
            } else {
                start_anchor
            };

            // Visual left: logical end (`self.right`), keeping narrow-width priority.
            if !self.right.is_empty() {
                self.render_items(
                    frame,
                    &self.right,
                    area.x,
                    area.y,
                    end_max,
                    style,
                    true,
                    use_unicode,
                    right_base,
                );
            }

            // Center region (if it fits).
            if center_can_render {
                self.render_items(
                    frame,
                    &self.center,
                    center_x,
                    area.y,
                    start_anchor,
                    style,
                    true,
                    use_unicode,
                    center_base,
                );
            }

            // Visual right: logical start (`self.left`), expanding spacers leftward when present.
            if !self.left.is_empty() {
                self.render_items(
                    frame,
                    &self.left,
                    start_min,
                    area.y,
                    area.right(),
                    style,
                    true,
                    use_unicode,
                    0,
                );
            }
        } else {
            let left_x = area.x;
            let right_width_u16 = u16::try_from(right_width).unwrap_or(u16::MAX);
            let right_x = area.right().saturating_sub(right_width_u16).max(area.x);
            let center_x = if center_width > 0 || center_spacers > 0 {
                // Center the center items in the available space
                let center_start = left_width
                    .saturating_add(available_center.saturating_sub(center_target_width) / 2);
                area.x
                    .saturating_add(u16::try_from(center_start).unwrap_or(u16::MAX))
            } else {
                area.x
            };

            let center_can_render = (center_width > 0 || center_spacers > 0)
                && usize::from(center_x).saturating_add(center_target_width)
                    <= usize::from(right_x);
            let left_max_x = if center_can_render { center_x } else { right_x };

            // Render left items
            if !self.left.is_empty() {
                self.render_items(
                    frame,
                    &self.left,
                    left_x,
                    area.y,
                    left_max_x,
                    style,
                    false,
                    use_unicode,
                    0,
                );
            }

            // Render center items (if they fit)
            if center_can_render {
                self.render_items(
                    frame,
                    &self.center,
                    center_x,
                    area.y,
                    right_x,
                    style,
                    false,
                    use_unicode,
                    center_base,
                );
            }

            // Render right items
            if !self.right.is_empty() {
                self.render_items(
                    frame,
                    &self.right,
                    right_x,
                    area.y,
                    area.right(),
                    style,
                    false,
                    use_unicode,
                    right_base,
                );
            }
        }

        if frame.a11y_enabled() {
            let row = Rect::new(area.x, area.y, area.width, 1);
            let bounds = row.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let mut nodes = ftui_a11y::Accessible::accessibility_nodes(self, row);
                for node in &mut nodes {
                    node.bounds = bounds;
                }
                frame.push_a11y_nodes(nodes);
            }
        }
    }

    fn is_essential(&self) -> bool {
        true // Status line should always render
    }
}

impl StatusLine<'_> {
    fn accessible_summary(&self) -> String {
        let mut sections = Vec::with_capacity(3);
        for items in [&self.left, &self.center, &self.right] {
            let mut parts = Vec::new();
            for item in items {
                match item {
                    StatusItem::Spacer | StatusItem::Spinner(_) => {}
                    _ => {
                        let rendered = item.render_to_string();
                        let trimmed = rendered.trim();
                        if !trimmed.is_empty() {
                            parts.push(trimmed.to_string());
                        }
                    }
                }
            }
            if !parts.is_empty() {
                sections.push(parts.join(self.separator));
            }
        }
        let joined = sections.join(" | ");
        let mut chars = joined.chars();
        let truncated: String = chars.by_ref().take(300).collect();
        if chars.next().is_some() {
            format!("{truncated}...")
        } else {
            truncated
        }
    }
}

impl ftui_a11y::Accessible for StatusLine<'_> {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole};

        if area.is_empty() {
            return Vec::new();
        }
        let mut node = A11yNodeInfo::new(
            A11yNodeInfo::stable_id_for(A11yRole::Toolbar, area),
            A11yRole::Toolbar,
            area,
        )
        .with_name("Status line");
        let summary = self.accessible_summary();
        if !summary.is_empty() {
            node = node.with_description(summary);
        }
        vec![node]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::budget::DegradationLevel;
    use ftui_render::buffer::Buffer;
    use ftui_render::cell::PackedRgba;
    use ftui_render::grapheme_pool::GraphemePool;

    fn row_string(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| {
                buf.get(x, y)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect::<String>()
            .trim_end()
            .to_string()
    }

    fn row_full(buf: &Buffer, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| {
                buf.get(x, y)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect()
    }

    #[test]
    fn empty_status_line() {
        let status = StatusLine::new();
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        // Should just be spaces
        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.is_empty() || s.chars().all(|c| c == ' '));
    }

    #[test]
    fn left_only() {
        let status = StatusLine::new().left(StatusItem::text("[INSERT]"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.starts_with("[INSERT]"), "Got: '{s}'");
    }

    #[test]
    fn right_only() {
        let status = StatusLine::new().right(StatusItem::text("Ln 42"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.ends_with("Ln 42"), "Got: '{s}'");
    }

    #[test]
    fn center_only() {
        let status = StatusLine::new().center(StatusItem::text("file.rs"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.contains("file.rs"), "Got: '{s}'");
        // Should be roughly centered
        let pos = s.find("file.rs").unwrap();
        assert!(pos > 2 && pos < 15, "Not centered, pos={pos}, got: '{s}'");
    }

    #[test]
    fn all_three_regions() {
        let status = StatusLine::new()
            .left(StatusItem::text("L"))
            .center(StatusItem::text("C"))
            .right(StatusItem::text("R"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.starts_with("L"), "Got: '{s}'");
        assert!(s.ends_with("R"), "Got: '{s}'");
        assert!(s.contains("C"), "Got: '{s}'");
    }

    #[test]
    fn key_hint() {
        let status = StatusLine::new().left(StatusItem::key_hint("^C", "Quit"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.contains("^C Quit"), "Got: '{s}'");
    }

    #[test]
    fn progress() {
        let status = StatusLine::new().left(StatusItem::progress(50, 100));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.contains("50%"), "Got: '{s}'");
    }

    #[test]
    fn multiple_items_left() {
        let status = StatusLine::new()
            .left(StatusItem::text("A"))
            .left(StatusItem::text("B"))
            .left(StatusItem::text("C"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.starts_with("A B C"), "Got: '{s}'");
    }

    #[test]
    fn custom_separator() {
        let status = StatusLine::new()
            .separator(" | ")
            .left(StatusItem::text("A"))
            .left(StatusItem::text("B"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.contains("A | B"), "Got: '{s}'");
    }

    #[test]
    fn spacer_expands_and_skips_separators() {
        let status = StatusLine::new()
            .separator(" | ")
            .left(StatusItem::text("L"))
            .left(StatusItem::spacer())
            .left(StatusItem::text("R"));
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        status.render(area, &mut frame);

        let row = row_full(&frame.buffer, 0, 10);
        let chars: Vec<char> = row.chars().collect();
        assert_eq!(chars[0], 'L');
        assert_eq!(chars[9], 'R');
        assert!(
            !row.contains('|'),
            "Spacer should skip separators, got: '{row}'"
        );
    }

    #[test]
    fn style_applied() {
        let fg = PackedRgba::rgb(255, 0, 0);
        let status = StatusLine::new()
            .style(Style::new().fg(fg))
            .left(StatusItem::text("X"));
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        status.render(area, &mut frame);

        assert_eq!(frame.buffer.get(0, 0).unwrap().fg, fg);
    }

    #[test]
    fn is_essential() {
        let status = StatusLine::new();
        assert!(status.is_essential());
    }

    #[test]
    fn zero_area_no_panic() {
        let status = StatusLine::new().left(StatusItem::text("Test"));
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        status.render(area, &mut frame);
        // Should not panic
    }

    #[test]
    fn spinner_renders_braille_char() {
        let status = StatusLine::new().left(StatusItem::Spinner(0));
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        status.render(area, &mut frame);

        let c = frame
            .buffer
            .get(0, 0)
            .and_then(|c| c.content.as_char())
            .unwrap();
        assert_eq!(c, '⠋');
    }

    #[test]
    fn spinner_cycles_through_frames() {
        // Frame index wraps modulo 10
        let item0 = StatusItem::Spinner(0);
        let item10 = StatusItem::Spinner(10);
        assert_eq!(item0.render_to_string(), item10.render_to_string());

        let item1 = StatusItem::Spinner(1);
        assert_ne!(item0.render_to_string(), item1.render_to_string());
    }

    #[test]
    fn spinner_width_is_one() {
        let item = StatusItem::Spinner(5);
        assert_eq!(item.width(), 1);
    }

    #[test]
    fn progress_zero_total_shows_zero_percent() {
        let item = StatusItem::progress(50, 0);
        assert_eq!(item.render_to_string(), "0%");
    }

    #[test]
    fn spacer_width_is_zero() {
        assert_eq!(StatusItem::spacer().width(), 0);
    }

    #[test]
    fn spacer_render_to_string_is_empty() {
        assert_eq!(StatusItem::spacer().render_to_string(), "");
    }

    #[test]
    fn status_line_default_is_empty() {
        let status = StatusLine::default();
        assert!(status.left.is_empty());
        assert!(status.center.is_empty());
        assert!(status.right.is_empty());
        assert_eq!(status.separator, "");
    }

    #[test]
    fn multiple_items_right() {
        let status = StatusLine::new()
            .right(StatusItem::text("X"))
            .right(StatusItem::text("Y"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        status.render(area, &mut frame);

        let s = row_string(&frame.buffer, 0, 20);
        assert!(s.contains("X Y"), "Got: '{s}'");
    }

    #[test]
    fn key_hint_width() {
        let item = StatusItem::key_hint("^C", "Quit");
        // "^C" = 2 + " " = 1 + "Quit" = 4 = 7
        assert_eq!(item.width(), 7);
    }

    #[test]
    fn progress_full_hundred_percent() {
        let item = StatusItem::progress(100, 100);
        assert_eq!(item.render_to_string(), "100%");
    }

    #[test]
    fn truncation_when_too_narrow() {
        let status = StatusLine::new()
            .left(StatusItem::text("VERYLONGTEXT"))
            .right(StatusItem::text("R"));
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        status.render(area, &mut frame);

        // Should render what fits without panicking
        let s = row_string(&frame.buffer, 0, 10);
        assert!(!s.is_empty(), "Got empty string");
    }

    #[test]
    fn status_line_renders_under_skeleton_as_essential_text() {
        let status = StatusLine::new()
            .left(StatusItem::text("READY"))
            .right(StatusItem::text("Ln 1"));
        let area = Rect::new(0, 0, 16, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(16, 1, &mut pool);
        frame.buffer.degradation = DegradationLevel::Skeleton;

        status.render(area, &mut frame);

        let row = row_full(&frame.buffer, 0, 16);
        assert!(row.contains("READY"), "Got: '{row}'");
        assert!(row.contains("Ln 1"), "Got: '{row}'");
    }

    #[test]
    fn skeleton_empty_status_line_clears_stale_row() {
        let populated = StatusLine::new().left(StatusItem::text("BUSY"));
        let empty = StatusLine::new();
        let area = Rect::new(0, 0, 12, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 1, &mut pool);

        populated.render(area, &mut frame);
        frame.buffer.degradation = DegradationLevel::Skeleton;
        empty.render(area, &mut frame);

        assert_eq!(row_full(&frame.buffer, 0, 12), " ".repeat(12));
    }

    #[test]
    fn render_handles_oversized_center_width_without_overflow() {
        let huge = "A".repeat(usize::from(u16::MAX) + 1);
        let status = StatusLine::new()
            .left(StatusItem::text("L"))
            .center(StatusItem::text(&huge))
            .right(StatusItem::text("R"));
        let area = Rect::new(0, 0, 12, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 1, &mut pool);

        status.render(area, &mut frame);

        // Center must not wrap its u16 width to 0 and overwrite left/right items.
        let row = row_full(&frame.buffer, 0, 12);
        assert!(row.starts_with('L'), "Got: '{row}'");
        assert!(row.ends_with('R'), "Got: '{row}'");
        assert!(
            !row.contains('A'),
            "Oversized center should be skipped: '{row}'"
        );
    }

    #[test]
    fn status_line_rtl_swaps_start_and_end_regions() {
        let status = StatusLine::new()
            .left(StatusItem::text("START"))
            .right(StatusItem::text("END"));
        let area = Rect::new(0, 0, 20, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 1, &mut pool);
        frame.text_direction = ftui_render::frame::TextDirection::Rtl;

        status.render(area, &mut frame);
        let row = row_full(&frame.buffer, 0, 20);
        assert!(
            row.starts_with("END") && row.ends_with("START"),
            "RTL StatusLine must anchor left items on right and right items on left: '{row}'"
        );

        // Intra-slot order reverses so logical first item sits at RTL start (right edge).
        let multi = StatusLine::new()
            .left(StatusItem::text("A"))
            .left(StatusItem::text("B"));
        let mut frame2 = Frame::new(10, 1, &mut pool);
        frame2.text_direction = ftui_render::frame::TextDirection::Rtl;
        multi.render(Rect::new(0, 0, 10, 1), &mut frame2);
        assert_eq!(row_full(&frame2.buffer, 0, 10), "       B A");

        // Spacer in `left` expands across available span in RTL just like LTR.
        let spaced = StatusLine::new()
            .left(StatusItem::text("L"))
            .left(StatusItem::spacer())
            .left(StatusItem::text("R"));
        let mut frame3 = Frame::new(10, 1, &mut pool);
        frame3.text_direction = ftui_render::frame::TextDirection::Rtl;
        spaced.render(Rect::new(0, 0, 10, 1), &mut frame3);
        assert_eq!(row_full(&frame3.buffer, 0, 10), "R        L");

        // Under narrow width, `right` keeps priority at visual left while `left` truncates.
        let narrow = StatusLine::new()
            .left(StatusItem::text("VERYLONGTEXT"))
            .right(StatusItem::text("R"));
        let mut frame4 = Frame::new(10, 1, &mut pool);
        frame4.text_direction = ftui_render::frame::TextDirection::Rtl;
        narrow.render(Rect::new(0, 0, 10, 1), &mut frame4);
        assert_eq!(row_full(&frame4.buffer, 0, 10), "RVERYLONGT");

        // Multi-item RTL overflow keeps logical-first items intact at the RTL start edge.
        let multi_overflow = StatusLine::new()
            .left(StatusItem::text("FIRST"))
            .left(StatusItem::text("SECOND"))
            .right(StatusItem::text("R"));
        let mut frame5 = Frame::new(10, 1, &mut pool);
        frame5.text_direction = ftui_render::frame::TextDirection::Rtl;
        multi_overflow.render(Rect::new(0, 0, 10, 1), &mut frame5);
        assert_eq!(row_full(&frame5.buffer, 0, 10), "RSEC FIRST");

        // Center with a spacer that overflows available space must be skipped, not truncated.
        let wide_center = StatusLine::new()
            .left(StatusItem::text("LEFT"))
            .center(StatusItem::text("CENTER_A"))
            .center(StatusItem::spacer())
            .center(StatusItem::text("CENTER_B"))
            .right(StatusItem::text("RIGHT"));
        let mut frame6 = Frame::new(14, 1, &mut pool);
        wide_center.render(Rect::new(0, 0, 14, 1), &mut frame6);
        let row6 = row_full(&frame6.buffer, 0, 14);
        assert!(
            !row6.contains("CENTER"),
            "Overflowing center with spacer must be skipped: '{row6}'"
        );
    }

    #[test]
    fn status_line_registers_per_segment_hits_and_ascii_spinner_fallback() {
        use ftui_render::budget::DegradationLevel;

        let id = HitId::new(77);
        let status = StatusLine::new()
            .left(StatusItem::text("MODE"))
            .left(StatusItem::Spinner(0))
            .center(StatusItem::text("MID"))
            .right(StatusItem::text("END"))
            .hit_id(id);
        let area = Rect::new(0, 0, 24, 1);
        let mut pool = GraphemePool::new();

        // LTR per-segment hit registration and handle_mouse decoding.
        let left_click = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 0, 0);
        let right_click = MouseEvent::new(MouseEventKind::Down(MouseButton::Right), 0, 0);
        let mut frame = Frame::with_hit_grid(24, 1, &mut pool);
        status.render(area, &mut frame);
        let ltr_left0 = frame.hit_test(0, 0);
        let ltr_left1 = frame.hit_test(5, 0);
        let ltr_right0 = frame.hit_test(23, 0);
        assert_eq!(ltr_left0, Some((id, HitRegion::Content, 0))); // MODE
        assert_eq!(ltr_left1, Some((id, HitRegion::Content, 1))); // Spinner
        assert_eq!(ltr_right0, Some((id, HitRegion::Content, 3))); // END
        assert_eq!(
            status.handle_mouse(&left_click, ltr_left0),
            Some((StatusSection::Left, 0))
        );
        assert_eq!(
            status.handle_mouse(&left_click, ltr_left1),
            Some((StatusSection::Left, 1))
        );
        assert_eq!(
            status.handle_mouse(&left_click, ltr_right0),
            Some((StatusSection::Right, 0))
        );
        assert_eq!(status.handle_mouse(&right_click, ltr_left0), None);

        // RTL mirrors segments while keeping logical hit indices intact.
        let mut rtl = Frame::with_hit_grid(24, 1, &mut pool);
        rtl.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        status.render(area, &mut rtl);
        let rtl_vis_left = rtl.hit_test(0, 0);
        let rtl_vis_right = rtl.hit_test(23, 0);
        assert_eq!(rtl_vis_left, Some((id, HitRegion::Content, 3))); // END on visual left
        assert_eq!(rtl_vis_right, Some((id, HitRegion::Content, 0))); // MODE on visual right
        assert_eq!(
            status.handle_mouse(&left_click, rtl_vis_left),
            Some((StatusSection::Right, 0))
        );
        assert_eq!(
            status.handle_mouse(&left_click, rtl_vis_right),
            Some((StatusSection::Left, 0))
        );

        // SimpleBorders (ASCII degradation) swaps Braille spinner for ASCII '|'.
        let mut ascii_frame = Frame::new(24, 1, &mut pool);
        ascii_frame.buffer.degradation = DegradationLevel::SimpleBorders;
        status.render(area, &mut ascii_frame);
        assert_eq!(
            ascii_frame.buffer.get(5, 0).unwrap().content.as_char(),
            Some('|')
        );

        assert_eq!(
            status.decode_hit(Some((HitId::new(999), HitRegion::Content, 0))),
            None
        );

        let with_spacer = StatusLine::new()
            .left(StatusItem::text("A"))
            .left(StatusItem::spacer())
            .left(StatusItem::text("B"))
            .center(StatusItem::text("C"))
            .hit_id(id);
        assert_eq!(
            with_spacer.decode_hit(Some((id, HitRegion::Content, 1))),
            None
        );
        assert_eq!(
            with_spacer.decode_hit(Some((id, HitRegion::Content, 2))),
            Some((StatusSection::Left, 2))
        );
        assert_eq!(
            with_spacer.decode_hit(Some((id, HitRegion::Content, 3))),
            Some((StatusSection::Center, 0))
        );
    }
}
