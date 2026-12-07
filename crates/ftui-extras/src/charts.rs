#![forbid(unsafe_code)]

//! Chart widgets for data visualization.
//!
//! Provides [`Sparkline`], [`BarChart`], and [`LineChart`] widgets for
//! rendering data in the terminal. Feature-gated behind `charts`.
//!
//! # Example
//!
//! ```ignore
//! use ftui_extras::charts::Sparkline;
//!
//! let data = [1.0, 4.0, 2.0, 8.0, 5.0, 7.0, 3.0, 6.0];
//! let sparkline = Sparkline::new(&data);
//! sparkline.render(area, &mut buf);
//! ```

use ftui_a11y::node::{A11yNodeInfo, A11yRole};
use ftui_core::geometry::Rect;
// Measure as the buffer draws. A private copy of these, made before VS16 and
// CJK ambiguous-width handling reached ftui-core, sized a VS16 emoji 2 cells
// against the renderer's 1, and `…` 1 cell against 2 in CJK mode.
use ftui_core::text_width::{display_width, grapheme_width};
use ftui_render::cell::{Cell, CellContent, PackedRgba};
use ftui_render::frame::Frame;
use ftui_style::Style;
use ftui_widgets::Widget;
use unicode_segmentation::UnicodeSegmentation;

use crate::canvas::{Mode, Painter};

// ===== Helpers =====

/// Bar characters for sparkline/vertical-bar rendering (9 levels: empty through full).
const BAR_CHARS: [char; 9] = [' ', '▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

/// ASCII fallback bar characters for `DegradationLevel::SimpleBorders` and below.
const ASCII_BAR_CHARS: [char; 9] = [' ', '.', '_', '-', '=', '+', '*', '#', '@'];

/// Linearly interpolate between two colors.
fn lerp_color(a: PackedRgba, b: PackedRgba, t: f64) -> PackedRgba {
    let t = if t.is_nan() { 0.0 } else { t.clamp(0.0, 1.0) } as f32;
    let inv = 1.0 - t;
    let r = (a.r() as f32 * inv + b.r() as f32 * t).round() as u8;
    let g = (a.g() as f32 * inv + b.g() as f32 * t).round() as u8;
    let bv = (a.b() as f32 * inv + b.b() as f32 * t).round() as u8;
    let av = (a.a() as f32 * inv + b.a() as f32 * t).round() as u8;
    PackedRgba::rgba(r, g, bv, av)
}

/// Heatmap gradient for normalized values (0.0 to 1.0).
///
/// Cold → Hot: Navy → Blue → Teal → Green → Gold → Orange → Red → Hot Pink.
pub fn heatmap_gradient(value: f64) -> PackedRgba {
    const STOPS: [(f64, PackedRgba); 8] = [
        (0.000, PackedRgba::rgb(30, 30, 80)),    // Navy
        (0.143, PackedRgba::rgb(50, 50, 180)),   // Blue
        (0.286, PackedRgba::rgb(50, 150, 150)),  // Teal
        (0.429, PackedRgba::rgb(80, 180, 80)),   // Green
        (0.571, PackedRgba::rgb(220, 180, 50)),  // Gold
        (0.714, PackedRgba::rgb(255, 140, 50)),  // Orange
        (0.857, PackedRgba::rgb(255, 80, 80)),   // Red
        (1.000, PackedRgba::rgb(255, 100, 180)), // Hot Pink
    ];

    let clamped = if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    };
    for window in STOPS.windows(2) {
        let (t0, c0) = window[0];
        let (t1, c1) = window[1];
        if clamped <= t1 {
            let t = if t1 > t0 {
                (clamped - t0) / (t1 - t0)
            } else {
                0.0
            };
            return lerp_color(c0, c1, t);
        }
    }

    STOPS[STOPS.len() - 1].1
}

/// Apply a Style's fg/bg to a Cell.
fn style_cell(cell: &mut Cell, style: Style) {
    if let Some(fg) = style.fg {
        cell.fg = fg;
    }
    if let Some(bg) = style.bg {
        cell.bg = bg;
    }
}

// ===== Sparkline =====

/// Compact single-line data visualization using block characters (`▁▂▃▄▅▆▇█`).
///
/// Each data value maps to one terminal column. Values are auto-scaled to
/// the data range unless explicit bounds are provided. An optional color
/// gradient interpolates between two colors based on normalized value.
#[derive(Debug, Clone)]
pub struct Sparkline<'a> {
    data: &'a [f64],
    style: Style,
    max: Option<f64>,
    min: Option<f64>,
    low_color: Option<PackedRgba>,
    high_color: Option<PackedRgba>,
}

impl<'a> Sparkline<'a> {
    pub fn new(data: &'a [f64]) -> Self {
        Self {
            data,
            style: Style::new(),
            max: None,
            min: None,
            low_color: None,
            high_color: None,
        }
    }

    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set explicit maximum value (otherwise auto-computed from data).
    #[must_use]
    pub fn max(mut self, max: f64) -> Self {
        self.max = Some(max);
        self
    }

    /// Set explicit minimum value (otherwise auto-computed from data).
    #[must_use]
    pub fn min(mut self, min: f64) -> Self {
        self.min = Some(min);
        self
    }

    /// Set a color gradient from low values to high values.
    #[must_use]
    pub fn gradient(mut self, low: PackedRgba, high: PackedRgba) -> Self {
        self.low_color = Some(low);
        self.high_color = Some(high);
        self
    }

    fn compute_bounds(&self) -> Option<(f64, f64)> {
        let mut data_min = f64::INFINITY;
        let mut data_max = f64::NEG_INFINITY;
        for &v in self.data {
            if v.is_finite() {
                data_min = data_min.min(v);
                data_max = data_max.max(v);
            }
        }
        let min = self.min.filter(|v| v.is_finite()).unwrap_or(data_min);
        let max = self.max.filter(|v| v.is_finite()).unwrap_or(data_max);
        if min.is_finite() && max.is_finite() {
            Some((min, max))
        } else {
            None
        }
    }
}

impl Widget for Sparkline<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() || self.data.is_empty() {
            return;
        }

        let deg = frame.buffer.degradation;
        if !deg.render_content() {
            return;
        }
        let apply_styling = deg.apply_styling();
        let bar_chars = if deg.use_unicode_borders() {
            &BAR_CHARS
        } else {
            &ASCII_BAR_CHARS
        };

        let Some((min, max)) = self.compute_bounds() else {
            return;
        };
        let range = max - min;

        // Render on the last row of the area.
        let y = area.bottom().saturating_sub(1);
        let width = area.width as usize;

        for (i, &value) in self.data.iter().enumerate().take(width) {
            if !value.is_finite() {
                continue;
            }
            let x = area.x.saturating_add(i as u16);

            let normalized = if range > 0.0 {
                let v = (value - min) / range;
                if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) }
            } else {
                1.0 // all values equal: full bar
            };

            // Map to bar character (0 = space, 8 = full block).
            let bar_idx = (normalized * 8.0).round().min(8.0) as usize;
            let ch = bar_chars[bar_idx];
            if ch == ' ' {
                continue;
            }

            let mut cell = Cell::from_char(ch);
            if apply_styling {
                style_cell(&mut cell, self.style);
                if let (Some(low), Some(high)) = (self.low_color, self.high_color) {
                    cell.fg = lerp_color(low, high, normalized);
                }
            }

            frame.buffer.set_fast(x, y, cell);
        }

        if frame.a11y_enabled() {
            let row = Rect::new(area.x, y, area.width, 1);
            let bounds = row.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let mut finite_count = 0usize;
                let mut data_min = f64::INFINITY;
                let mut data_max = f64::NEG_INFINITY;
                let mut latest = None;
                for &v in self.data {
                    if v.is_finite() {
                        finite_count += 1;
                        if v < data_min {
                            data_min = v;
                        }
                        if v > data_max {
                            data_max = v;
                        }
                        latest = Some(v);
                    }
                }
                let desc = if let Some(last) = latest {
                    format!(
                        "{finite_count} samples, min {data_min:.2}, max {data_max:.2}, latest {last:.2}"
                    )
                } else {
                    format!("{} samples", self.data.len())
                };
                frame.push_a11y(
                    A11yNodeInfo::new(
                        A11yNodeInfo::stable_id_for(A11yRole::Label, row),
                        A11yRole::Label,
                        bounds,
                    )
                    .with_name("Sparkline")
                    .with_description(desc),
                );
            }
        }
    }
}

// ===== BarChart =====

/// Bar orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BarDirection {
    #[default]
    Vertical,
    Horizontal,
}

/// Bar grouping mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BarMode {
    #[default]
    Grouped,
    Stacked,
}

/// A group of bars sharing a label.
#[derive(Debug, Clone)]
pub struct BarGroup<'a> {
    pub label: &'a str,
    pub values: Vec<f64>,
}

impl<'a> BarGroup<'a> {
    pub fn new(label: &'a str, values: Vec<f64>) -> Self {
        Self { label, values }
    }
}

/// Bar chart widget with grouped/stacked modes and horizontal/vertical orientation.
#[derive(Debug, Clone)]
pub struct BarChart<'a> {
    groups: Vec<BarGroup<'a>>,
    direction: BarDirection,
    mode: BarMode,
    bar_width: u16,
    bar_gap: u16,
    group_gap: u16,
    colors: Vec<PackedRgba>,
    style: Style,
    max: Option<f64>,
}

