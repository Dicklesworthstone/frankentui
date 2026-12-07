#![forbid(unsafe_code)]

//! Paginator widget.

use crate::{Widget, clear_text_row, draw_text_span};
use ftui_core::geometry::Rect;
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::display_width;

/// Display mode for the paginator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaginatorMode {
    /// Render as "Page X/Y".
    Page,
    /// Render as "X/Y".
    Compact,
    /// Render as dot indicators (e.g. "**.*").
    Dots,
}

/// A simple paginator widget for page indicators.
#[derive(Debug, Clone)]
pub struct Paginator<'a> {
    current_page: u64,
    total_pages: u64,
    mode: PaginatorMode,
    style: Style,
    active_symbol: &'a str,
    inactive_symbol: &'a str,
    hit_id: Option<HitId>,
}

impl<'a> Default for Paginator<'a> {
    fn default() -> Self {
        Self {
            current_page: 0,
            total_pages: 0,
            mode: PaginatorMode::Compact,
            style: Style::default(),
            active_symbol: "*",
            inactive_symbol: ".",
            hit_id: None,
        }
    }
}

impl<'a> Paginator<'a> {
    /// Create a new paginator with default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a paginator with the provided page counts.
    pub fn with_pages(current_page: u64, total_pages: u64) -> Self {
        Self::default()
            .current_page(current_page)
            .total_pages(total_pages)
    }

    /// Set the current page (1-based).
    #[must_use]
    pub fn current_page(mut self, current_page: u64) -> Self {
        self.current_page = current_page;
        self
    }

    /// Set the total pages.
    #[must_use]
    pub fn total_pages(mut self, total_pages: u64) -> Self {
        self.total_pages = total_pages;
        self
    }

    /// Set the display mode.
    #[must_use]
    pub fn mode(mut self, mode: PaginatorMode) -> Self {
        self.mode = mode;
        self
    }

    /// Set the overall style for the paginator text.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the symbols used for dot mode.
    #[must_use]
    pub fn dots_symbols(mut self, active: &'a str, inactive: &'a str) -> Self {
        self.active_symbol = active;
        self.inactive_symbol = inactive;
        self
    }

    /// Set a hit ID for mouse hit registration.
    ///
    /// In [`PaginatorMode::Dots`] (when dots fit), each dot registers a
    /// [`HitRegion::Button`] whose `data` is its 1-based page number (`1..=total`).
    /// In text modes, the rendered span registers [`HitRegion::Content`] with the
    /// current 1-based page number.
    #[must_use]
    pub fn hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    fn normalized_pages(&self) -> (u64, u64) {
        let total = self.total_pages;
        if total == 0 {
            return (0, 0);
        }
        let current = self.current_page.clamp(1, total);
        (current, total)
    }

    fn format_compact(&self) -> String {
        let (current, total) = self.normalized_pages();
        format!("{current}/{total}")
    }

    fn format_page(&self) -> String {
        let (current, total) = self.normalized_pages();
        format!("Page {current}/{total}")
    }

    fn format_dots_dir(&self, max_width: usize, rtl: bool) -> Option<String> {
        let (current, total) = self.normalized_pages();
        if total == 0 || max_width == 0 {
            return None;
        }

        let active_width = display_width(self.active_symbol);
        let inactive_width = display_width(self.inactive_symbol);
        let symbol_width = active_width.max(inactive_width);
        if symbol_width == 0 {
            return None;
        }

        let max_dots = max_width / symbol_width;
        if max_dots == 0 {
            return None;
        }

        let total_usize = total as usize;
        if total_usize > max_dots {
            return None;
        }

        let mut out = String::new();
        if rtl {
            for idx in (1..=total_usize).rev() {
                if idx as u64 == current {
                    out.push_str(self.active_symbol);
                } else {
                    out.push_str(self.inactive_symbol);
                }
            }
        } else {
            for idx in 1..=total_usize {
                if idx as u64 == current {
                    out.push_str(self.active_symbol);
                } else {
                    out.push_str(self.inactive_symbol);
                }
            }
        }

        if display_width(out.as_str()) > max_width {
            return None;
        }
        Some(out)
    }

    #[cfg(test)]
    fn format_for_width(&self, max_width: usize) -> String {
        self.format_for_width_dir(max_width, false)
    }

    fn format_for_width_dir(&self, max_width: usize, rtl: bool) -> String {
        if max_width == 0 {
            return String::new();
        }

        match self.mode {
            PaginatorMode::Page => self.format_page(),
            PaginatorMode::Compact => self.format_compact(),
            PaginatorMode::Dots => self
                .format_dots_dir(max_width, rtl)
                .unwrap_or_else(|| self.format_compact()),
        }
    }
}