impl<'a> BarChart<'a> {
    pub fn new(groups: Vec<BarGroup<'a>>) -> Self {
        Self {
            groups,
            direction: BarDirection::default(),
            mode: BarMode::default(),
            bar_width: 1,
            bar_gap: 0,
            group_gap: 1,
            colors: vec![
                PackedRgba::rgb(0, 150, 255),
                PackedRgba::rgb(255, 100, 0),
                PackedRgba::rgb(0, 200, 100),
                PackedRgba::rgb(200, 50, 200),
            ],
            style: Style::new(),
            max: None,
        }
    }

    #[must_use]
    pub fn direction(mut self, direction: BarDirection) -> Self {
        self.direction = direction;
        self
    }

    #[must_use]
    pub fn mode(mut self, mode: BarMode) -> Self {
        self.mode = mode;
        self
    }

    #[must_use]
    pub fn bar_width(mut self, width: u16) -> Self {
        self.bar_width = width.max(1);
        self
    }

    #[must_use]
    pub fn bar_gap(mut self, gap: u16) -> Self {
        self.bar_gap = gap;
        self
    }

    #[must_use]
    pub fn group_gap(mut self, gap: u16) -> Self {
        self.group_gap = gap;
        self
    }

    #[must_use]
    pub fn colors(mut self, colors: Vec<PackedRgba>) -> Self {
        self.colors = colors;
        self
    }

    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    #[must_use]
    pub fn max(mut self, max: f64) -> Self {
        self.max = Some(max);
        self
    }

    fn compute_max(&self) -> f64 {
        if let Some(m) = self.max {
            return m;
        }
        match self.mode {
            BarMode::Grouped => self
                .groups
                .iter()
                .flat_map(|g| g.values.iter())
                .copied()
                .filter(|v| v.is_finite() && *v > 0.0)
                .fold(0.0_f64, f64::max),
            BarMode::Stacked => self
                .groups
                .iter()
                .map(|g| {
                    g.values
                        .iter()
                        .copied()
                        .filter(|v| v.is_finite() && *v > 0.0)
                        .sum::<f64>()
                })
                .filter(|v| v.is_finite())
                .fold(0.0_f64, f64::max),
        }
    }

    fn get_color(&self, series_idx: usize) -> PackedRgba {
        if self.colors.is_empty() {
            PackedRgba::WHITE
        } else {
            self.colors[series_idx % self.colors.len()]
        }
    }
}

impl Widget for BarChart<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() || self.groups.is_empty() {
            return;
        }
        if !frame.buffer.degradation.render_content() {
            return;
        }

        let max_val = self.compute_max();
        if !max_val.is_finite() || max_val <= 0.0 {
            return;
        }

        let rendered = match self.direction {
            BarDirection::Vertical => self.render_vertical(area, frame, max_val),
            BarDirection::Horizontal => self.render_horizontal(area, frame, max_val),
        };

        if rendered && frame.a11y_enabled() {
            let bounds = area.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let labels: Vec<&str> = self
                    .groups
                    .iter()
                    .map(|g| g.label)
                    .filter(|l| !l.is_empty())
                    .take(6)
                    .collect();
                let groups_desc = if labels.is_empty() {
                    format!("{} groups", self.groups.len())
                } else {
                    format!("{} groups ({})", self.groups.len(), labels.join(", "))
                };
                let desc = if max_val.is_finite() {
                    format!("{groups_desc}, max {max_val:.2}")
                } else {
                    groups_desc
                };
                frame.push_a11y(
                    A11yNodeInfo::new(
                        A11yNodeInfo::stable_id_for(A11yRole::Group, area),
                        A11yRole::Group,
                        bounds,
                    )
                    .with_name("Bar chart")
                    .with_description(desc),
                );
            }
        }
    }
}

impl BarChart<'_> {
    fn render_vertical(&self, area: Rect, frame: &mut Frame, max_val: f64) -> bool {
        // Reserve 1 row at bottom for labels.
        let chart_height = area.height.saturating_sub(1) as f64;
        if chart_height <= 0.0 {
            return false;
        }

        let deg = frame.buffer.degradation;
        let apply_styling = deg.apply_styling();
        let unicode = deg.use_unicode_borders();
        let full_char = if unicode { '█' } else { '#' };
        let bar_chars = if unicode {
            &BAR_CHARS
        } else {
            &ASCII_BAR_CHARS
        };
        let label_y = area.bottom().saturating_sub(1);
        // Cursors saturate: bars summing past u16::MAX overflowed, a debug
        // panic, and in release wrapped back to draw over the first bars. A
        // saturated cursor lies past `area.right()`, so later bars clip.
        let mut x_cursor = area.x;

        for (gi, group) in self.groups.iter().enumerate() {
            if gi > 0 {
                x_cursor = x_cursor.saturating_add(self.group_gap);
            }
            let group_start_x = x_cursor;

            match self.mode {
                BarMode::Grouped => {
                    // Baseline y: bottom row of the chart area (above label row).
                    let base_y = area.bottom().saturating_sub(2);
                    let max_rows = base_y.saturating_sub(area.y).saturating_add(1);
                    for (si, &raw_val) in group.values.iter().enumerate() {
                        if si > 0 {
                            x_cursor = x_cursor.saturating_add(self.bar_gap);
                        }
                        let val = if raw_val.is_finite() && raw_val > 0.0 {
                            raw_val
                        } else {
                            0.0
                        };
                        let h = ((val / max_val) * chart_height).clamp(0.0, chart_height);
                        let mut full = (h.floor() as u16).min(max_rows);
                        let mut frac_idx = ((h - h.floor()) * 8.0).round() as usize;
                        if frac_idx >= 8 {
                            full = full.saturating_add(1).min(max_rows);
                            frac_idx = 0;
                        }
                        let color = self.get_color(si);

                        // Full rows from bottom up.
                        for row in 0..full {
                            let Some(y) = base_y.checked_sub(row) else {
                                break;
                            };
                            if y < area.y {
                                break;
                            }
                            for dx in 0..self.bar_width {
                                let x = x_cursor.saturating_add(dx);
                                if x < area.right() {
                                    let mut cell = Cell::from_char(full_char);
                                    if apply_styling {
                                        cell.fg = color;
                                    }
                                    frame.buffer.set_fast(x, y, cell);
                                }
                            }
                        }

                        // Fractional top row.
                        if frac_idx > 0
                            && let Some(y) = base_y.checked_sub(full)
                            && y >= area.y
                        {
                            let ch = bar_chars[frac_idx];
                            for dx in 0..self.bar_width {
                                let x = x_cursor.saturating_add(dx);
                                if x < area.right() {
                                    let mut cell = Cell::from_char(ch);
                                    if apply_styling {
                                        cell.fg = color;
                                    }
                                    frame.buffer.set_fast(x, y, cell);
                                }
                            }
                        }

                        x_cursor = x_cursor.saturating_add(self.bar_width);
                    }
                }
                BarMode::Stacked => {
                    // Baseline y: bottom row of the chart area (above label row).
                    let base_y = area.bottom().saturating_sub(2);
                    // Use cumulative heights to avoid fractional gaps.
                    let mut cumulative = 0.0_f64;
                    for (si, &raw_val) in group.values.iter().enumerate() {
                        let val = if raw_val.is_finite() && raw_val > 0.0 {
                            raw_val
                        } else {
                            0.0
                        };
                        let prev_rows = ((cumulative / max_val) * chart_height)
                            .clamp(0.0, chart_height)
                            .round() as u16;
                        cumulative += val;
                        let curr_rows = ((cumulative / max_val) * chart_height)
                            .clamp(0.0, chart_height)
                            .round() as u16;
                        let segment = curr_rows.saturating_sub(prev_rows);
                        let color = self.get_color(si);

                        for row in 0..segment {
                            let Some(y) = base_y
                                .checked_sub(prev_rows)
                                .and_then(|top| top.checked_sub(row))
                            else {
                                break;
                            };
                            if y < area.y {
                                break;
                            }
                            for dx in 0..self.bar_width {
                                let x = x_cursor.saturating_add(dx);
                                if x < area.right() {
                                    let mut cell = Cell::from_char(full_char);
                                    if apply_styling {
                                        cell.fg = color;
                                    }
                                    frame.buffer.set_fast(x, y, cell);
                                }
                            }
                        }
                    }
                    x_cursor = x_cursor.saturating_add(self.bar_width);
                }
            }

            // Group label (truncated to bar group width).
            let group_width = x_cursor.saturating_sub(group_start_x);
            let label_width = u16::try_from(display_width(group.label)).unwrap_or(u16::MAX);
            let render_width = label_width.min(group_width);
            let start_x =
                group_start_x.saturating_add(group_width.saturating_sub(render_width) / 2);
            if label_y < area.bottom() {
                let mut x_off = 0_u16;
                for grapheme in group.label.graphemes(true) {
                    let gw = grapheme_width(grapheme) as u16;
                    if gw == 0 {
                        continue;
                    }
                    if x_off.saturating_add(gw) > render_width {
                        break;
                    }
                    let label_x = start_x.saturating_add(x_off);
                    if label_x.saturating_add(gw) > area.right() {
                        break;
                    }
                    let content = if gw > 1 || grapheme.chars().count() > 1 {
                        let id = frame.intern_with_width(grapheme, gw as u8);
                        CellContent::from_grapheme(id)
                    } else if let Some(c) = grapheme.chars().next() {
                        CellContent::from_char(c)
                    } else {
                        CellContent::EMPTY
                    };

                    if !content.is_empty() {
                        let mut cell = Cell::new(content);
                        if apply_styling {
                            style_cell(&mut cell, self.style);
                        }
                        frame.buffer.set_fast(label_x, label_y, cell);
                    }
                    x_off += gw;
                }
            }
        }
        true
    }

    fn render_horizontal(&self, area: Rect, frame: &mut Frame, max_val: f64) -> bool {
        // Reserve columns at left for labels based on longest label.
        let label_width = self
            .groups
            .iter()
            .map(|g| {
                g.label.graphemes(true).fold(0u16, |acc, grapheme| {
                    acc.saturating_add(u16::try_from(grapheme_width(grapheme)).unwrap_or(u16::MAX))
                })
            })
            .max()
            .unwrap_or(0)
            .min(area.width / 3) // Cap labels to 1/3 of area width
            .saturating_add(1); // 1 col gap between label and bars
        let chart_width = area.width.saturating_sub(label_width) as f64;
        if chart_width <= 0.0 {
            return false;
        }

        let deg = frame.buffer.degradation;
        let apply_styling = deg.apply_styling();
        let full_char = if deg.use_unicode_borders() {
            '█'
        } else {
            '#'
        };
        // Saturating, as in the vertical layout above.
        let mut y_cursor = area.y;

        for (gi, group) in self.groups.iter().enumerate() {
            if gi > 0 {
                y_cursor = y_cursor.saturating_add(self.group_gap);
            }
            let group_start_y = y_cursor;

            match self.mode {
                BarMode::Grouped => {
                    let max_cols = chart_width as u16;
                    for (si, &raw_val) in group.values.iter().enumerate() {
                        if si > 0 {
                            y_cursor = y_cursor.saturating_add(self.bar_gap);
                        }
                        let val = if raw_val.is_finite() && raw_val > 0.0 {
                            raw_val
                        } else {
                            0.0
                        };
                        let bar_len = if val == 0.0 || max_cols == 0 {
                            0
                        } else {
                            let bar_len_f = ((val / max_val) * chart_width).clamp(0.0, chart_width);
                            (bar_len_f.round() as u16).max(1).min(max_cols) // min 1 char for positive
                        };
                        let color = self.get_color(si);

                        for dy in 0..self.bar_width {
                            let y = y_cursor.saturating_add(dy);
                            if y >= area.bottom() {
                                break;
                            }
                            for dx in 0..bar_len {
                                let x = area.x.saturating_add(label_width).saturating_add(dx);
                                if x < area.right() {
                                    let mut cell = Cell::from_char(full_char);
                                    if apply_styling {
                                        cell.fg = color;
                                    }
                                    frame.buffer.set_fast(x, y, cell);
                                }
                            }
                        }

                        y_cursor = y_cursor.saturating_add(self.bar_width);
                    }
                }
                BarMode::Stacked => {
                    let mut cumulative = 0.0_f64;
                    for (si, &raw_val) in group.values.iter().enumerate() {
                        let val = if raw_val.is_finite() && raw_val > 0.0 {
                            raw_val
                        } else {
                            0.0
                        };
                        let prev_cols = ((cumulative / max_val) * chart_width)
                            .clamp(0.0, chart_width)
                            .round() as u16;
                        cumulative += val;
                        let curr_cols = ((cumulative / max_val) * chart_width)
                            .clamp(0.0, chart_width)
                            .round() as u16;
                        let bar_len = curr_cols.saturating_sub(prev_cols);
                        let color = self.get_color(si);

                        for dy in 0..self.bar_width {
                            let y = y_cursor.saturating_add(dy);
                            if y >= area.bottom() {
                                break;
                            }
                            for dx in 0..bar_len {
                                let x = area
                                    .x
                                    .saturating_add(label_width)
                                    .saturating_add(prev_cols)
                                    .saturating_add(dx);
                                if x < area.right() {
                                    let mut cell = Cell::from_char(full_char);
                                    if apply_styling {
                                        cell.fg = color;
                                    }
                                    frame.buffer.set_fast(x, y, cell);
                                }
                            }
                        }
                    }
                    y_cursor = y_cursor.saturating_add(self.bar_width);
                }
            }

            // Group label at left edge — render full label text.
            {
                // The group's first row. Recomputing it from the group's
                // height overflowed that multiplication for large groups.
                let ly = group_start_y;
                if ly < area.bottom() {
                    let mut x_off = 0_u16;
                    for grapheme in group.label.graphemes(true) {
                        let gw = grapheme_width(grapheme) as u16;
                        if gw == 0 {
                            continue;
                        }
                        if x_off + gw >= label_width {
                            break;
                        }
                        let content = if gw > 1 || grapheme.chars().count() > 1 {
                            let id = frame.intern_with_width(grapheme, gw as u8);
                            CellContent::from_grapheme(id)
                        } else if let Some(c) = grapheme.chars().next() {
                            CellContent::from_char(c)
                        } else {
                            CellContent::EMPTY
                        };
                        if !content.is_empty() {
                            let mut cell = Cell::new(content);
                            if apply_styling {
                                style_cell(&mut cell, self.style);
                            }
                            frame
                                .buffer
                                .set_fast(area.x.saturating_add(x_off), ly, cell);
                        }
                        x_off += gw;
                    }
                }
            }
        }
        true
    }
}

// ===== LineChart =====

/// A data series for the line chart.
#[derive(Debug, Clone)]
pub struct Series<'a> {
    pub name: &'a str,
    pub data: &'a [(f64, f64)],
    pub color: PackedRgba,
    pub show_markers: bool,
}

impl<'a> Series<'a> {
    pub fn new(name: &'a str, data: &'a [(f64, f64)], color: PackedRgba) -> Self {
        Self {
            name,
            data,
            color,
            show_markers: false,
        }
    }

    #[must_use]
    pub fn markers(mut self, show: bool) -> Self {
        self.show_markers = show;
        self
    }
}

/// Line chart with multi-series support, axis rendering, and legend.
///
/// Uses [`Canvas`](crate::canvas::Canvas) internally with Braille mode for
/// sub-cell line resolution.
#[derive(Debug, Clone)]
pub struct LineChart<'a> {
    series: Vec<Series<'a>>,
    x_bounds: Option<(f64, f64)>,
    y_bounds: Option<(f64, f64)>,
    style: Style,
    x_labels: Vec<&'a str>,
    y_labels: Vec<&'a str>,
    show_legend: bool,
}

impl<'a> LineChart<'a> {
    pub fn new(series: Vec<Series<'a>>) -> Self {
        Self {
            series,
            x_bounds: None,
            y_bounds: None,
            style: Style::new(),
            x_labels: Vec::new(),
            y_labels: Vec::new(),
            show_legend: false,
        }
    }

    #[must_use]
    pub fn x_bounds(mut self, min: f64, max: f64) -> Self {
        self.x_bounds = Some((min, max));
        self
    }

    #[must_use]
    pub fn y_bounds(mut self, min: f64, max: f64) -> Self {
        self.y_bounds = Some((min, max));
        self
    }

    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    #[must_use]
    pub fn x_labels(mut self, labels: Vec<&'a str>) -> Self {
        self.x_labels = labels;
        self
    }

    #[must_use]
    pub fn y_labels(mut self, labels: Vec<&'a str>) -> Self {
        self.y_labels = labels;
        self
    }

    #[must_use]
    pub fn legend(mut self, show: bool) -> Self {
        self.show_legend = show;
        self
    }

    fn auto_bounds(&self) -> ((f64, f64), (f64, f64)) {
        let mut x_min = f64::INFINITY;
        let mut x_max = f64::NEG_INFINITY;
        let mut y_min = f64::INFINITY;
        let mut y_max = f64::NEG_INFINITY;

        for series in &self.series {
            for &(x, y) in series.data {
                if !x.is_finite() || !y.is_finite() {
                    continue;
                }
                x_min = x_min.min(x);
                x_max = x_max.max(x);
                y_min = y_min.min(y);
                y_max = y_max.max(y);
            }
        }

        let default_x = if x_min.is_finite() && x_max.is_finite() {
            (x_min, x_max)
        } else {
            (0.0, 1.0)
        };
        let default_y = if y_min.is_finite() && y_max.is_finite() {
            (y_min, y_max)
        } else {
            (0.0, 1.0)
        };

        (
            self.x_bounds.unwrap_or(default_x),
            self.y_bounds.unwrap_or(default_y),
        )
    }
}