impl Widget for Paginator<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        #[cfg(feature = "tracing")]
        let _span = tracing::debug_span!(
            "widget_render",
            widget = "Paginator",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        if area.is_empty() || area.height == 0 {
            return;
        }

        let deg = frame.buffer.degradation;
        // Paginator state is essential navigation context, so it still renders
        // plain text in Skeleton mode instead of disappearing entirely.

        let style = if deg.apply_styling() {
            self.style
        } else {
            Style::default()
        };

        clear_text_row(frame, area, style);

        let is_rtl = frame.text_direction.is_rtl();
        let rendered_dots = self.mode == PaginatorMode::Dots
            && self.format_dots_dir(area.width as usize, is_rtl).is_some();
        let text = self.format_for_width_dir(area.width as usize, is_rtl);
        if text.is_empty() {
            return;
        }

        let draw_x = if is_rtl {
            let text_w = display_width(text.as_str()).min(area.width as usize) as u16;
            area.right().saturating_sub(text_w)
        } else {
            area.x
        };
        let end_x = draw_text_span(frame, draw_x, area.y, &text, style, area.right());

        if let Some(id) = self.hit_id {
            let (current, total) = self.normalized_pages();
            if rendered_dots && total > 0 {
                let mut cx = draw_x;
                let register_dot = |frame: &mut Frame, cx: &mut u16, page: u64| {
                    let sym = if page == current {
                        self.active_symbol
                    } else {
                        self.inactive_symbol
                    };
                    let w = u16::try_from(display_width(sym)).unwrap_or(u16::MAX);
                    if w > 0 && *cx < area.right() {
                        let clamped_w = w.min(area.right().saturating_sub(*cx));
                        frame.register_hit(
                            Rect::new(*cx, area.y, clamped_w, 1),
                            id,
                            HitRegion::Button,
                            page,
                        );
                        *cx = cx.saturating_add(clamped_w);
                    }
                };
                if is_rtl {
                    for page in (1..=total).rev() {
                        register_dot(frame, &mut cx, page);
                    }
                } else {
                    for page in 1..=total {
                        register_dot(frame, &mut cx, page);
                    }
                }
            } else if end_x > draw_x {
                frame.register_hit(
                    Rect::new(draw_x, area.y, end_x.saturating_sub(draw_x), 1),
                    id,
                    HitRegion::Content,
                    current,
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
        true
    }
}

impl ftui_a11y::Accessible for Paginator<'_> {
    fn accessibility_nodes(&self, area: Rect) -> Vec<ftui_a11y::node::A11yNodeInfo> {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole, A11yState};

        if area.is_empty() {
            return Vec::new();
        }
        let (current, total) = self.normalized_pages();
        let state = A11yState {
            value_now: Some(current as f64),
            value_min: Some(if total > 0 { 1.0 } else { 0.0 }),
            value_max: Some(total as f64),
            value_text: Some(format!("Page {current} of {total}")),
            ..A11yState::default()
        };
        let node = A11yNodeInfo::new(
            A11yNodeInfo::stable_id_for(A11yRole::Label, area),
            A11yRole::Label,
            area,
        )
        .with_name("Paginator")
        .with_state(state);
        vec![node]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::budget::DegradationLevel;
    use ftui_render::cell::Cell;
    use ftui_render::grapheme_pool::GraphemePool;

    #[test]
    fn compact_zero_total() {
        let pager = Paginator::new().mode(PaginatorMode::Compact);
        assert_eq!(pager.format_for_width(10), "0/0");
    }

    #[test]
    fn page_clamps_current() {
        let pager = Paginator::with_pages(10, 3).mode(PaginatorMode::Page);
        assert_eq!(pager.format_for_width(20), "Page 3/3");
    }

    #[test]
    fn compact_clamps_zero_current() {
        let pager = Paginator::with_pages(0, 5).mode(PaginatorMode::Compact);
        assert_eq!(pager.format_for_width(10), "1/5");
    }

    #[test]
    fn dots_basic() {
        let pager = Paginator::with_pages(3, 5).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(10), "..*..");
    }

    #[test]
    fn dots_fallbacks_when_too_narrow() {
        let pager = Paginator::with_pages(5, 10).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(5), "5/10");
    }

    #[test]
    fn compact_one_page() {
        let pager = Paginator::with_pages(1, 1).mode(PaginatorMode::Compact);
        assert_eq!(pager.format_for_width(10), "1/1");
    }

    #[test]
    fn page_one_page() {
        let pager = Paginator::with_pages(1, 1).mode(PaginatorMode::Page);
        assert_eq!(pager.format_for_width(20), "Page 1/1");
    }

    #[test]
    fn dots_one_page() {
        let pager = Paginator::with_pages(1, 1).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(10), "*");
    }

    #[test]
    fn compact_large_counts() {
        let pager = Paginator::with_pages(999, 1000).mode(PaginatorMode::Compact);
        assert_eq!(pager.format_for_width(20), "999/1000");
    }

    #[test]
    fn page_large_counts() {
        let pager = Paginator::with_pages(42, 9999).mode(PaginatorMode::Page);
        assert_eq!(pager.format_for_width(30), "Page 42/9999");
    }

    #[test]
    fn zero_width_returns_empty() {
        let pager = Paginator::with_pages(1, 5).mode(PaginatorMode::Compact);
        assert_eq!(pager.format_for_width(0), "");
    }

    #[test]
    fn dots_zero_total() {
        let pager = Paginator::new().mode(PaginatorMode::Dots);
        // Falls back to compact: "0/0"
        assert_eq!(pager.format_for_width(10), "0/0");
    }

    #[test]
    fn page_zero_total() {
        let pager = Paginator::new().mode(PaginatorMode::Page);
        assert_eq!(pager.format_for_width(20), "Page 0/0");
    }

    #[test]
    fn dots_first_page() {
        let pager = Paginator::with_pages(1, 5).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(10), "*....");
    }

    #[test]
    fn dots_last_page() {
        let pager = Paginator::with_pages(5, 5).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(10), "....*");
    }

    #[test]
    fn dots_custom_symbols() {
        let pager = Paginator::with_pages(2, 4)
            .mode(PaginatorMode::Dots)
            .dots_symbols("●", "○");
        assert_eq!(pager.format_for_width(20), "○●○○");
    }

    #[test]
    fn builder_chain() {
        let pager = Paginator::new()
            .current_page(3)
            .total_pages(7)
            .mode(PaginatorMode::Compact)
            .style(Style::default());
        assert_eq!(pager.format_for_width(10), "3/7");
    }

    #[test]
    fn normalized_pages_clamps_high() {
        let pager = Paginator::with_pages(100, 5);
        let (cur, total) = pager.normalized_pages();
        assert_eq!(cur, 5);
        assert_eq!(total, 5);
    }

    #[test]
    fn normalized_pages_clamps_zero() {
        let pager = Paginator::with_pages(0, 5);
        let (cur, total) = pager.normalized_pages();
        assert_eq!(cur, 1);
        assert_eq!(total, 5);
    }

    #[test]
    fn normalized_pages_zero_total() {
        let pager = Paginator::new();
        let (cur, total) = pager.normalized_pages();
        assert_eq!(cur, 0);
        assert_eq!(total, 0);
    }

    #[test]
    fn render_on_empty_area() {
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 10, &mut pool);
        let pager = Paginator::with_pages(1, 5);
        pager.render(area, &mut frame);
        // No panic, nothing drawn
    }

    #[test]
    fn render_compact() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        let pager = Paginator::with_pages(2, 5).mode(PaginatorMode::Compact);
        pager.render(area, &mut frame);
        let mut text = String::new();
        for x in 0..10u16 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && let Some(ch) = cell.content.as_char()
            {
                text.push(ch);
            }
        }
        assert!(text.starts_with("2/5"), "got: {text}");
    }

    #[test]
    fn is_essential() {
        let pager = Paginator::new();
        assert!(pager.is_essential());
    }

    #[test]
    fn default_mode_is_compact() {
        let pager = Paginator::new();
        assert_eq!(pager.mode, PaginatorMode::Compact);
    }

    #[test]
    fn with_pages_constructor() {
        let pager = Paginator::with_pages(3, 10);
        assert_eq!(pager.current_page, 3);
        assert_eq!(pager.total_pages, 10);
    }

    #[test]
    fn render_page_mode() {
        let area = Rect::new(0, 0, 15, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 1, &mut pool);
        let pager = Paginator::with_pages(2, 5).mode(PaginatorMode::Page);
        pager.render(area, &mut frame);
        let mut text = String::new();
        for x in 0..15u16 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && let Some(ch) = cell.content.as_char()
            {
                text.push(ch);
            }
        }
        assert!(text.starts_with("Page 2/5"), "got: {text}");
    }

    #[test]
    fn render_dots_mode() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        let pager = Paginator::with_pages(3, 5).mode(PaginatorMode::Dots);
        pager.render(area, &mut frame);
        let mut text = String::new();
        for x in 0..10u16 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && let Some(ch) = cell.content.as_char()
            {
                text.push(ch);
            }
        }
        assert!(text.starts_with("..*.."), "got: {text}");
    }

    #[test]
    fn render_clears_stale_suffix_cells() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        frame.buffer.set_fast(5, 0, Cell::from_char('X'));
        let pager = Paginator::with_pages(2, 5).mode(PaginatorMode::Compact);

        pager.render(area, &mut frame);

        assert_eq!(frame.buffer.get(5, 0).unwrap().content.as_char(), Some(' '));
    }

    #[test]
    fn dots_middle_page() {
        let pager = Paginator::with_pages(3, 5).mode(PaginatorMode::Dots);
        assert_eq!(pager.format_for_width(10), "..*..");
    }

    #[test]
    fn dots_symbols_default_star_and_dot() {
        let pager = Paginator::new();
        assert_eq!(pager.active_symbol, "*");
        assert_eq!(pager.inactive_symbol, ".");
    }

    #[test]
    fn skeleton_renders_paginator_as_essential_text() {
        let area = Rect::new(0, 0, 12, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 1, &mut pool);
        frame.buffer.degradation = DegradationLevel::Skeleton;
        let pager = Paginator::with_pages(2, 5).mode(PaginatorMode::Compact);

        pager.render(area, &mut frame);

        let mut text = String::new();
        for x in 0..12u16 {
            if let Some(cell) = frame.buffer.get(x, 0)
                && let Some(ch) = cell.content.as_char()
            {
                text.push(ch);
            }
        }
        assert!(text.starts_with("2/5"), "got: {text}");
    }

    #[test]
    fn skeleton_shorter_paginator_clears_stale_suffix() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        let long = Paginator::with_pages(3, 9).mode(PaginatorMode::Page);
        let short = Paginator::new().mode(PaginatorMode::Compact);

        long.render(area, &mut frame);
        frame.buffer.degradation = DegradationLevel::Skeleton;
        short.render(area, &mut frame);

        assert_eq!(frame.buffer.get(0, 0).unwrap().content.as_char(), Some('0'));
        assert_eq!(frame.buffer.get(1, 0).unwrap().content.as_char(), Some('/'));
        assert_eq!(frame.buffer.get(2, 0).unwrap().content.as_char(), Some('0'));
        assert_eq!(frame.buffer.get(3, 0).unwrap().content.as_char(), Some(' '));
        assert_eq!(frame.buffer.get(4, 0).unwrap().content.as_char(), Some(' '));
    }

    #[test]
    fn rtl_paginator_right_aligns_and_reverses_dot_progression() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        frame.set_text_direction(ftui_render::frame::TextDirection::Rtl);

        // Page 1 of 5 in Dots mode should place '*' on the rightmost dot, right-aligned in the row.
        Paginator::with_pages(1, 5)
            .mode(PaginatorMode::Dots)
            .render(area, &mut frame);
        let row: String = (0..10)
            .map(|x| {
                frame
                    .buffer
                    .get(x, 0)
                    .and_then(|c| c.content.as_char())
                    .unwrap_or(' ')
            })
            .collect();
        assert_eq!(row, "     ....*");
    }

    #[test]
    fn paginator_registers_clickable_ltr_and_rtl_dot_hit_regions() {
        let id = HitId::new(88);
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();

        // LTR dots: pages 1..=5 sit at x = 0..5.
        let mut ltr = Frame::with_hit_grid(10, 1, &mut pool);
        Paginator::with_pages(2, 5)
            .mode(PaginatorMode::Dots)
            .hit_id(id)
            .render(area, &mut ltr);
        for page in 1..=5u64 {
            assert_eq!(
                ltr.hit_test((page - 1) as u16, 0),
                Some((id, HitRegion::Button, page))
            );
        }

        // RTL dots: right-aligned at x = 5..10 with page 5 on the left (x=5) and page 1 on the right (x=9).
        let mut rtl = Frame::with_hit_grid(10, 1, &mut pool);
        rtl.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        Paginator::with_pages(2, 5)
            .mode(PaginatorMode::Dots)
            .hit_id(id)
            .render(area, &mut rtl);
        assert_eq!(rtl.hit_test(5, 0), Some((id, HitRegion::Button, 5)));
        assert_eq!(rtl.hit_test(9, 0), Some((id, HitRegion::Button, 1)));

        // Compact text mode registers HitRegion::Content with current page.
        let mut compact = Frame::with_hit_grid(10, 1, &mut pool);
        Paginator::with_pages(3, 5)
            .mode(PaginatorMode::Compact)
            .hit_id(id)
            .render(area, &mut compact);
        assert_eq!(compact.hit_test(0, 0), Some((id, HitRegion::Content, 3)));
    }
}