impl Widget for LineChart<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() || self.series.is_empty() {
            return;
        }
        let deg = frame.buffer.degradation;
        if !deg.render_content() {
            return;
        }
        let apply_styling = deg.apply_styling();
        let unicode = deg.use_unicode_borders();

        // Reserve space for axes.
        let y_axis_width: u16 = if self.y_labels.is_empty() {
            1
        } else {
            u16::try_from(
                self.y_labels
                    .iter()
                    .map(|l| display_width(l))
                    .max()
                    .unwrap_or(0),
            )
            .unwrap_or(u16::MAX)
            .saturating_add(1)
        };
        let x_axis_height: u16 = if self.x_labels.is_empty() { 1 } else { 2 };

        let chart_area = Rect::new(
            area.x.saturating_add(y_axis_width),
            area.y,
            area.width.saturating_sub(y_axis_width),
            area.height.saturating_sub(x_axis_height),
        );

        if chart_area.width < 2 || chart_area.height < 2 {
            return;
        }

        let ((mut x_min, mut x_max), (mut y_min, mut y_max)) = self.auto_bounds();

        if !(x_min.is_finite() && x_max.is_finite()) {
            x_min = 0.0;
            x_max = 1.0;
        }
        if !(y_min.is_finite() && y_max.is_finite()) {
            y_min = 0.0;
            y_max = 1.0;
        }
        if (x_max - x_min).abs() < f64::EPSILON {
            x_min -= 1.0;
            x_max += 1.0;
        }
        if (y_max - y_min).abs() < f64::EPSILON {
            y_min -= 1.0;
            y_max += 1.0;
        }

        let x_range = x_max - x_min;
        let y_range = y_max - y_min;

        // Draw data using Canvas/Painter with Braille mode.
        let mut painter = Painter::for_area(chart_area, Mode::Braille);
        let px_w = f64::from(chart_area.width) * f64::from(Mode::Braille.cols_per_cell());
        let px_h = f64::from(chart_area.height) * f64::from(Mode::Braille.rows_per_cell());

        let to_px = |x: f64, y: f64| -> (i32, i32) {
            let to_i32 = |v: f64| -> i32 {
                if v.is_nan() {
                    0
                } else if v >= f64::from(i32::MAX) {
                    i32::MAX
                } else if v <= f64::from(i32::MIN) {
                    i32::MIN
                } else {
                    v.round() as i32
                }
            };
            let px = (x - x_min) / x_range * (px_w - 1.0);
            let py = (y_max - y) / y_range * (px_h - 1.0);

            (to_i32(px), to_i32(py))
        };

        for series in &self.series {
            if series.data.is_empty() {
                continue;
            }

            let is_finite = |pt: (f64, f64)| pt.0.is_finite() && pt.1.is_finite();

            // Draw lines between consecutive finite points, and a dot for any
            // isolated finite point (single-point series or flanked by NaN/inf).
            let series_color = if apply_styling {
                Some(series.color)
            } else {
                None
            };
            for (idx, &pt) in series.data.iter().enumerate() {
                if !is_finite(pt) {
                    continue;
                }
                let prev_finite = idx > 0 && is_finite(series.data[idx - 1]);
                let next_finite = idx + 1 < series.data.len() && is_finite(series.data[idx + 1]);
                if next_finite {
                    let (x0, y0) = to_px(pt.0, pt.1);
                    let (x1, y1) = to_px(series.data[idx + 1].0, series.data[idx + 1].1);
                    painter.line_colored(x0, y0, x1, y1, series_color);
                } else if !prev_finite {
                    let (px, py) = to_px(pt.0, pt.1);
                    if let Some(color) = series_color {
                        painter.point_colored(px, py, color);
                    } else {
                        painter.point(px, py);
                    }
                }
            }

            // Optional markers.
            if series.show_markers {
                for &(x, y) in series.data {
                    if !x.is_finite() || !y.is_finite() {
                        continue;
                    }
                    let (px, py) = to_px(x, y);
                    for d in -1..=1 {
                        if let Some(mx) = px.checked_add(d) {
                            if let Some(color) = series_color {
                                painter.point_colored(mx, py, color);
                            } else {
                                painter.point(mx, py);
                            }
                        }
                        if let Some(my) = py.checked_add(d) {
                            if let Some(color) = series_color {
                                painter.point_colored(px, my, color);
                            } else {
                                painter.point(px, my);
                            }
                        }
                    }
                }
            }
        }

        let axis_style = if apply_styling {
            self.style
        } else {
            Style::default()
        };
        let canvas = crate::canvas::Canvas::from_painter(&painter).style(axis_style);
        canvas.render(chart_area, frame);

        // Y axis line.
        let (y_axis_ch, x_axis_ch, corner_ch, legend_ch) = if unicode {
            ('│', '─', '└', '■')
        } else {
            ('|', '-', '+', '*')
        };
        let axis_x = chart_area.x.saturating_sub(1);
        let has_y_axis = y_axis_width > 0 && axis_x >= area.x && axis_x < chart_area.x;
        if has_y_axis {
            for y in chart_area.y..chart_area.bottom() {
                let mut cell = Cell::from_char(y_axis_ch);
                if apply_styling {
                    style_cell(&mut cell, self.style);
                }
                frame.buffer.set_fast(axis_x, y, cell);
            }
        }

        // X axis line.
        let axis_y = chart_area.bottom();
        if axis_y < area.bottom() {
            for x in chart_area.x..chart_area.right() {
                let mut cell = Cell::from_char(x_axis_ch);
                if apply_styling {
                    style_cell(&mut cell, self.style);
                }
                frame.buffer.set_fast(x, axis_y, cell);
            }
            // Corner.
            if has_y_axis {
                let mut cell = Cell::from_char(corner_ch);
                if apply_styling {
                    style_cell(&mut cell, self.style);
                }
                frame.buffer.set_fast(axis_x, axis_y, cell);
            }
        }

        // Y labels (top-to-bottom order).
        if !self.y_labels.is_empty() {
            let n = self.y_labels.len();
            for (i, label) in self.y_labels.iter().enumerate() {
                let y = if n == 1 {
                    chart_area.y
                } else {
                    let offset = (i as u64 * u64::from(chart_area.height.saturating_sub(1)))
                        / (n as u64 - 1).max(1);
                    chart_area.y.saturating_add(offset as u16)
                };
                let max_len = y_axis_width.saturating_sub(1) as usize;
                let label_width = display_width(label).min(max_len);
                let start_x = area.x.saturating_add(
                    (y_axis_width.saturating_sub(1)).saturating_sub(label_width as u16),
                );
                let mut col = 0u16;
                for grapheme in label.graphemes(true) {
                    let g_width = grapheme_width(grapheme);
                    if g_width == 0 {
                        continue;
                    }
                    if col as usize + g_width > max_len {
                        break;
                    }
                    let content = if g_width > 1 || grapheme.chars().count() > 1 {
                        let id = frame
                            .intern_with_width(grapheme, u8::try_from(g_width).unwrap_or(u8::MAX));
                        CellContent::from_grapheme(id)
                    } else if let Some(c) = grapheme.chars().next() {
                        CellContent::from_char(c)
                    } else {
                        continue;
                    };
                    let mut cell = Cell::new(content);
                    if apply_styling {
                        style_cell(&mut cell, self.style);
                    }
                    frame.buffer.set_fast(start_x.saturating_add(col), y, cell);
                    col = col.saturating_add(u16::try_from(g_width).unwrap_or(u16::MAX));
                }
            }
        }

        // X labels.
        if !self.x_labels.is_empty() && axis_y.saturating_add(1) < area.bottom() {
            let text_y = axis_y.saturating_add(1);
            let n = self.x_labels.len();
            for (i, label) in self.x_labels.iter().enumerate() {
                let x = if n == 1 {
                    chart_area.x
                } else if i == n - 1 {
                    let label_w = display_width(label) as u16;
                    chart_area.right().saturating_sub(label_w).max(chart_area.x)
                } else {
                    chart_area.x.saturating_add(
                        (i as u32 * chart_area.width.saturating_sub(1) as u32
                            / (n as u32 - 1).max(1)) as u16,
                    )
                };
                let mut col = 0u16;
                for grapheme in label.graphemes(true) {
                    let lx = x.saturating_add(col);
                    let g_width = grapheme_width(grapheme);
                    if g_width == 0 {
                        continue;
                    }
                    if lx as u32 + g_width as u32 > area.right() as u32 {
                        break;
                    }
                    let content = if g_width > 1 || grapheme.chars().count() > 1 {
                        let id = frame
                            .intern_with_width(grapheme, u8::try_from(g_width).unwrap_or(u8::MAX));
                        CellContent::from_grapheme(id)
                    } else if let Some(c) = grapheme.chars().next() {
                        CellContent::from_char(c)
                    } else {
                        continue;
                    };
                    let mut cell = Cell::new(content);
                    if apply_styling {
                        style_cell(&mut cell, self.style);
                    }
                    frame.buffer.set_fast(lx, text_y, cell);
                    col = col.saturating_add(u16::try_from(g_width).unwrap_or(u16::MAX));
                }
            }
        }

        // Legend.
        if self.show_legend && !self.series.is_empty() {
            let max_name = self
                .series
                .iter()
                .map(|s| display_width(s.name))
                .max()
                .unwrap_or(0);
            let legend_width = u16::try_from(max_name)
                .unwrap_or(u16::MAX)
                .saturating_add(3); // "■ name"
            let legend_x = chart_area
                .right()
                .saturating_sub(legend_width)
                .max(chart_area.x);

            for (i, series) in self.series.iter().enumerate() {
                let y = chart_area.y.saturating_add(i as u16);
                if y >= chart_area.bottom() || legend_x >= chart_area.right() {
                    break;
                }
                let mut marker = Cell::from_char(legend_ch);
                if apply_styling {
                    marker.fg = series.color;
                }
                frame.buffer.set_fast(legend_x, y, marker);

                let mut col = 0u16;
                for grapheme in series.name.graphemes(true) {
                    let x = legend_x.saturating_add(2).saturating_add(col);
                    let g_width = grapheme_width(grapheme);
                    if g_width == 0 {
                        continue;
                    }
                    if x as u32 + g_width as u32 > chart_area.right() as u32 {
                        break;
                    }
                    let content = if g_width > 1 || grapheme.chars().count() > 1 {
                        let id = frame
                            .intern_with_width(grapheme, u8::try_from(g_width).unwrap_or(u8::MAX));
                        CellContent::from_grapheme(id)
                    } else if let Some(c) = grapheme.chars().next() {
                        CellContent::from_char(c)
                    } else {
                        continue;
                    };
                    let mut cell = Cell::new(content);
                    if apply_styling {
                        style_cell(&mut cell, self.style);
                    }
                    frame.buffer.set_fast(x, y, cell);
                    col = col.saturating_add(u16::try_from(g_width).unwrap_or(u16::MAX));
                }
            }
        }

        if frame.a11y_enabled() {
            let bounds = area.intersection(&frame.buffer.current_scissor());
            if !bounds.is_empty() {
                let total_points: usize = self.series.iter().map(|s| s.data.len()).sum();
                let names: Vec<&str> = self
                    .series
                    .iter()
                    .map(|s| s.name.trim())
                    .filter(|n| !n.is_empty())
                    .take(6)
                    .collect();
                let desc = if names.is_empty() {
                    format!("{} series, {total_points} points", self.series.len())
                } else {
                    format!(
                        "{} series ({}), {total_points} points",
                        self.series.len(),
                        names.join(", ")
                    )
                };
                frame.push_a11y(
                    A11yNodeInfo::new(
                        A11yNodeInfo::stable_id_for(A11yRole::Group, area),
                        A11yRole::Group,
                        bounds,
                    )
                    .with_name("Line chart")
                    .with_description(desc),
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::buffer::Buffer;
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;

    // ===== Helper =====

    fn char_at(buf: &Buffer, x: u16, y: u16) -> Option<char> {
        buf.get(x, y).and_then(|c| c.content.as_char())
    }

    // ===== lerp_color =====

    #[test]
    fn lerp_color_at_zero() {
        let a = PackedRgba::rgb(0, 0, 0);
        let b = PackedRgba::rgb(255, 255, 255);
        assert_eq!(lerp_color(a, b, 0.0), a);
    }

    #[test]
    fn lerp_color_at_one() {
        let a = PackedRgba::rgb(0, 0, 0);
        let b = PackedRgba::rgb(255, 255, 255);
        assert_eq!(lerp_color(a, b, 1.0), b);
    }

    #[test]
    fn lerp_color_midpoint() {
        let a = PackedRgba::rgb(0, 0, 0);
        let b = PackedRgba::rgb(254, 254, 254);
        let mid = lerp_color(a, b, 0.5);
        assert_eq!(mid.r(), 127);
        assert_eq!(mid.g(), 127);
        assert_eq!(mid.b(), 127);
    }

    #[test]
    fn lerp_color_clamps() {
        let a = PackedRgba::rgb(100, 100, 100);
        let b = PackedRgba::rgb(200, 200, 200);
        assert_eq!(lerp_color(a, b, -1.0), a);
        assert_eq!(lerp_color(a, b, 2.0), b);
    }

    // ===== Heatmap Gradient =====

    #[test]
    fn heatmap_zero_is_cold() {
        let color = heatmap_gradient(0.0);
        assert!(color.b() > color.r());
    }

    #[test]
    fn heatmap_one_is_hot() {
        let color = heatmap_gradient(1.0);
        assert!(color.r() > color.b());
    }

    #[test]
    fn heatmap_mid_is_intermediate() {
        let color = heatmap_gradient(0.5);
        assert!(color.g() > 100);
    }

    #[test]
    fn heatmap_clamps_out_of_range() {
        assert_eq!(heatmap_gradient(-0.5), heatmap_gradient(0.0));
        assert_eq!(heatmap_gradient(1.5), heatmap_gradient(1.0));
    }

    #[test]
    fn heatmap_gradient_covers_range() {
        // Gradient should span from cool colors at 0.0 to warm colors at 1.0
        let cold = heatmap_gradient(0.0);
        let warm = heatmap_gradient(1.0);
        // Cold should be blue-ish (more blue than red)
        assert!(cold.b() >= cold.r(), "Cold end should be blue-ish");
        // Warm should be red/pink-ish (more red than blue at cool end)
        assert!(warm.r() > cold.r(), "Warm end should have more red");

        // Mid-range colors should transition smoothly (no NaN or panics)
        for i in 0..=100 {
            let value = i as f64 / 100.0;
            let _ = heatmap_gradient(value);
        }
    }

    // ===== Sparkline =====

    #[test]
    fn sparkline_empty_data_noop() {
        let area = Rect::new(0, 0, 10, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 1, &mut pool);
        Sparkline::new(&[]).render(area, &mut frame);
        // All cells should be empty.
        for x in 0..10 {
            assert!(frame.buffer.get(x, 0).unwrap().is_empty());
        }
    }

    #[test]
    fn sparkline_empty_area_noop() {
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Sparkline::new(&[1.0, 2.0]).render(area, &mut frame);
    }

    #[test]
    fn sparkline_all_same_values() {
        let data = [5.0, 5.0, 5.0];
        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
        // All same -> normalized = 1.0 -> full block.
        for x in 0..3 {
            assert_eq!(char_at(&frame.buffer, x, 0), Some('█'));
        }
    }

    #[test]
    fn sparkline_auto_scaling() {
        // min=0, max=8 => each step = 1 bar level
        let data = [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0];
        let area = Rect::new(0, 0, 9, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(9, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);

        // value 0 => bar_idx 0 => space (not rendered)
        assert!(frame.buffer.get(0, 0).unwrap().is_empty());
        // value 8 => bar_idx 8 => '█'
        assert_eq!(char_at(&frame.buffer, 8, 0), Some('█'));
        // value 4 => normalized=0.5 => bar_idx=4 => '▄'
        assert_eq!(char_at(&frame.buffer, 4, 0), Some('▄'));
    }

    #[test]
    fn sparkline_explicit_bounds() {
        let data = [5.0];
        let area = Rect::new(0, 0, 1, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Sparkline::new(&data)
            .min(0.0)
            .max(10.0)
            .render(area, &mut frame);
        // 5/10 = 0.5 => bar_idx = 4 => '▄'
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('▄'));
    }

    #[test]
    fn sparkline_truncates_to_area_width() {
        let data = [8.0; 20]; // 20 values
        let area = Rect::new(0, 0, 5, 1); // only 5 columns
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
        // Should only render first 5 values.
        for x in 0..5 {
            assert_eq!(char_at(&frame.buffer, x, 0), Some('█'));
        }
    }

    #[test]
    fn sparkline_renders_on_last_row() {
        let data = [8.0, 8.0];
        let area = Rect::new(0, 0, 2, 3); // height=3
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 3, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
        // Top rows empty.
        assert!(frame.buffer.get(0, 0).unwrap().is_empty());
        assert!(frame.buffer.get(0, 1).unwrap().is_empty());
        // Last row has bars.
        assert_eq!(char_at(&frame.buffer, 0, 2), Some('█'));
    }

    #[test]
    fn sparkline_gradient_colors() {
        let low = PackedRgba::rgb(0, 0, 0);
        let high = PackedRgba::rgb(255, 255, 255);
        let data = [0.0, 10.0];
        let area = Rect::new(0, 0, 2, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 1, &mut pool);
        Sparkline::new(&data)
            .gradient(low, high)
            .render(area, &mut frame);

        // Second bar (value 10, max) should have high color.
        let cell = frame.buffer.get(1, 0).unwrap();
        assert_eq!(cell.fg, high);
    }

    // ===== BarChart =====

    #[test]
    fn barchart_layout_past_u16_neither_panics_nor_wraps_onto_the_chart() {
        // Cursors advanced with unchecked `+=`: bars summing past 65,535
        // cells overflowed (a debug panic) and, in release, wrapped back
        // to draw over the first bars.
        for direction in [BarDirection::Vertical, BarDirection::Horizontal] {
            for mode in [BarMode::Grouped, BarMode::Stacked] {
                let groups: Vec<_> = (0..3).map(|_| BarGroup::new("G", vec![1.0; 50])).collect();
                let area = Rect::new(0, 0, 40, 12);
                let mut pool = GraphemePool::new();
                let mut frame = Frame::new(40, 12, &mut pool);
                BarChart::new(groups)
                    .direction(direction)
                    .mode(mode)
                    .bar_width(1_000)
                    .bar_gap(1_000)
                    .group_gap(1_000)
                    .render(area, &mut frame);
            }
        }
    }

    #[test]
    fn barchart_empty_groups_noop() {
        let area = Rect::new(0, 0, 10, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        BarChart::new(vec![]).render(area, &mut frame);
        for x in 0..10 {
            for y in 0..5 {
                assert!(frame.buffer.get(x, y).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn barchart_vertical_single_bar() {
        let groups = vec![BarGroup::new("A", vec![10.0])];
        let area = Rect::new(0, 0, 3, 6); // 5 rows for chart + 1 for label
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 6, &mut pool);
        BarChart::new(groups).bar_width(1).render(area, &mut frame);

        // Full-height bar at x=0. Bar should fill rows 0..5, label at row 5.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('█'));
        assert_eq!(char_at(&frame.buffer, 0, 4), Some('█'));
        // Label row.
        assert_eq!(char_at(&frame.buffer, 0, 5), Some('A'));
    }

    #[test]
    fn barchart_vertical_grouped() {
        let groups = vec![BarGroup::new("G", vec![5.0, 10.0])];
        let area = Rect::new(0, 0, 4, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(4, 6, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .bar_gap(0)
            .render(area, &mut frame);

        // Second bar (value=10, max=10) should be full height.
        assert_eq!(char_at(&frame.buffer, 1, 0), Some('█'));
        // First bar (value=5, half height) should have partial fill.
        // 5/10 * 5 rows = 2.5 rows. So 2 full rows + fractional.
        assert_eq!(char_at(&frame.buffer, 0, 4), Some('█'));
    }

    #[test]
    fn barchart_vertical_stacked() {
        let groups = vec![BarGroup::new("S", vec![5.0, 5.0])];
        let area = Rect::new(0, 0, 3, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 6, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .mode(BarMode::Stacked)
            .render(area, &mut frame);

        // Stacked: total=10, max=10. Full height.
        // Both segments should fill the chart area.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('█'));
        assert_eq!(char_at(&frame.buffer, 0, 4), Some('█'));
    }

    #[test]
    fn barchart_horizontal_single_bar() {
        let groups = vec![BarGroup::new("A", vec![10.0])];
        let area = Rect::new(0, 0, 12, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 3, &mut pool);
        BarChart::new(groups)
            .direction(BarDirection::Horizontal)
            .bar_width(1)
            .render(area, &mut frame);

        // Label at x=0.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('A'));
        // Bar fills from x=2 rightward (label_width=2).
        assert_eq!(char_at(&frame.buffer, 2, 0), Some('█'));
        assert_eq!(char_at(&frame.buffer, 11, 0), Some('█'));
    }

    #[test]
    fn barchart_horizontal_stacked() {
        let groups = vec![BarGroup::new("X", vec![5.0, 5.0])];
        let area = Rect::new(0, 0, 12, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(12, 3, &mut pool);
        BarChart::new(groups)
            .direction(BarDirection::Horizontal)
            .mode(BarMode::Stacked)
            .bar_width(1)
            .render(area, &mut frame);

        // Both segments should fill the bar (total=10, max=10).
        assert_eq!(char_at(&frame.buffer, 2, 0), Some('█'));
    }

    #[test]
    fn barchart_zero_values_noop() {
        let groups = vec![BarGroup::new("Z", vec![0.0])];
        let area = Rect::new(0, 0, 5, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        BarChart::new(groups).render(area, &mut frame);
        // max_val = 0 -> early return; no bars rendered.
        // Only the label might be rendered, but since we return early, nothing.
        assert!(frame.buffer.get(0, 0).unwrap().is_empty());
    }

    #[test]
    fn barchart_custom_colors() {
        let red = PackedRgba::rgb(255, 0, 0);
        let groups = vec![BarGroup::new("C", vec![10.0])];
        let area = Rect::new(0, 0, 3, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 3, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .colors(vec![red])
            .render(area, &mut frame);

        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.fg, red);
    }

    // ===== LineChart =====

    #[test]
    fn linechart_empty_series_noop() {
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(vec![]).render(area, &mut frame);
    }

    #[test]
    fn linechart_small_area_noop() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (1.0, 1.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 2, 2); // too small after axis reservation
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 2, &mut pool);
        LineChart::new(series).render(area, &mut frame);
    }

    #[test]
    fn linechart_renders_axis() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series).render(area, &mut frame);

        // Y axis line at x=0, rows 0..9.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('│'));
        // X axis line at y=9, x=1..20.
        assert_eq!(char_at(&frame.buffer, 1, 9), Some('─'));
        // Corner.
        assert_eq!(char_at(&frame.buffer, 0, 9), Some('└'));
    }

    #[test]
    fn linechart_with_labels() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 30, 12);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 12, &mut pool);
        LineChart::new(series)
            .y_labels(vec!["10", "0"])
            .x_labels(vec!["0", "10"])
            .render(area, &mut frame);

        // Y labels: "10" at top, "0" at bottom of chart area.
        // y_axis_width = 3 (max_label_len=2 + 1).
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('1'));
        assert_eq!(char_at(&frame.buffer, 1, 0), Some('0'));
        // X labels below axis.
        // x_axis at y=10 (area.height - x_axis_height = 12 - 2 = 10).
        // x_label at y=11.
        assert_eq!(char_at(&frame.buffer, 3, 11), Some('0'));
    }

    #[test]
    fn linechart_multi_series() {
        let data1: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 5.0)];
        let data2: Vec<(f64, f64)> = vec![(0.0, 5.0), (10.0, 10.0)];
        let red = PackedRgba::rgb(255, 0, 0);
        let blue = PackedRgba::rgb(0, 0, 255);
        let series = vec![
            Series::new("red", &data1, red),
            Series::new("blue", &data2, blue),
        ];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series).render(area, &mut frame);

        // Both series should draw some braille characters in the chart area.
        let mut found_braille = false;
        for y in 0..9 {
            for x in 1..20 {
                if let Some(ch) = char_at(&frame.buffer, x, y)
                    && ('\u{2800}'..='\u{28FF}').contains(&ch)
                {
                    found_braille = true;
                }
            }
        }
        assert!(
            found_braille,
            "Should have rendered braille line characters"
        );
    }

    #[test]
    fn linechart_legend() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let red = PackedRgba::rgb(255, 0, 0);
        let series = vec![Series::new("test", &data, red)];
        let area = Rect::new(0, 0, 30, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 10, &mut pool);
        LineChart::new(series).legend(true).render(area, &mut frame);

        // Legend marker '■' should appear somewhere in top-right area.
        let mut found_legend = false;
        for x in 20..30 {
            if char_at(&frame.buffer, x, 0) == Some('■') {
                found_legend = true;
                break;
            }
        }
        assert!(found_legend, "Should have rendered legend marker");
    }

    #[test]
    fn linechart_single_point() {
        let data: Vec<(f64, f64)> = vec![(5.0, 5.0)];
        let series = vec![Series::new("pt", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        // Single point with same min/max -> x_range=0, y_range=0 -> early return.
        LineChart::new(series).render(area, &mut frame);
        // Should not panic; renders axis lines but no data.
    }

    #[test]
    fn linechart_explicit_bounds() {
        let data: Vec<(f64, f64)> = vec![(2.0, 3.0), (8.0, 7.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series)
            .x_bounds(0.0, 10.0)
            .y_bounds(0.0, 10.0)
            .render(area, &mut frame);

        // Should render without panic.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('│'));
    }

    #[test]
    fn linechart_markers() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (5.0, 10.0), (10.0, 0.0)];
        let series = vec![Series::new("m", &data, PackedRgba::WHITE).markers(true)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series).render(area, &mut frame);

        // Should render braille chars with marker emphasis.
        let mut found_braille = false;
        for y in 0..9 {
            for x in 1..20 {
                if let Some(ch) = char_at(&frame.buffer, x, y)
                    && ('\u{2800}'..='\u{28FF}').contains(&ch)
                {
                    found_braille = true;
                }
            }
        }
        assert!(found_braille);
    }

    // ===== Helper function tests =====

    #[test]
    fn lerp_color_nan_treated_as_zero() {
        let a = PackedRgba::rgb(0, 0, 0);
        let b = PackedRgba::rgb(255, 255, 255);
        assert_eq!(lerp_color(a, b, f64::NAN), a);
    }

    #[test]
    fn heatmap_gradient_nan_treated_as_cold() {
        assert_eq!(heatmap_gradient(f64::NAN), heatmap_gradient(0.0));
    }

    #[test]
    fn display_width_ascii_printable() {
        assert_eq!(display_width("hello"), 5);
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn display_width_with_tabs_and_control() {
        // Tabs and control chars counted as width 1 in ascii path.
        assert_eq!(display_width("\t"), 1);
        assert_eq!(display_width("\n"), 1);
    }

    #[test]
    fn grapheme_width_ascii() {
        assert_eq!(grapheme_width("a"), 1);
        assert_eq!(grapheme_width(" "), 1);
    }

    // ===== Sparkline edge cases =====

    #[test]
    fn sparkline_nan_data_does_not_panic() {
        let data = [f64::NAN, 1.0, f64::NAN];
        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
        // NaN is clamped to 0 => bar_idx=0 => space (not rendered)
    }

    #[test]
    fn sparkline_infinity_data_does_not_panic() {
        let data = [f64::NEG_INFINITY, 0.0, f64::INFINITY];
        let area = Rect::new(0, 0, 3, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
    }

    #[test]
    fn sparkline_single_value() {
        let data = [5.0];
        let area = Rect::new(0, 0, 1, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Sparkline::new(&data).render(area, &mut frame);
        // Single value => range=0 => normalized=1.0 => full block.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('█'));
    }

    #[test]
    fn sparkline_style_applied() {
        let fg = PackedRgba::rgb(255, 0, 0);
        let data = [10.0];
        let area = Rect::new(0, 0, 1, 1);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        Sparkline::new(&data)
            .style(Style::new().fg(fg))
            .render(area, &mut frame);
        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.fg, fg);
    }

    // ===== BarChart edge cases =====

    #[test]
    fn barchart_multiple_groups_vertical() {
        let groups = vec![
            BarGroup::new("A", vec![10.0]),
            BarGroup::new("B", vec![5.0]),
        ];
        let area = Rect::new(0, 0, 10, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 6, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .group_gap(1)
            .render(area, &mut frame);

        // Group A at x=0, full height.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('█'));
        // Group B at x=2 (1 bar_width + 1 group_gap), half height.
        // Should not be empty.
        let mut found_b_bar = false;
        for y in 0..5 {
            if char_at(&frame.buffer, 2, y).is_some() {
                found_b_bar = true;
                break;
            }
        }
        assert!(found_b_bar, "Second group should have rendered bars");
    }

    #[test]
    fn barchart_wide_bars() {
        let groups = vec![BarGroup::new("W", vec![10.0])];
        let area = Rect::new(0, 0, 6, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 4, &mut pool);
        BarChart::new(groups).bar_width(3).render(area, &mut frame);

        // Bar should span 3 columns (x=0,1,2).
        for x in 0..3 {
            assert_eq!(
                char_at(&frame.buffer, x, 0),
                Some('█'),
                "Bar should fill column {x}"
            );
        }
    }

    #[test]
    fn barchart_explicit_max() {
        let groups = vec![BarGroup::new("M", vec![5.0])];
        let area = Rect::new(0, 0, 3, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 6, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .max(10.0)
            .render(area, &mut frame);

        // 5/10 = 0.5 => half the chart height (5 rows => ~2.5 full rows).
        // Top of chart (y=0) should be empty.
        assert!(
            frame.buffer.get(0, 0).unwrap().is_empty(),
            "Top should be empty with half-height bar"
        );
        // Bottom of chart (y=4) should be filled.
        assert_eq!(char_at(&frame.buffer, 0, 4), Some('█'));
    }

    #[test]
    fn barchart_empty_colors_uses_white() {
        let groups = vec![BarGroup::new("E", vec![10.0])];
        let area = Rect::new(0, 0, 3, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 3, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .colors(vec![])
            .render(area, &mut frame);

        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.fg, PackedRgba::WHITE);
    }

    #[test]
    fn barchart_horizontal_grouped() {
        let groups = vec![BarGroup::new("G", vec![5.0, 10.0])];
        let area = Rect::new(0, 0, 14, 4);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(14, 4, &mut pool);
        BarChart::new(groups)
            .direction(BarDirection::Horizontal)
            .bar_width(1)
            .bar_gap(0)
            .render(area, &mut frame);

        // First bar (value 5, row 0) should fill half the chart width.
        // Second bar (value 10, row 1) should fill the full chart width.
        assert_eq!(
            char_at(&frame.buffer, 2, 1),
            Some('█'),
            "Second bar should be present"
        );
        assert_eq!(
            char_at(&frame.buffer, 13, 1),
            Some('█'),
            "Full-length bar should reach the end"
        );
    }

    #[test]
    fn barchart_nan_values_do_not_panic() {
        let groups = vec![BarGroup::new("N", vec![f64::NAN, 10.0])];
        let area = Rect::new(0, 0, 5, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 5, &mut pool);
        BarChart::new(groups).bar_width(1).render(area, &mut frame);
    }

    #[test]
    fn barchart_tiny_area_no_chart_rows() {
        let groups = vec![BarGroup::new("T", vec![10.0])];
        let area = Rect::new(0, 0, 3, 1); // Only 1 row => 0 chart rows after label reservation.
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(3, 1, &mut pool);
        BarChart::new(groups).render(area, &mut frame);
        // chart_height = 0 => early return.
    }

    #[test]
    fn barchart_horizontal_tiny_area() {
        let groups = vec![BarGroup::new("T", vec![10.0])];
        let area = Rect::new(0, 0, 2, 3); // Only 2 cols => 0 chart width after label reservation.
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 3, &mut pool);
        BarChart::new(groups)
            .direction(BarDirection::Horizontal)
            .render(area, &mut frame);
        // chart_width = 0 => early return.
    }

    #[test]
    fn barchart_stacked_compute_max() {
        let groups = vec![
            BarGroup::new("A", vec![3.0, 7.0]),
            BarGroup::new("B", vec![4.0, 1.0]),
        ];
        let area = Rect::new(0, 0, 6, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 6, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .mode(BarMode::Stacked)
            .render(area, &mut frame);

        // Stacked max = max(3+7=10, 4+1=5) = 10.
        // Group A should fill the full chart height (total=10, max=10).
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('█'));
    }

    #[test]
    fn barchart_color_cycling() {
        let red = PackedRgba::rgb(255, 0, 0);
        let blue = PackedRgba::rgb(0, 0, 255);
        let groups = vec![BarGroup::new("C", vec![10.0, 10.0, 10.0])];
        let area = Rect::new(0, 0, 6, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(6, 3, &mut pool);
        BarChart::new(groups)
            .bar_width(1)
            .bar_gap(0)
            .colors(vec![red, blue])
            .render(area, &mut frame);

        // series 0 = red, series 1 = blue, series 2 = red (wraps).
        let c0 = frame.buffer.get(0, 0).unwrap().fg;
        let c1 = frame.buffer.get(1, 0).unwrap().fg;
        let c2 = frame.buffer.get(2, 0).unwrap().fg;
        assert_eq!(c0, red, "Series 0 should be red");
        assert_eq!(c1, blue, "Series 1 should be blue");
        assert_eq!(c2, red, "Series 2 should cycle back to red");
    }

    // ===== LineChart edge cases =====

    #[test]
    fn linechart_nan_data_does_not_panic() {
        let data: Vec<(f64, f64)> = vec![(f64::NAN, 0.0), (1.0, f64::NAN)];
        let series = vec![Series::new("n", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series).render(area, &mut frame);
    }

    #[test]
    fn linechart_single_x_range_expands() {
        // All points have x=5 => x_range=0 => expanded to [-1,1] around midpoint.
        let data: Vec<(f64, f64)> = vec![(5.0, 0.0), (5.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series).render(area, &mut frame);
        // Should draw axis without panic.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('│'));
    }

    #[test]
    fn linechart_empty_area_noop() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        LineChart::new(series).render(area, &mut frame);
    }

    #[test]
    fn linechart_with_multiple_y_labels() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 30, 12);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 12, &mut pool);
        LineChart::new(series)
            .y_labels(vec!["10", "5", "0"])
            .render(area, &mut frame);

        // 3 y-labels distributed evenly along the chart height.
        // First label "10" at y=0.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('1'));
    }

    #[test]
    fn linechart_single_x_label() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series)
            .x_labels(vec!["start"])
            .render(area, &mut frame);
        // Single label at chart_area.x.
        assert_eq!(char_at(&frame.buffer, 1, 9), Some('s'));
    }

    #[test]
    fn linechart_single_y_label() {
        let data: Vec<(f64, f64)> = vec![(0.0, 0.0), (10.0, 10.0)];
        let series = vec![Series::new("s", &data, PackedRgba::WHITE)];
        let area = Rect::new(0, 0, 20, 10);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        LineChart::new(series)
            .y_labels(vec!["0"])
            .render(area, &mut frame);
        // Single label placed at chart_area.y.
        assert_eq!(char_at(&frame.buffer, 0, 0), Some('0'));
    }

    // ===== display_width edge cases =====

    #[test]
    fn display_width_empty() {
        assert_eq!(display_width(""), 0);
    }

    #[test]
    fn display_width_pure_ascii() {
        assert_eq!(display_width("abc"), 3);
    }

    // ===== style_cell =====

    #[test]
    fn style_cell_applies_fg_and_bg() {
        let fg = PackedRgba::rgb(255, 0, 0);
        let bg = PackedRgba::rgb(0, 255, 0);
        let mut cell = Cell::from_char('x');
        style_cell(&mut cell, Style::new().fg(fg).bg(bg));
        assert_eq!(cell.fg, fg);
        assert_eq!(cell.bg, bg);
    }

    #[test]
    fn style_cell_no_color_preserves_existing() {
        let orig_fg = PackedRgba::rgb(100, 100, 100);
        let mut cell = Cell::from_char('x');
        cell.fg = orig_fg;
        style_cell(&mut cell, Style::new());
        assert_eq!(
            cell.fg, orig_fg,
            "fg should be unchanged when style has no fg"
        );
    }

    #[test]
    fn chart_widgets_emit_accessibility_nodes() {
        use ftui_a11y::tree::A11yTreeBuilder;

        let spark_data = [2.0, 6.0, 4.0];
        let spark = Sparkline::new(&spark_data);
        let bars = BarChart::new(vec![
            BarGroup::new("CPU", vec![42.0]),
            BarGroup::new("MEM", vec![68.0]),
        ]);
        let series_data = [(0.0, 1.0), (1.0, 3.0), (2.0, 2.0)];
        let lines = LineChart::new(vec![Series::new(
            "latency",
            &series_data,
            PackedRgba::rgb(0, 200, 255),
        )]);

        let mut pool = GraphemePool::new();
        let mut builder = A11yTreeBuilder::new();
        let mut frame = Frame::new(60, 20, &mut pool);
        frame.set_a11y(&mut builder);
        spark.render(Rect::new(0, 0, 20, 1), &mut frame);
        bars.render(Rect::new(0, 2, 24, 8), &mut frame);
        lines.render(Rect::new(26, 2, 30, 10), &mut frame);
        frame.finish_a11y();
        let tree = builder.build();

        let spark_node = tree
            .nodes()
            .find(|n| n.role == A11yRole::Label && n.name.as_deref() == Some("Sparkline"))
            .expect("charts::Sparkline should emit Label");
        assert!(
            spark_node
                .description
                .as_deref()
                .unwrap_or("")
                .contains("3 samples")
        );

        let bar_node = tree
            .nodes()
            .find(|n| n.role == A11yRole::Group && n.name.as_deref() == Some("Bar chart"))
            .expect("BarChart should emit Group");
        assert!(
            bar_node
                .description
                .as_deref()
                .unwrap_or("")
                .contains("CPU, MEM")
        );

        let line_node = tree
            .nodes()
            .find(|n| n.role == A11yRole::Group && n.name.as_deref() == Some("Line chart"))
            .expect("LineChart should emit Group");
        let line_desc = line_node.description.as_deref().unwrap_or("");
        assert!(line_desc.contains("latency") && line_desc.contains("3 points"));

        // A horizontal BarChart in a 1-column area draws nothing and must not emit a ghost node.
        let mut narrow_builder = A11yTreeBuilder::new();
        let mut narrow_frame = Frame::new(10, 6, &mut pool);
        narrow_frame.set_a11y(&mut narrow_builder);
        bars.clone()
            .direction(BarDirection::Horizontal)
            .render(Rect::new(0, 0, 1, 6), &mut narrow_frame);
        narrow_frame.finish_a11y();
        let narrow_tree = narrow_builder.build();
        assert!(
            !narrow_tree
                .nodes()
                .any(|n| n.name.as_deref() == Some("Bar chart")),
            "1-column horizontal BarChart should not emit an a11y node"
        );
    }

    #[test]
    fn line_chart_long_legend_clamps_to_chart_area_on_offset_rect() {
        let data = [(0.0, 1.0), (1.0, 2.0), (2.0, 3.0)];
        let chart = LineChart::new(vec![Series::new(
            "very_long_series_legend_name",
            &data,
            PackedRgba::rgb(255, 128, 0),
        )])
        .y_labels(vec!["100", "0"])
        .legend(true);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 12, &mut pool);
        // Sentinel outside the widget's left edge.
        frame.buffer.set_fast(9, 2, Cell::from_char('#'));

        // Area starts at x=10, y_axis_width=4 (3-col label + axis), chart_area.x=14, width=10.
        let area = Rect::new(10, 2, 14, 8);
        chart.render(area, &mut frame);

        // Must never write left of area.x or overwrite the Y-axis column (x=13).
        assert_eq!(frame.buffer.get(9, 2).unwrap().content.as_char(), Some('#'));
        assert_eq!(
            frame.buffer.get(13, 2).unwrap().content.as_char(),
            Some('│')
        );
        // Legend marker must anchor at chart_area.x (14).
        assert_eq!(
            frame.buffer.get(14, 2).unwrap().content.as_char(),
            Some('■')
        );
    }

    #[test]
    fn line_chart_handles_empty_and_non_finite_series() {
        let nan_data = [(f64::NAN, 1.0), (2.0, f64::INFINITY)];
        let chart = LineChart::new(vec![
            Series::new("empty", &[], PackedRgba::rgb(255, 0, 0)),
            Series::new("bad", &nan_data, PackedRgba::rgb(0, 255, 0)).markers(true),
        ]);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(30, 10, &mut pool);
        chart.render(Rect::new(0, 0, 30, 10), &mut frame);
        assert_eq!(frame.buffer.get(0, 0).unwrap().content.as_char(), Some('│'));
    }

    #[test]
    fn bar_chart_handles_nan_negative_infinite_and_oversized_values() {
        let groups = vec![
            BarGroup::new("A", vec![-10.0, f64::NAN, f64::INFINITY, 50.0]),
            BarGroup::new("B", vec![1e30, 25.0]),
        ];
        for direction in [BarDirection::Vertical, BarDirection::Horizontal] {
            for mode in [BarMode::Grouped, BarMode::Stacked] {
                let chart = BarChart::new(groups.clone())
                    .direction(direction)
                    .mode(mode)
                    .max(100.0);
                let mut pool = GraphemePool::new();
                let mut frame = Frame::new(30, 10, &mut pool);
                chart.render(Rect::new(0, 0, 30, 10), &mut frame);
            }
        }

        // Negative values in horizontal grouped mode must not draw a bar.
        let neg = BarChart::new(vec![BarGroup::new("N", vec![-5.0, 10.0])])
            .direction(BarDirection::Horizontal)
            .mode(BarMode::Grouped);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 4, &mut pool);
        neg.render(Rect::new(0, 0, 20, 4), &mut frame);
        // Row 0 is the -5.0 series; no block character should be drawn on row 0.
        for x in 0..20 {
            assert_ne!(frame.buffer.get(x, 0).unwrap().content.as_char(), Some('█'));
        }
    }

    #[test]
    fn line_chart_markers_handle_extreme_coordinates() {
        let extreme = [(1e300, 1e300), (-1e300, -1e300)];
        let chart = LineChart::new(vec![
            Series::new("ext", &extreme, PackedRgba::rgb(255, 0, 0)).markers(true),
        ])
        .x_bounds(0.0, 1.0)
        .y_bounds(0.0, 1.0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 10, &mut pool);
        chart.render(Rect::new(0, 0, 20, 10), &mut frame);
    }

    #[test]
    fn sparkline_skips_non_finite_values_without_poisoning_bounds() {
        let mut pool = GraphemePool::new();

        // All-NaN sparkline must render nothing (no full-block bar).
        let mut frame = Frame::new(5, 1, &mut pool);
        Sparkline::new(&[f64::NAN, f64::INFINITY]).render(Rect::new(0, 0, 5, 1), &mut frame);
        for x in 0..5 {
            assert_eq!(frame.buffer.get(x, 0).unwrap().content.as_char(), None);
        }

        // Finite values alongside +Inf must scale normally and skip the +Inf column.
        let mut frame = Frame::new(4, 1, &mut pool);
        Sparkline::new(&[1.0, f64::INFINITY, 2.0, f64::NAN])
            .render(Rect::new(0, 0, 4, 1), &mut frame);
        assert_eq!(frame.buffer.get(1, 0).unwrap().content.as_char(), None);
        assert_eq!(frame.buffer.get(2, 0).unwrap().content.as_char(), Some('█'));
        assert_eq!(frame.buffer.get(3, 0).unwrap().content.as_char(), None);
    }

    #[test]
    fn bar_chart_vertical_wide_label_never_spills_past_area_right() {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        frame.buffer.set_fast(5, 4, Cell::from_char('X'));
        let chart = BarChart::new(vec![BarGroup::new("漢漢漢", vec![10.0])])
            .direction(BarDirection::Vertical)
            .bar_width(5);
        // Area ends at right() == 5; column 5 belongs to the neighbor and must stay untouched.
        chart.render(Rect::new(0, 0, 5, 5), &mut frame);
        assert_eq!(frame.buffer.get(5, 4).unwrap().content.as_char(), Some('X'));
    }

    #[test]
    fn charts_respect_degradation_levels() {
        use ftui_render::budget::DegradationLevel;

        let mut pool = GraphemePool::new();

        // Sparkline: SimpleBorders uses ASCII '@', NoStyling strips color, Skeleton skips.
        let sp = Sparkline::new(&[1.0, 2.0]).style(Style::new().fg(PackedRgba::rgb(10, 200, 30)));
        let mut sp_frame = Frame::new(4, 1, &mut pool);
        sp_frame.buffer.degradation = DegradationLevel::SimpleBorders;
        sp.render(Rect::new(0, 0, 4, 1), &mut sp_frame);
        assert_eq!(
            sp_frame.buffer.get(1, 0).unwrap().content.as_char(),
            Some('@')
        );

        let mut sp_nostyle = Frame::new(4, 1, &mut pool);
        sp_nostyle.buffer.degradation = DegradationLevel::NoStyling;
        sp.render(Rect::new(0, 0, 4, 1), &mut sp_nostyle);
        assert_ne!(
            sp_nostyle.buffer.get(1, 0).unwrap().fg,
            PackedRgba::rgb(10, 200, 30)
        );

        let mut sp_skel = Frame::new(4, 1, &mut pool);
        sp_skel.buffer.degradation = DegradationLevel::Skeleton;
        sp.render(Rect::new(0, 0, 4, 1), &mut sp_skel);
        assert!(sp_skel.buffer.get(0, 0).unwrap().is_empty());

        // BarChart: SimpleBorders uses ASCII '#'.
        let bc = BarChart::new(vec![BarGroup::new("A", vec![10.0])]);
        let mut bc_frame = Frame::new(10, 5, &mut pool);
        bc_frame.buffer.degradation = DegradationLevel::SimpleBorders;
        bc.render(Rect::new(0, 0, 10, 5), &mut bc_frame);
        assert_eq!(
            bc_frame.buffer.get(0, 3).unwrap().content.as_char(),
            Some('#')
        );

        // LineChart: SimpleBorders uses ASCII '|'/'-'/'+' axes.
        let lc = LineChart::new(vec![Series::new(
            "s",
            &[(0.0, 0.0), (1.0, 1.0)],
            PackedRgba::rgb(255, 0, 0),
        )])
        .legend(true);
        let mut lc_frame = Frame::new(12, 6, &mut pool);
        lc_frame.buffer.degradation = DegradationLevel::SimpleBorders;
        lc.render(Rect::new(0, 0, 12, 6), &mut lc_frame);
        assert_eq!(
            lc_frame.buffer.get(0, 0).unwrap().content.as_char(),
            Some('|')
        );
        assert_eq!(
            lc_frame.buffer.get(0, 5).unwrap().content.as_char(),
            Some('+')
        );
        assert_eq!(
            lc_frame.buffer.get(1, 5).unwrap().content.as_char(),
            Some('-')
        );
    }
}
