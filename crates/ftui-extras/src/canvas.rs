#![forbid(unsafe_code)]

//! Canvas widget for arbitrary pixel/shape drawing using Braille, block,
//! or half-block characters.
//!
//! ## Metaball Rendering
//!
//! The [`Painter::render_metaball_field`] method provides sub-pixel metaball
//! rendering using the shared sampling API from [`crate::visual_fx::effects::sampling`].
//!
//! Each terminal cell maps to a grid of sub-pixels whose resolution depends
//! on the chosen [`Mode`]:
//!
//! | Mode        | Sub-pixels per cell | Chars used       |
//! |-------------|--------------------:|------------------|
//! | `Braille`   | 2 × 4 = 8          | U+2800..U+28FF   |
//! | `Block`     | 2 × 2 = 4          | Quarter blocks   |
//! | `HalfBlock` | 1 × 2 = 2          | Upper/lower half |
//!
//! # Example
//!
//! ```ignore
//! use ftui_extras::canvas::{Canvas, Mode, Painter};
//!
//! let mut painter = Painter::new(40, 20, Mode::Braille);
//! painter.line(0, 0, 39, 19);
//! painter.rect(5, 3, 15, 10);
//! painter.circle(20, 10, 8);
//!
//! let canvas = Canvas::from_painter(&painter);
//! canvas.render(area, &mut buf);
//! ```

use ftui_core::geometry::Rect;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, PackedRgba};
use ftui_render::frame::Frame;
use ftui_style::Style;
use ftui_widgets::Widget;

/// Resolution mode for the canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Mode {
    /// 2×4 dots per cell using Unicode Braille patterns (U+2800..U+28FF).
    #[default]
    Braille,
    /// 2×2 quadrants per cell using Unicode quarter-block characters.
    Block,
    /// 1×2 vertical halves per cell using half-block characters.
    HalfBlock,
}

impl Mode {
    /// Sub-pixel columns per terminal cell.
    #[inline]
    pub const fn cols_per_cell(self) -> u16 {
        match self {
            Mode::Braille => 2,
            Mode::Block => 2,
            Mode::HalfBlock => 1,
        }
    }

    /// Sub-pixel rows per terminal cell.
    #[inline]
    pub const fn rows_per_cell(self) -> u16 {
        match self {
            Mode::Braille => 4,
            Mode::Block => 2,
            Mode::HalfBlock => 2,
        }
    }
}

/// Rectangle in painter sub-pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CanvasPixelRect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

impl CanvasPixelRect {
    /// Create a sub-pixel rectangle.
    #[must_use]
    pub const fn new(x: usize, y: usize, width: usize, height: usize) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Convert an absolute terminal-cell rectangle into painter sub-pixel coordinates.
    #[must_use]
    pub fn from_cell_intersection(cell_rect: Rect, canvas_area: Rect, mode: Mode) -> Option<Self> {
        let clipped = cell_rect.intersection_opt(&canvas_area)?;
        let local_x = clipped.x.saturating_sub(canvas_area.x);
        let local_y = clipped.y.saturating_sub(canvas_area.y);
        let cols = usize::from(mode.cols_per_cell());
        let rows = usize::from(mode.rows_per_cell());
        let rect = Self::new(
            usize::from(local_x) * cols,
            usize::from(local_y) * rows,
            usize::from(clipped.width) * cols,
            usize::from(clipped.height) * rows,
        );
        (!rect.is_empty()).then_some(rect)
    }

    /// Check whether the rectangle has zero area.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.width == 0 || self.height == 0
    }
}

// Only `visual_fx`'s canvas adapters use these. Without the gate, a
// `canvas`-only build flags them as dead code.
#[cfg(feature = "visual-fx")]
impl CanvasPixelRect {
    #[inline]
    pub(crate) const fn contains_y(self, y: usize) -> bool {
        y >= self.y && y < self.bottom()
    }

    #[inline]
    pub(crate) const fn left(self) -> usize {
        self.x
    }

    #[inline]
    pub(crate) const fn right(self) -> usize {
        self.x.saturating_add(self.width)
    }

    #[inline]
    const fn bottom(self) -> usize {
        self.y.saturating_add(self.height)
    }
}

/// A painter that accumulates pixel-level drawing operations on a virtual grid.
///
/// The grid dimensions are in sub-pixels. After drawing, convert to a
/// [`Canvas`] widget for rendering.
#[derive(Debug, Clone)]
pub struct Painter {
    /// Width in sub-pixels.
    width: u16,
    /// Height in sub-pixels.
    height: u16,
    /// Cached width as i32 for bounds checks.
    width_i32: i32,
    /// Cached height as i32 for bounds checks.
    height_i32: i32,
    /// Cached width as u32 for unsigned bounds checks.
    width_u32: u32,
    /// Cached height as u32 for unsigned bounds checks.
    height_u32: u32,
    /// Cached width as usize for index math.
    width_usize: usize,
    /// Resolution mode.
    mode: Mode,
    /// Pixel generation marks (row-major). A pixel is on when `pixels[idx] == generation`.
    pixels: Vec<u32>,
    /// Current clear generation for O(1) clears.
    generation: u32,
    /// Generation marker for full-canvas coverage.
    ///
    /// When this equals `generation`, all in-bounds pixels are treated as "on"
    /// without consulting per-pixel marks.
    full_coverage_generation: u32,
    /// Color per pixel (only stored when set; default = foreground).
    colors: Vec<Option<PackedRgba>>,
}

impl Painter {
    /// Create a new painter with the given sub-pixel dimensions and mode.
    pub fn new(width: u16, height: u16, mode: Mode) -> Self {
        let len = width as usize * height as usize;
        Self {
            width,
            height,
            width_i32: width as i32,
            height_i32: height as i32,
            width_u32: width as u32,
            height_u32: height as u32,
            width_usize: width as usize,
            mode,
            pixels: vec![0; len],
            generation: 1,
            full_coverage_generation: 0,
            colors: vec![None; len],
        }
    }

    /// Create a painter sized to fill a terminal area.
    pub fn for_area(area: Rect, mode: Mode) -> Self {
        let width = area.width.saturating_mul(mode.cols_per_cell());
        let height = area.height.saturating_mul(mode.rows_per_cell());
        Self::new(width, height, mode)
    }

    /// Ensure the painter has at least the given sub-pixel dimensions.
    ///
    /// This is a grow-only operation; buffers never shrink.
    pub fn ensure_size(&mut self, width: u16, height: u16, mode: Mode) {
        self.mode = mode;
        self.width = width;
        self.height = height;
        self.width_i32 = width as i32;
        self.height_i32 = height as i32;
        self.width_u32 = width as u32;
        self.height_u32 = height as u32;
        self.width_usize = width as usize;
        let len = width as usize * height as usize;
        if len > self.pixels.len() {
            self.pixels.resize(len, 0);
            self.colors.resize(len, None);
        }
    }

    /// Ensure the painter can cover a terminal area at the given mode.
    pub fn ensure_for_area(&mut self, area: Rect, mode: Mode) {
        let width = area.width.saturating_mul(mode.cols_per_cell());
        let height = area.height.saturating_mul(mode.rows_per_cell());
        self.ensure_size(width, height, mode);
    }

    /// Clear all pixels.
    pub fn clear(&mut self) {
        if self.generation == u32::MAX {
            // Rare wraparound path: reset marks to zero and restart generations.
            self.pixels.fill(0);
            self.generation = 1;
            self.full_coverage_generation = 0;
        } else {
            self.generation += 1;
        }
    }

    /// Mark the current frame as fully covered (every in-bounds pixel is "on").
    ///
    /// This is a rendering optimization for dense effects (for example plasma)
    /// that write every sub-pixel each frame.
    #[inline]
    pub fn mark_full_coverage(&mut self) {
        self.full_coverage_generation = self.generation;
    }

    /// Set a single pixel.
    #[inline]
    pub fn point(&mut self, x: i32, y: i32) {
        let xu = x as u32;
        let yu = y as u32;
        if xu >= self.width_u32 || yu >= self.height_u32 {
            return;
        }
        let idx = yu as usize * self.width_usize + xu as usize;
        if !self.is_full_coverage_current() {
            self.pixels[idx] = self.generation;
        }
        // Uncolored points must not inherit stale color from older generations.
        self.colors[idx] = None;
    }

    /// Set a single pixel with color.
    #[inline]
    pub fn point_colored(&mut self, x: i32, y: i32, color: PackedRgba) {
        let xu = x as u32;
        let yu = y as u32;
        if xu >= self.width_u32 || yu >= self.height_u32 {
            return;
        }
        let idx = yu as usize * self.width_usize + xu as usize;
        if !self.is_full_coverage_current() {
            self.pixels[idx] = self.generation;
        }
        self.colors[idx] = Some(color);
    }

    /// Set a single pixel with color when coordinates are already bounds-checked.
    ///
    /// This avoids repeated `i32` conversion and bounds checks in tight inner loops.
    #[inline]
    pub fn point_colored_in_bounds(&mut self, x: usize, y: usize, color: PackedRgba) {
        debug_assert!(x < self.width_usize);
        debug_assert!(y < self.height as usize);
        let idx = y * self.width_usize + x;
        self.point_colored_at_index_in_bounds(idx, color);
    }

    /// Set a single pixel with color by precomputed in-bounds index.
    ///
    /// This avoids repeated coordinate-to-index math in hot loops.
    #[inline]
    pub fn point_colored_at_index_in_bounds(&mut self, idx: usize, color: PackedRgba) {
        debug_assert!(idx < self.pixels.len());
        if !self.is_full_coverage_current() {
            self.pixels[idx] = self.generation;
        }
        self.colors[idx] = Some(color);
    }

    /// Set a single pixel with color by precomputed in-bounds index in sparse mode.
    ///
    /// Dense sparse renderers already know full-coverage mode is inactive. This keeps
    /// their inner loops branch-free while preserving the same generation/color state.
    #[inline]
    pub fn point_colored_sparse_at_index_in_bounds(&mut self, idx: usize, color: PackedRgba) {
        debug_assert!(idx < self.pixels.len());
        self.pixels[idx] = self.generation;
        self.colors[idx] = Some(color);
    }

    /// Set color by precomputed in-bounds index for full-coverage frames.
    ///
    /// Callers must ensure full coverage is active for the current generation.
    #[inline]
    pub fn set_color_at_index_in_bounds(&mut self, idx: usize, color: PackedRgba) {
        debug_assert!(idx < self.colors.len());
        debug_assert!(self.is_full_coverage_current());
        self.colors[idx] = Some(color);
    }

    /// Draw a line from (x0, y0) to (x1, y1) using Bresenham's algorithm.
    #[inline]
    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32) {
        self.line_colored(x0, y0, x1, y1, None);
    }

    #[inline]
    fn line_out_code(x: i64, y: i64, max_x: i64, max_y: i64) -> u8 {
        const LEFT: u8 = 1;
        const RIGHT: u8 = 2;
        const TOP: u8 = 4;
        const BOTTOM: u8 = 8;

        let mut code = 0u8;
        if x < 0 {
            code |= LEFT;
        } else if x > max_x {
            code |= RIGHT;
        }
        if y < 0 {
            code |= TOP;
        } else if y > max_y {
            code |= BOTTOM;
        }
        code
    }

    /// Clip a segment to the drawable bounds using Cohen-Sutherland clipping.
    ///
    /// This prevents pathological Bresenham walks when callers pass huge off-screen
    /// coordinates (for example, projection singularities in 3D effects).
    #[inline]
    fn clip_line_to_bounds(
        &self,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
    ) -> Option<(i32, i32, i32, i32)> {
        if self.width_i32 <= 0 || self.height_i32 <= 0 {
            return None;
        }

        const RIGHT: u8 = 2;
        const TOP: u8 = 4;
        const BOTTOM: u8 = 8;

        let max_x = i64::from(self.width_i32 - 1);
        let max_y = i64::from(self.height_i32 - 1);
        let mut x0 = i64::from(x0);
        let mut y0 = i64::from(y0);
        let mut x1 = i64::from(x1);
        let mut y1 = i64::from(y1);

        // Cohen-Sutherland converges quickly for axis-aligned clip rectangles.
        // Guard iterations defensively to avoid non-progress loops from integer rounding.
        for _ in 0..8 {
            let c0 = Self::line_out_code(x0, y0, max_x, max_y);
            let c1 = Self::line_out_code(x1, y1, max_x, max_y);

            if (c0 | c1) == 0 {
                return Some((x0 as i32, y0 as i32, x1 as i32, y1 as i32));
            }
            if (c0 & c1) != 0 {
                return None;
            }

            let out = if c0 != 0 { c0 } else { c1 };
            let (nx, ny);

            if (out & TOP) != 0 {
                if y1 == y0 {
                    return None;
                }
                let num = i128::from(x1 - x0) * i128::from(-y0);
                let den = i128::from(y1 - y0);
                nx = x0 + (num / den) as i64;
                ny = 0;
            } else if (out & BOTTOM) != 0 {
                if y1 == y0 {
                    return None;
                }
                let num = i128::from(x1 - x0) * i128::from(max_y - y0);
                let den = i128::from(y1 - y0);
                nx = x0 + (num / den) as i64;
                ny = max_y;
            } else if (out & RIGHT) != 0 {
                if x1 == x0 {
                    return None;
                }
                let num = i128::from(y1 - y0) * i128::from(max_x - x0);
                let den = i128::from(x1 - x0);
                ny = y0 + (num / den) as i64;
                nx = max_x;
            } else {
                if x1 == x0 {
                    return None;
                }
                let num = i128::from(y1 - y0) * i128::from(-x0);
                let den = i128::from(x1 - x0);
                ny = y0 + (num / den) as i64;
                nx = 0;
            }

            if out == c0 {
                if nx == x0 && ny == y0 {
                    return None;
                }
                x0 = nx;
                y0 = ny;
            } else {
                if nx == x1 && ny == y1 {
                    return None;
                }
                x1 = nx;
                y1 = ny;
            }
        }

        None
    }

    /// Draw a colored line.
    #[inline]
    pub fn line_colored(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: Option<PackedRgba>) {
        let Some((x0, y0, x1, y1)) = self.clip_line_to_bounds(x0, y0, x1, y1) else {
            return;
        };

        let dx = (i64::from(x1) - i64::from(x0)).abs() as i32;
        let dy = -((i64::from(y1) - i64::from(y0)).abs() as i32);
        let sx: i32 = if x0 < x1 { 1 } else { -1 };
        let sy: i32 = if y0 < y1 { 1 } else { -1 };
        let mut err = dx + dy;
        let mut cx = x0;
        let mut cy = y0;

        loop {
            if let Some(c) = color {
                self.point_colored(cx, cy, c);
            } else {
                self.point(cx, cy);
            }

            if cx == x1 && cy == y1 {
                break;
            }

            let e2 = 2 * err;
            if e2 >= dy {
                if cx == x1 {
                    break;
                }
                err += dy;
                cx += sx;
            }
            if e2 <= dx {
                if cy == y1 {
                    break;
                }
                err += dx;
                cy += sy;
            }
        }
    }

    /// Draw an axis-aligned rectangle outline.
    #[inline]
    pub fn rect(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.line(x, y, x + w - 1, y);
        self.line(x + w - 1, y, x + w - 1, y + h - 1);
        self.line(x + w - 1, y + h - 1, x, y + h - 1);
        self.line(x, y + h - 1, x, y);
    }

    /// Draw a filled rectangle.
    #[inline]
    pub fn rect_filled(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }

        let start_x = x.max(0);
        let start_y = y.max(0);
        let end_x = (x.saturating_add(w)).min(self.width_i32);
        let end_y = (y.saturating_add(h)).min(self.height_i32);

        for py in start_y..end_y {
            for px in start_x..end_x {
                self.point(px, py);
            }
        }
    }

    /// Draw a filled convex polygon.
    #[inline]
    pub fn polygon_filled(&mut self, points: &[(i32, i32)]) {
        if points.len() < 3 {
            return;
        }
        let (mut min_x, mut max_x) = (points[0].0, points[0].0);
        let (mut min_y, mut max_y) = (points[0].1, points[0].1);
        for &(x, y) in points.iter().skip(1) {
            min_x = min_x.min(x);
            max_x = max_x.max(x);
            min_y = min_y.min(y);
            max_y = max_y.max(y);
        }

        let start_x = min_x.max(0);
        let end_x = max_x.min(self.width_i32 - 1);
        let start_y = min_y.max(0);
        let end_y = max_y.min(self.height_i32 - 1);

        for y in start_y..=end_y {
            for x in start_x..=end_x {
                if point_in_convex_polygon(x, y, points) {
                    self.point(x, y);
                }
            }
        }
    }

    /// Draw a circle outline using the midpoint algorithm.
    #[inline]
    pub fn circle(&mut self, cx: i32, cy: i32, radius: i32) {
        if radius <= 0 {
            self.point(cx, cy);
            return;
        }

        let mut x = radius;
        let mut y = 0;
        let mut d = 1 - radius;

        while x >= y {
            self.plot_circle_octants(cx, cy, x, y);
            y += 1;
            if d < 0 {
                d += 2 * y + 1;
            } else {
                x -= 1;
                d += 2 * (y - x) + 1;
            }
        }
    }

    #[inline]
    fn plot_circle_octants(&mut self, cx: i32, cy: i32, x: i32, y: i32) {
        self.point(cx + x, cy + y);
        self.point(cx - x, cy + y);
        self.point(cx + x, cy - y);
        self.point(cx - x, cy - y);
        self.point(cx + y, cy + x);
        self.point(cx - y, cy + x);
        self.point(cx + y, cy - x);
        self.point(cx - y, cy - x);
    }

    // -----------------------------------------------------------------------
    // Metaball Field Rendering (requires visual-fx feature)
    // -----------------------------------------------------------------------

    /// Render a metaball field to the painter at sub-pixel resolution.
    ///
    /// This is a low-level method that accepts a custom color function. For a
    /// higher-level API with theme integration and animation support, see
    /// [`crate::visual_fx::effects::canvas_adapters::MetaballsCanvasAdapter`].
    ///
    /// This method uses the shared sampling API from [`crate::visual_fx::effects::sampling`]
    /// to render metaballs with sub-pixel precision using the canvas's resolution mode.
    ///
    /// # Arguments
    ///
    /// - `sampler`: A `MetaballFieldSampler` containing ball positions and radii
    /// - `threshold`: Field intensity for full color (typically 1.0)
    /// - `glow_threshold`: Field intensity where glow begins (typically 0.6)
    /// - `quality`: Quality level affecting how many balls contribute
    /// - `color_fn`: Function mapping (hue, intensity) to a color
    ///
    /// # Coordinate Mapping
    ///
    /// Sub-pixel coordinates are mapped to normalized `[0.0, 1.0]` space using
    /// [`cell_to_normalized`](crate::visual_fx::effects::sampling::cell_to_normalized),
    /// ensuring consistent sampling regardless of canvas resolution.
    ///
    /// # Performance
    ///
    /// - Allocation-free in steady state (after initial Painter setup)
    /// - O(width × height × balls) complexity
    /// - Quality parameter allows graceful degradation
    ///
    /// # Example
    ///
    /// ```ignore
    /// use ftui_extras::canvas::{Painter, Mode};
    /// use ftui_extras::visual_fx::effects::sampling::{MetaballFieldSampler, BallState};
    /// use ftui_extras::visual_fx::FxQuality;
    /// use ftui_render::cell::PackedRgba;
    ///
    /// let balls = vec![
    ///     BallState { x: 0.3, y: 0.5, r2: 0.04, hue: 0.0 },
    ///     BallState { x: 0.7, y: 0.5, r2: 0.04, hue: 0.5 },
    /// ];
    /// let sampler = MetaballFieldSampler::new(balls);
    ///
    /// let mut painter = Painter::for_area(area, Mode::Braille);
    /// painter.render_metaball_field(
    ///     &sampler,
    ///     1.0,  // threshold
    ///     0.6,  // glow_threshold
    ///     FxQuality::Full,
    ///     |hue, intensity| {
    ///         let r = (hue * 255.0) as u8;
    ///         let a = (intensity * 255.0) as u8;
    ///         PackedRgba::rgba(r, 100, 200, a)
    ///     },
    /// );
    /// ```
    #[cfg(feature = "visual-fx")]
    pub fn render_metaball_field<F>(
        &mut self,
        sampler: &crate::visual_fx::effects::sampling::MetaballFieldSampler,
        threshold: f64,
        glow_threshold: f64,
        quality: crate::visual_fx::FxQuality,
        color_fn: F,
    ) where
        F: Fn(f64, f64) -> PackedRgba,
    {
        use crate::visual_fx::effects::sampling::cell_to_normalized;

        if !quality.is_enabled() || self.width == 0 || self.height == 0 {
            return;
        }

        let threshold = threshold.max(glow_threshold + 0.0001);

        for py in 0..self.height {
            let ny = cell_to_normalized(py, self.height);
            for px in 0..self.width {
                let nx = cell_to_normalized(px, self.width);

                let (field_sum, avg_hue) = sampler.sample_field(nx, ny, quality);

                if field_sum > glow_threshold {
                    let intensity = if field_sum >= threshold {
                        1.0
                    } else {
                        (field_sum - glow_threshold) / (threshold - glow_threshold)
                    };

                    let color = color_fn(avg_hue, intensity);
                    self.point_colored_in_bounds(px as usize, py as usize, color);
                }
            }
        }
    }

    /// Get the sub-pixel dimensions.
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Current backing buffer length (pixels).
    pub fn buffer_len(&self) -> usize {
        self.pixels.len()
    }

    /// Get the terminal cell dimensions needed to display this painter.
    pub fn cell_size(&self) -> (u16, u16) {
        let cols = self.mode.cols_per_cell();
        let rows = self.mode.rows_per_cell();
        (self.width.div_ceil(cols), self.height.div_ceil(rows))
    }

    /// Check if a pixel is set.
    pub fn get(&self, x: i32, y: i32) -> bool {
        let xu = x as u32;
        let yu = y as u32;
        if xu >= self.width_u32 || yu >= self.height_u32 {
            return false;
        }
        if self.is_full_coverage_current() {
            return true;
        }
        let idx = yu as usize * self.width_usize + xu as usize;
        self.pixels[idx] == self.generation
    }

    #[inline]
    fn is_full_coverage_current(&self) -> bool {
        self.full_coverage_generation == self.generation
    }

    #[inline]
    fn index(&self, x: i32, y: i32) -> Option<usize> {
        let xu = x as u32;
        let yu = y as u32;
        if xu >= self.width_u32 || yu >= self.height_u32 {
            return None;
        }
        Some(yu as usize * self.width_usize + xu as usize)
    }

    /// Render this painter's pixels into a cell grid.
    pub(crate) fn render_to_buffer(&self, area: Rect, buf: &mut Buffer, style: Style) {
        let deg = buf.degradation;
        if !deg.render_decorative() {
            return;
        }
        let use_unicode = deg.use_unicode_borders();
        let apply_styling = deg.apply_styling();

        let cols = self.mode.cols_per_cell() as i32;
        let rows = self.mode.rows_per_cell() as i32;

        let cell_cols = area
            .width
            .min(self.width.div_ceil(self.mode.cols_per_cell()));
        let cell_rows = area
            .height
            .min(self.height.div_ceil(self.mode.rows_per_cell()));

        for cy in 0..cell_rows as i32 {
            for cx in 0..cell_cols as i32 {
                let px_x = cx * cols;
                let px_y = cy * rows;

                let (ch, fg_color, bg_color) = match self.mode {
                    Mode::Braille => self.braille_cell(px_x, px_y),
                    Mode::Block => self.block_cell(px_x, px_y),
                    Mode::HalfBlock => self.halfblock_cell(px_x, px_y),
                };

                if ch == ' ' {
                    continue;
                }

                let ch = if use_unicode { ch } else { '#' };
                let mut cell = Cell::from_char(ch);
                if apply_styling {
                    if let Some(fg) = style.fg {
                        cell.fg = fg;
                    }
                    if let Some(bg) = style.bg {
                        cell.bg = bg;
                    }
                    // Per-pixel color overrides base style
                    if let Some(c) = fg_color {
                        cell.fg = c;
                    }
                    if let Some(c) = bg_color {
                        cell.bg = c;
                    }
                }

                buf.set_fast(
                    area.x.saturating_add(cx as u16),
                    area.y.saturating_add(cy as u16),
                    cell,
                );
            }
        }
    }

    /// Render this painter's pixels while skipping an absolute terminal-cell rectangle.
    pub(crate) fn render_to_buffer_excluding(
        &self,
        area: Rect,
        buf: &mut Buffer,
        style: Style,
        exclude: Rect,
    ) {
        let deg = buf.degradation;
        if !deg.render_decorative() {
            return;
        }
        let Some(exclude) = exclude.intersection_opt(&area) else {
            self.render_to_buffer(area, buf, style);
            return;
        };
        if exclude.is_empty() {
            self.render_to_buffer(area, buf, style);
            return;
        }
        let exclude = Rect::new(
            exclude.x.saturating_sub(area.x),
            exclude.y.saturating_sub(area.y),
            exclude.width,
            exclude.height,
        );

        let use_unicode = deg.use_unicode_borders();
        let apply_styling = deg.apply_styling();

        let cols = self.mode.cols_per_cell() as i32;
        let rows = self.mode.rows_per_cell() as i32;

        let cell_cols = area
            .width
            .min(self.width.div_ceil(self.mode.cols_per_cell()));
        let cell_rows = area
            .height
            .min(self.height.div_ceil(self.mode.rows_per_cell()));

        for cy in 0..cell_rows as i32 {
            for cx in 0..cell_cols as i32 {
                if exclude.contains(cx as u16, cy as u16) {
                    continue;
                }

                let px_x = cx * cols;
                let px_y = cy * rows;

                let (ch, fg_color, bg_color) = match self.mode {
                    Mode::Braille => self.braille_cell(px_x, px_y),
                    Mode::Block => self.block_cell(px_x, px_y),
                    Mode::HalfBlock => self.halfblock_cell(px_x, px_y),
                };

                if ch == ' ' {
                    continue;
                }

                let ch = if use_unicode { ch } else { '#' };
                let mut cell = Cell::from_char(ch);
                if apply_styling {
                    if let Some(fg) = style.fg {
                        cell.fg = fg;
                    }
                    if let Some(bg) = style.bg {
                        cell.bg = bg;
                    }
                    if let Some(c) = fg_color {
                        cell.fg = c;
                    }
                    if let Some(c) = bg_color {
                        cell.bg = c;
                    }
                }

                buf.set_fast(
                    area.x.saturating_add(cx as u16),
                    area.y.saturating_add(cy as u16),
                    cell,
                );
            }
        }
    }

    /// Compute the Braille character for a 2×4 sub-pixel block.
    fn braille_cell(&self, px_x: i32, px_y: i32) -> (char, Option<PackedRgba>, Option<PackedRgba>) {
        // Braille dot numbering to bit mapping:
        // dot 1 (0,0) = bit 0    dot 4 (1,0) = bit 3
        // dot 2 (0,1) = bit 1    dot 5 (1,1) = bit 4
        // dot 3 (0,2) = bit 2    dot 6 (1,2) = bit 5
        // dot 7 (0,3) = bit 6    dot 8 (1,3) = bit 7
        const DOT_BITS: [[u8; 4]; 2] = [
            [0, 1, 2, 6], // column 0: dots 1,2,3,7
            [3, 4, 5, 7], // column 1: dots 4,5,6,8
        ];

        let mut bits: u8 = 0;
        let mut first_color: Option<PackedRgba> = None;
        let full_coverage = self.is_full_coverage_current();

        if full_coverage
            && px_x >= 0
            && px_y >= 0
            && px_x + 1 < self.width_i32
            && px_y + 3 < self.height_i32
        {
            let width = self.width_usize;
            let base = px_y as usize * width + px_x as usize;
            'scan_colors: for col in 0..2 {
                for row in 0..4 {
                    let idx = base + row * width + col;
                    if let Some(c) = self.colors[idx] {
                        first_color = Some(c);
                        break 'scan_colors;
                    }
                }
            }
            return ('\u{28FF}', first_color, None);
        }

        if full_coverage {
            // Full-coverage edge path: any in-bounds subpixel is on.
            for (col, col_bits) in DOT_BITS.iter().enumerate() {
                for (row, bit) in col_bits.iter().enumerate() {
                    let x = px_x + col as i32;
                    let y = px_y + row as i32;
                    if let Some(idx) = self.index(x, y) {
                        bits |= 1 << *bit;
                        if first_color.is_none() {
                            first_color = self.colors[idx];
                        }
                    }
                }
            }
        } else {
            // Fast path: avoid per-subpixel bounds checks when the full 2x4 block is in-bounds.
            // This matters for dense canvases (e.g., VFX plasma) where we sample every subpixel.
            if px_x >= 0 && px_y >= 0 && px_x + 1 < self.width_i32 && px_y + 3 < self.height_i32 {
                let width = self.width_usize;
                let base = px_y as usize * width + px_x as usize;
                for (col, col_bits) in DOT_BITS.iter().enumerate() {
                    for (row, bit) in col_bits.iter().enumerate() {
                        let idx = base + row * width + col;
                        if self.pixels[idx] == self.generation {
                            bits |= 1 << *bit;
                            if first_color.is_none() {
                                first_color = self.colors[idx];
                            }
                        }
                    }
                }
            } else {
                // Slow path: partial cells at edges and any out-of-bounds blocks.
                for (col, col_bits) in DOT_BITS.iter().enumerate() {
                    for (row, bit) in col_bits.iter().enumerate() {
                        let x = px_x + col as i32;
                        let y = px_y + row as i32;
                        if let Some(idx) = self.index(x, y)
                            && self.pixels[idx] == self.generation
                        {
                            bits |= 1 << *bit;
                            if first_color.is_none() {
                                first_color = self.colors[idx];
                            }
                        }
                    }
                }
            }
        }

        if bits == 0 {
            (' ', None, None)
        } else {
            // Braille patterns start at U+2800
            let ch = char::from_u32(0x2800 + bits as u32).unwrap_or(' ');
            (ch, first_color, None)
        }
    }

    /// Compute the block character for a 2×2 sub-pixel block.
    ///
    /// When all four sub-pixels are set with distinct colors, partitions them
    /// into the minimum-error 2-color quadrant glyph (`fg` + `bg`) so dense
    /// full-color canvases preserve 2×2 sub-pixel sharpness instead of
    /// collapsing to a single-color `'█'`.
    fn block_cell(&self, px_x: i32, px_y: i32) -> (char, Option<PackedRgba>, Option<PackedRgba>) {
        let (raw_tl, raw_tr, raw_bl, raw_br, c0, c1, c2, c3) =
            if px_x >= 0 && px_y >= 0 && px_x + 1 < self.width_i32 && px_y + 1 < self.height_i32 {
                let w = self.width_usize;
                let row0 = px_y as usize * w + px_x as usize;
                let row1 = row0 + w;
                if self.is_full_coverage_current() {
                    (
                        true,
                        true,
                        true,
                        true,
                        self.colors[row0],
                        self.colors[row0 + 1],
                        self.colors[row1],
                        self.colors[row1 + 1],
                    )
                } else {
                    let g = self.generation;
                    let tl = self.pixels[row0] == g;
                    let tr = self.pixels[row0 + 1] == g;
                    let bl = self.pixels[row1] == g;
                    let br = self.pixels[row1 + 1] == g;
                    (
                        tl,
                        tr,
                        bl,
                        br,
                        if tl { self.colors[row0] } else { None },
                        if tr { self.colors[row0 + 1] } else { None },
                        if bl { self.colors[row1] } else { None },
                        if br { self.colors[row1 + 1] } else { None },
                    )
                }
            } else {
                let tl = self.get(px_x, px_y);
                let tr = self.get(px_x + 1, px_y);
                let bl = self.get(px_x, px_y + 1);
                let br = self.get(px_x + 1, px_y + 1);
                (
                    tl,
                    tr,
                    bl,
                    br,
                    if tl { self.color_at(px_x, px_y) } else { None },
                    if tr {
                        self.color_at(px_x + 1, px_y)
                    } else {
                        None
                    },
                    if bl {
                        self.color_at(px_x, px_y + 1)
                    } else {
                        None
                    },
                    if br {
                        self.color_at(px_x + 1, px_y + 1)
                    } else {
                        None
                    },
                )
            };

        // Fully transparent subpixels (`alpha == 0`) behave as unlit so background
        // transparency shows through instead of emitting SGR 39 default foreground.
        let tl = raw_tl && !c0.is_some_and(|c| c.a() == 0);
        let tr = raw_tr && !c1.is_some_and(|c| c.a() == 0);
        let bl = raw_bl && !c2.is_some_and(|c| c.a() == 0);
        let br = raw_br && !c3.is_some_and(|c| c.a() == 0);

        if tl
            && tr
            && bl
            && br
            && let (Some(c0), Some(c1), Some(c2), Some(c3)) = (c0, c1, c2, c3)
        {
            if c0 != c1 || c0 != c2 || c0 != c3 {
                return Self::quantize_quadrant([c0, c1, c2, c3]);
            }
            return ('█', Some(c0), None);
        }

        let first_color = if tl { c0 } else { None }
            .or(if tr { c1 } else { None })
            .or(if bl { c2 } else { None })
            .or(if br { c3 } else { None });

        let ch = match (tl, tr, bl, br) {
            (false, false, false, false) => ' ',
            (true, false, false, false) => '▘',
            (false, true, false, false) => '▝',
            (true, true, false, false) => '▀',
            (false, false, true, false) => '▖',
            (true, false, true, false) => '▌',
            (false, true, true, false) => '▞',
            (true, true, true, false) => '▛',
            (false, false, false, true) => '▗',
            (true, false, false, true) => '▚',
            (false, true, false, true) => '▐',
            (true, true, false, true) => '▜',
            (false, false, true, true) => '▄',
            (true, false, true, true) => '▙',
            (false, true, true, true) => '▟',
            (true, true, true, true) => '█',
        };

        (ch, first_color, None)
    }

    /// Optimal 2-color quantization for a fully covered 2×2 RGB quadrant.
    ///
    /// Evaluates all 7 non-trivial bipartitions using exact integer SSE
    /// (`6 * SSE`, avoiding divisions) and emits the best quadrant glyph with
    /// exact cluster mean `fg` and `bg` colors.
    #[inline]
    fn quantize_quadrant(c: [PackedRgba; 4]) -> (char, Option<PackedRgba>, Option<PackedRgba>) {
        #[inline]
        fn dist2(a: PackedRgba, b: PackedRgba) -> u32 {
            let dr = i32::from(a.r()) - i32::from(b.r());
            let dg = i32::from(a.g()) - i32::from(b.g());
            let db = i32::from(a.b()) - i32::from(b.b());
            let da = i32::from(a.a()) - i32::from(b.a());
            // Perceptually weighted squared distance (2:4:1 red:green:blue + 2 alpha).
            (2 * dr * dr + 4 * dg * dg + db * db + 2 * da * da) as u32
        }

        #[inline]
        fn avg2(a: PackedRgba, b: PackedRgba) -> PackedRgba {
            PackedRgba::rgba(
                (u16::from(a.r()) + u16::from(b.r())).div_ceil(2) as u8,
                (u16::from(a.g()) + u16::from(b.g())).div_ceil(2) as u8,
                (u16::from(a.b()) + u16::from(b.b())).div_ceil(2) as u8,
                (u16::from(a.a()) + u16::from(b.a())).div_ceil(2) as u8,
            )
        }

        #[inline]
        fn avg3(a: PackedRgba, b: PackedRgba, d: PackedRgba) -> PackedRgba {
            PackedRgba::rgba(
                ((u16::from(a.r()) + u16::from(b.r()) + u16::from(d.r()) + 1) / 3) as u8,
                ((u16::from(a.g()) + u16::from(b.g()) + u16::from(d.g()) + 1) / 3) as u8,
                ((u16::from(a.b()) + u16::from(b.b()) + u16::from(d.b()) + 1) / 3) as u8,
                ((u16::from(a.a()) + u16::from(b.a()) + u16::from(d.a()) + 1) / 3) as u8,
            )
        }

        let d01 = dist2(c[0], c[1]);
        let d02 = dist2(c[0], c[2]);
        let d03 = dist2(c[0], c[3]);
        let d12 = dist2(c[1], c[2]);
        let d13 = dist2(c[1], c[3]);
        let d23 = dist2(c[2], c[3]);

        // 7 partitions: (6 * SSE, partition_id).
        // 0: {0} vs {1,2,3} ('▘')
        // 1: {1} vs {0,2,3} ('▝')
        // 2: {2} vs {0,1,3} ('▖')
        // 3: {3} vs {0,1,2} ('▗')
        // 4: {0,1} vs {2,3} ('▀')
        // 5: {0,2} vs {1,3} ('▌')
        // 6: {0,3} vs {1,2} ('▚')
        let costs = [
            2 * (d12 + d13 + d23),
            2 * (d02 + d03 + d23),
            2 * (d01 + d03 + d13),
            2 * (d01 + d02 + d12),
            3 * (d01 + d23),
            3 * (d02 + d13),
            3 * (d03 + d12),
        ];

        let mut best_idx = 0usize;
        let mut best_cost = costs[0];
        for (i, &cost) in costs.iter().enumerate().skip(1) {
            if cost < best_cost {
                best_cost = cost;
                best_idx = i;
            }
        }

        match best_idx {
            0 => ('▘', Some(c[0]), Some(avg3(c[1], c[2], c[3]))),
            1 => ('▝', Some(c[1]), Some(avg3(c[0], c[2], c[3]))),
            2 => ('▖', Some(c[2]), Some(avg3(c[0], c[1], c[3]))),
            3 => ('▗', Some(c[3]), Some(avg3(c[0], c[1], c[2]))),
            4 => ('▀', Some(avg2(c[0], c[1])), Some(avg2(c[2], c[3]))),
            5 => ('▌', Some(avg2(c[0], c[2])), Some(avg2(c[1], c[3]))),
            _ => ('▚', Some(avg2(c[0], c[3])), Some(avg2(c[1], c[2]))),
        }
    }

    /// Compute the half-block character for a 1×2 sub-pixel block.
    fn halfblock_cell(
        &self,
        px_x: i32,
        px_y: i32,
    ) -> (char, Option<PackedRgba>, Option<PackedRgba>) {
        let top = self.get(px_x, px_y);
        let bot = self.get(px_x, px_y + 1);
        let top_color = self.color_at(px_x, px_y);
        let bot_color = self.color_at(px_x, px_y + 1);

        match (top, bot) {
            (false, false) => (' ', None, None),
            (true, false) => ('▀', top_color, None),
            (false, true) => ('▄', bot_color, None),
            (true, true) => ('▀', top_color, bot_color),
        }
    }

    fn color_at(&self, x: i32, y: i32) -> Option<PackedRgba> {
        if self.get(x, y)
            && let Some(idx) = self.index(x, y)
        {
            return self.colors[idx];
        }
        None
    }
}

fn point_in_convex_polygon(x: i32, y: i32, points: &[(i32, i32)]) -> bool {
    let mut sign: i64 = 0;
    let len = points.len();
    for i in 0..len {
        let (x0, y0) = points[i];
        let (x1, y1) = points[(i + 1) % len];
        let cross = i64::from(x - x0) * i64::from(y1 - y0) - i64::from(y - y0) * i64::from(x1 - x0);
        if cross == 0 {
            continue;
        }
        let s = cross.signum();
        if sign == 0 {
            sign = s;
        } else if sign != s {
            return false;
        }
    }
    true
}

/// Canvas widget that renders a [`Painter`]'s pixel buffer.
#[derive(Debug, Clone)]
pub struct Canvas {
    painter: Painter,
    style: Style,
    aria_label: Option<String>,
}

/// Canvas widget that renders a borrowed [`Painter`] without cloning.
#[derive(Debug, Clone)]
pub struct CanvasRef<'a> {
    painter: &'a Painter,
    style: Style,
    aria_label: Option<&'a str>,
}

impl Canvas {
    /// Create a canvas from a painter.
    pub fn from_painter(painter: &Painter) -> Self {
        Self {
            painter: painter.clone(),
            style: Style::new(),
            aria_label: None,
        }
    }

    /// Create a canvas that borrows a painter (no allocations).
    pub fn from_painter_ref(painter: &Painter) -> CanvasRef<'_> {
        CanvasRef {
            painter,
            style: Style::new(),
            aria_label: None,
        }
    }

    /// Set the base style (foreground color for lit pixels, background for unlit).
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set an accessible label for screen readers.
    #[must_use]
    pub fn aria_label(mut self, label: impl Into<String>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

impl<'a> CanvasRef<'a> {
    /// Create a canvas reference from a painter.
    pub fn from_painter(painter: &'a Painter) -> Self {
        Self {
            painter,
            style: Style::new(),
            aria_label: None,
        }
    }

    /// Set the base style (foreground color for lit pixels, background for unlit).
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set an accessible label for screen readers.
    #[must_use]
    pub fn aria_label(mut self, label: &'a str) -> Self {
        self.aria_label = Some(label);
        self
    }

    /// Render while skipping an absolute terminal-cell rectangle.
    pub fn render_excluding(&self, area: Rect, frame: &mut Frame, exclude: Rect) {
        if area.is_empty() || !frame.buffer.degradation.render_decorative() {
            return;
        }
        self.painter
            .render_to_buffer_excluding(area, &mut frame.buffer, self.style, exclude);
        push_canvas_a11y(self.aria_label, area, frame);
    }
}

fn push_canvas_a11y(aria_label: Option<&str>, area: Rect, frame: &mut Frame) {
    if !frame.a11y_enabled() {
        return;
    }
    let Some(label) = aria_label else {
        return;
    };
    let bounds = area.intersection(&frame.buffer.current_scissor());
    if bounds.is_empty() {
        return;
    }
    use ftui_a11y::node::{A11yNodeInfo, A11yRole};
    frame.push_a11y(
        A11yNodeInfo::new(
            A11yNodeInfo::stable_id_for(A11yRole::Label, area),
            A11yRole::Label,
            bounds,
        )
        .with_name(label)
        .with_description(format!("{}x{} canvas", bounds.width, bounds.height)),
    );
}

impl Widget for Canvas {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() || !frame.buffer.degradation.render_decorative() {
            return;
        }
        self.painter
            .render_to_buffer(area, &mut frame.buffer, self.style);
        push_canvas_a11y(self.aria_label.as_deref(), area, frame);
    }

    fn is_essential(&self) -> bool {
        false
    }
}

impl Widget for CanvasRef<'_> {
    fn render(&self, area: Rect, frame: &mut Frame) {
        if area.is_empty() || !frame.buffer.degradation.render_decorative() {
            return;
        }
        self.painter
            .render_to_buffer(area, &mut frame.buffer, self.style);
        push_canvas_a11y(self.aria_label, area, frame);
    }

    fn is_essential(&self) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;

    #[test]
    fn mode_dimensions() {
        assert_eq!(Mode::Braille.cols_per_cell(), 2);
        assert_eq!(Mode::Braille.rows_per_cell(), 4);
        assert_eq!(Mode::Block.cols_per_cell(), 2);
        assert_eq!(Mode::Block.rows_per_cell(), 2);
        assert_eq!(Mode::HalfBlock.cols_per_cell(), 1);
        assert_eq!(Mode::HalfBlock.rows_per_cell(), 2);
    }

    #[test]
    fn painter_point_and_get() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        assert!(!p.get(5, 5));
        p.point(5, 5);
        assert!(p.get(5, 5));
    }

    #[test]
    fn painter_out_of_bounds() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.point(-1, 0);
        p.point(0, -1);
        p.point(10, 0);
        p.point(0, 10);
        assert!(!p.get(-1, 0));
        assert!(!p.get(10, 0));
    }

    #[test]
    fn bresenham_horizontal() {
        let mut p = Painter::new(10, 5, Mode::Braille);
        p.line(0, 2, 9, 2);
        for x in 0..10 {
            assert!(p.get(x, 2), "pixel ({x}, 2) should be set");
        }
    }

    #[test]
    fn bresenham_vertical() {
        let mut p = Painter::new(5, 10, Mode::Braille);
        p.line(2, 0, 2, 9);
        for y in 0..10 {
            assert!(p.get(2, y), "pixel (2, {y}) should be set");
        }
    }

    #[test]
    fn bresenham_diagonal() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.line(0, 0, 9, 9);
        for i in 0..10 {
            assert!(p.get(i, i), "pixel ({i}, {i}) should be set");
        }
    }

    #[test]
    fn bresenham_reversed() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.line(9, 9, 0, 0);
        for i in 0..10 {
            assert!(p.get(i, i), "pixel ({i}, {i}) should be set");
        }
    }

    #[test]
    fn bresenham_single_point() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.line(5, 5, 5, 5);
        assert!(p.get(5, 5));
    }

    #[test]
    fn bresenham_clips_extreme_coordinates() {
        let mut p = Painter::new(16, 16, Mode::Braille);
        p.line(i32::MIN, i32::MIN, i32::MAX, i32::MAX);

        // Clipped diagonal should still touch both corners.
        assert!(p.get(0, 0));
        assert!(p.get(15, 15));
    }

    #[test]
    fn bresenham_rejects_fully_outside_extremes() {
        let mut p = Painter::new(16, 16, Mode::Braille);
        p.line(i32::MIN, 1000, i32::MAX, 1000);

        // Horizontal line far below canvas should clip out entirely.
        for y in 0..16 {
            for x in 0..16 {
                assert!(!p.get(x, y), "canvas should remain unchanged");
            }
        }
    }

    #[test]
    fn rect_outline() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.rect(2, 2, 4, 3);
        // Top edge
        for x in 2..6 {
            assert!(p.get(x, 2), "top ({x}, 2)");
        }
        // Bottom edge
        for x in 2..6 {
            assert!(p.get(x, 4), "bottom ({x}, 4)");
        }
        // Left edge
        for y in 2..5 {
            assert!(p.get(2, y), "left (2, {y})");
        }
        // Right edge
        for y in 2..5 {
            assert!(p.get(5, y), "right (5, {y})");
        }
        // Interior should be empty
        assert!(!p.get(3, 3));
        assert!(!p.get(4, 3));
    }

    #[test]
    fn rect_filled() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.rect_filled(1, 1, 3, 3);
        for y in 1..4 {
            for x in 1..4 {
                assert!(p.get(x, y), "({x}, {y}) should be filled");
            }
        }
        assert!(!p.get(0, 0));
        assert!(!p.get(4, 4));
    }

    #[test]
    fn circle_basic() {
        let mut p = Painter::new(20, 20, Mode::Braille);
        p.circle(10, 10, 5);
        assert!(p.get(15, 10)); // rightmost
        assert!(p.get(5, 10)); // leftmost
        assert!(p.get(10, 5)); // topmost
        assert!(p.get(10, 15)); // bottommost
        assert!(!p.get(10, 10)); // center empty (outline only)
    }

    #[test]
    fn circle_zero_radius() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.circle(5, 5, 0);
        assert!(p.get(5, 5));
    }

    #[test]
    fn braille_empty_cell() {
        let p = Painter::new(2, 4, Mode::Braille);
        let (ch, _, _) = p.braille_cell(0, 0);
        assert_eq!(ch, ' ');
    }

    #[test]
    fn braille_single_dot() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        p.point(0, 0); // dot 1 = bit 0
        let (ch, _, _) = p.braille_cell(0, 0);
        assert_eq!(ch, '\u{2801}');
    }

    #[test]
    fn braille_all_dots() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        for y in 0..4 {
            for x in 0..2 {
                p.point(x, y);
            }
        }
        let (ch, _, _) = p.braille_cell(0, 0);
        assert_eq!(ch, '\u{28FF}');
    }

    #[test]
    fn full_coverage_marks_pixels_on() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        p.mark_full_coverage();

        let (ch, _, _) = p.braille_cell(0, 0);
        assert_eq!(ch, '\u{28FF}');
        assert!(p.get(0, 0));
        assert!(p.get(1, 3));
        assert!(!p.get(2, 0));
    }

    #[test]
    fn full_coverage_partial_braille_cell_respects_bounds() {
        let mut p = Painter::new(1, 1, Mode::Braille);
        p.mark_full_coverage();

        let (ch, _, _) = p.braille_cell(0, 0);
        // Only (0,0) exists in-bounds, so only dot 1 should be set.
        assert_eq!(ch, '\u{2801}');
    }

    #[test]
    fn block_quadrants() {
        let mut p = Painter::new(2, 2, Mode::Block);
        p.point(0, 0);
        assert_eq!(p.block_cell(0, 0).0, '▘');

        p.point(1, 0);
        assert_eq!(p.block_cell(0, 0).0, '▀');

        p.point(0, 1);
        p.point(1, 1);
        assert_eq!(p.block_cell(0, 0).0, '█');
    }

    #[test]
    fn halfblock_combinations() {
        let mut p = Painter::new(1, 2, Mode::HalfBlock);
        assert_eq!(p.halfblock_cell(0, 0).0, ' ');

        p.point(0, 0);
        assert_eq!(p.halfblock_cell(0, 0).0, '▀');

        p.clear();
        p.point(0, 1);
        assert_eq!(p.halfblock_cell(0, 0).0, '▄');

        p.point(0, 0);
        assert_eq!(p.halfblock_cell(0, 0).0, '▀');
    }

    #[test]
    fn canvas_renders_to_buffer() {
        let mut painter = Painter::new(4, 8, Mode::Braille);
        for y in 0..4 {
            for x in 0..2 {
                painter.point(x, y);
            }
        }

        let canvas = Canvas::from_painter(&painter);
        let area = Rect::new(0, 0, 2, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 2, &mut pool);
        canvas.render(area, &mut frame);

        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('\u{28FF}'));
    }

    #[test]
    fn canvas_empty_area_noop() {
        let painter = Painter::new(4, 8, Mode::Braille);
        let canvas = Canvas::from_painter(&painter);
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        canvas.render(area, &mut frame);
    }

    #[test]
    fn painter_for_area() {
        let area = Rect::new(0, 0, 10, 5);
        let p = Painter::for_area(area, Mode::Braille);
        assert_eq!(p.size(), (20, 20));
        assert_eq!(p.cell_size(), (10, 5));
    }

    #[test]
    fn colored_point() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        let red = PackedRgba::rgb(255, 0, 0);
        p.point_colored(0, 0, red);
        assert!(p.get(0, 0));
        let (_, color, _) = p.braille_cell(0, 0);
        assert_eq!(color, Some(red));
    }

    #[test]
    fn colored_point_in_bounds() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        let blue = PackedRgba::rgb(0, 0, 255);
        p.point_colored_in_bounds(1, 3, blue);
        assert!(p.get(1, 3));
        let idx = p.index(1, 3).expect("index should exist");
        assert_eq!(p.colors[idx], Some(blue));
    }

    #[test]
    fn sparse_index_colored_point_matches_checked_index_path() {
        let mut checked = Painter::new(2, 4, Mode::Braille);
        let mut sparse = Painter::new(2, 4, Mode::Braille);
        let color = PackedRgba::rgb(20, 180, 220);
        let idx = checked.index(1, 2).expect("index should exist");

        checked.point_colored_at_index_in_bounds(idx, color);
        sparse.point_colored_sparse_at_index_in_bounds(idx, color);

        assert_eq!(checked.pixels, sparse.pixels);
        assert_eq!(checked.colors, sparse.colors);
        assert_eq!(checked.braille_cell(0, 0), sparse.braille_cell(0, 0));
    }

    #[test]
    #[should_panic(expected = "assertion failed")]
    fn colored_point_in_bounds_panics_on_out_of_bounds() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        let blue = PackedRgba::rgb(0, 0, 255);

        // This helper assumes callers already validated bounds.
        p.point_colored_in_bounds(2, 0, blue);
    }

    #[test]
    fn colored_line() {
        let mut p = Painter::new(10, 1, Mode::Braille);
        let blue = PackedRgba::rgb(0, 0, 255);
        p.line_colored(0, 0, 4, 0, Some(blue));
        assert!(p.get(0, 0));
        assert!(p.get(4, 0));
        if let Some(idx) = p.index(2, 0) {
            assert_eq!(p.colors[idx], Some(blue));
        }
    }

    #[test]
    fn clear_resets_all() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.point_colored(5, 5, PackedRgba::rgb(255, 0, 0));
        p.line(0, 0, 9, 9);
        p.clear();
        for y in 0..10 {
            for x in 0..10 {
                assert!(!p.get(x, y));
            }
        }
    }

    #[test]
    fn clear_resets_full_coverage() {
        let mut p = Painter::new(2, 4, Mode::Braille);
        p.mark_full_coverage();
        assert!(p.get(1, 3));

        p.clear();

        assert!(!p.get(0, 0));
        let (ch, _, _) = p.braille_cell(0, 0);
        assert_eq!(ch, ' ');
    }

    #[test]
    fn cell_size_rounds_up() {
        let p = Painter::new(3, 5, Mode::Braille);
        assert_eq!(p.cell_size(), (2, 2));
    }

    // --- Additional edge case tests (bd-rlzf3) ---

    #[test]
    fn mode_default_is_braille() {
        assert_eq!(Mode::default(), Mode::Braille);
    }

    #[test]
    fn ensure_size_grow_only() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        let initial_cap = p.pixels.capacity();

        // Grow
        p.ensure_size(20, 20, Mode::Braille);
        assert_eq!(p.size(), (20, 20));
        assert!(p.pixels.len() >= 400);

        // "Shrink" — logical size changes but buffer doesn't shrink
        p.ensure_size(5, 5, Mode::Braille);
        assert_eq!(p.size(), (5, 5));
        assert!(
            p.pixels.capacity() >= initial_cap,
            "buffer should not shrink"
        );
    }

    #[test]
    fn ensure_for_area_sets_correct_dimensions() {
        let mut p = Painter::new(1, 1, Mode::Braille);
        let area = Rect::new(0, 0, 10, 5);
        p.ensure_for_area(area, Mode::Braille);
        assert_eq!(p.size(), (20, 20)); // 10*2, 5*4
    }

    #[test]
    fn buffer_len_matches_dimensions() {
        let p = Painter::new(10, 20, Mode::Braille);
        assert_eq!(p.buffer_len(), 200);
    }

    #[test]
    fn polygon_filled_fewer_than_3_points_noop() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.polygon_filled(&[]);
        p.polygon_filled(&[(5, 5)]);
        p.polygon_filled(&[(0, 0), (5, 5)]);
        // None of these should set any pixels
        for y in 0..10 {
            for x in 0..10 {
                assert!(!p.get(x, y));
            }
        }
    }

    #[test]
    fn polygon_filled_triangle() {
        let mut p = Painter::new(20, 20, Mode::Braille);
        p.polygon_filled(&[(10, 0), (0, 19), (19, 19)]);
        // Interior point should be filled
        assert!(p.get(10, 10));
        // Top vertex should be filled
        assert!(p.get(10, 0));
    }

    #[test]
    fn point_in_convex_polygon_inside() {
        let tri = [(0, 0), (10, 0), (5, 10)];
        assert!(point_in_convex_polygon(5, 3, &tri));
    }

    #[test]
    fn point_in_convex_polygon_outside() {
        let tri = [(0, 0), (10, 0), (5, 10)];
        assert!(!point_in_convex_polygon(0, 10, &tri));
    }

    #[test]
    fn point_in_convex_polygon_on_edge() {
        let tri = [(0, 0), (10, 0), (5, 10)];
        // Point on an edge — cross product is 0, so it counts as inside
        assert!(point_in_convex_polygon(5, 0, &tri));
    }

    #[test]
    fn clear_generation_wraparound() {
        let mut p = Painter::new(4, 4, Mode::Braille);
        // Set generation close to MAX to trigger wraparound
        p.generation = u32::MAX;
        p.point(1, 1);
        assert!(p.get(1, 1));

        // Clear should handle the wraparound
        p.clear();
        assert!(!p.get(1, 1));
        assert_eq!(p.generation, 1); // reset to 1
    }

    #[test]
    fn set_color_at_index_in_bounds_works() {
        let mut p = Painter::new(4, 4, Mode::Braille);
        p.mark_full_coverage();
        let red = PackedRgba::rgb(255, 0, 0);
        p.set_color_at_index_in_bounds(5, red);
        assert_eq!(p.colors[5], Some(red));
    }

    #[test]
    fn point_colored_at_index_in_bounds_works() {
        let mut p = Painter::new(4, 4, Mode::Braille);
        let green = PackedRgba::rgb(0, 255, 0);
        p.point_colored_at_index_in_bounds(3, green);
        assert!(p.get(3, 0)); // index 3 = (3, 0) for width=4
        assert_eq!(p.colors[3], Some(green));
    }

    #[test]
    fn canvas_ref_renders() {
        let mut painter = Painter::new(4, 8, Mode::Braille);
        for y in 0..4 {
            for x in 0..2 {
                painter.point(x, y);
            }
        }

        let canvas_ref = CanvasRef::from_painter(&painter);
        let area = Rect::new(0, 0, 2, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 2, &mut pool);
        canvas_ref.render(area, &mut frame);

        let cell = frame.buffer.get(0, 0).unwrap();
        assert_eq!(cell.content.as_char(), Some('\u{28FF}'));
    }

    #[test]
    fn canvas_ref_render_excluding_skips_absolute_cells() {
        let mut painter = Painter::new(4, 8, Mode::Braille);
        for y in 0..8 {
            for x in 0..4 {
                painter.point(x, y);
            }
        }

        let canvas_ref = CanvasRef::from_painter(&painter);
        let area = Rect::new(0, 0, 2, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 2, &mut pool);
        canvas_ref.render_excluding(area, &mut frame, Rect::new(1, 0, 1, 2));

        assert_eq!(
            frame.buffer.get(0, 0).map(|cell| cell.content.as_char()),
            Some(Some('\u{28FF}'))
        );
        assert!(frame.buffer.get(1, 0).is_some_and(Cell::is_empty));
    }

    #[test]
    fn canvas_style_builder() {
        let painter = Painter::new(4, 8, Mode::Braille);
        let style = Style::new().fg(PackedRgba::rgb(255, 0, 0));
        let canvas = Canvas::from_painter(&painter).style(style);
        assert_eq!(canvas.style.fg, Some(PackedRgba::rgb(255, 0, 0)));
    }

    #[test]
    fn canvas_ref_style_builder() {
        let painter = Painter::new(4, 8, Mode::Braille);
        let style = Style::new().fg(PackedRgba::rgb(0, 255, 0));
        let canvas_ref = CanvasRef::from_painter(&painter).style(style);
        assert_eq!(canvas_ref.style.fg, Some(PackedRgba::rgb(0, 255, 0)));
    }

    #[test]
    fn rect_zero_dimensions_noop() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.rect(2, 2, 0, 5);
        p.rect(2, 2, 5, 0);
        p.rect(2, 2, -1, 5);
        for y in 0..10 {
            for x in 0..10 {
                assert!(!p.get(x, y));
            }
        }
    }

    #[test]
    fn circle_negative_radius_sets_center() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.circle(5, 5, -1);
        assert!(p.get(5, 5));
        // Adjacent should not be set
        assert!(!p.get(4, 5));
        assert!(!p.get(6, 5));
    }

    #[test]
    fn multiple_clear_cycles() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        for cycle in 0..5 {
            p.point(cycle, cycle);
            assert!(p.get(cycle, cycle));
            p.clear();
            assert!(!p.get(cycle, cycle), "cycle {cycle}: should be cleared");
        }
    }

    #[test]
    fn painter_clone() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        p.point(3, 3);
        let cloned = p.clone();
        assert!(cloned.get(3, 3));
        assert_eq!(p.size(), cloned.size());
    }

    #[test]
    fn painter_debug() {
        let p = Painter::new(4, 4, Mode::Braille);
        let dbg = format!("{p:?}");
        assert!(dbg.contains("Painter"));
    }

    #[test]
    fn canvas_debug() {
        let painter = Painter::new(4, 4, Mode::Braille);
        let canvas = Canvas::from_painter(&painter);
        let dbg = format!("{canvas:?}");
        assert!(dbg.contains("Canvas"));
    }

    #[test]
    fn block_all_16_combinations() {
        // Test all 16 possible 2x2 patterns
        let patterns: [(bool, bool, bool, bool, char); 16] = [
            (false, false, false, false, ' '),
            (true, false, false, false, '▘'),
            (false, true, false, false, '▝'),
            (true, true, false, false, '▀'),
            (false, false, true, false, '▖'),
            (true, false, true, false, '▌'),
            (false, true, true, false, '▞'),
            (true, true, true, false, '▛'),
            (false, false, false, true, '▗'),
            (true, false, false, true, '▚'),
            (false, true, false, true, '▐'),
            (true, true, false, true, '▜'),
            (false, false, true, true, '▄'),
            (true, false, true, true, '▙'),
            (false, true, true, true, '▟'),
            (true, true, true, true, '█'),
        ];

        for &(tl, tr, bl, br, expected) in &patterns {
            let mut p = Painter::new(2, 2, Mode::Block);
            if tl {
                p.point(0, 0);
            }
            if tr {
                p.point(1, 0);
            }
            if bl {
                p.point(0, 1);
            }
            if br {
                p.point(1, 1);
            }
            let (ch, _, _) = p.block_cell(0, 0);
            assert_eq!(
                ch, expected,
                "pattern tl={tl} tr={tr} bl={bl} br={br}: expected {expected:?}, got {ch:?}"
            );
        }
    }

    #[test]
    fn halfblock_both_colored() {
        let mut p = Painter::new(1, 2, Mode::HalfBlock);
        let red = PackedRgba::rgb(255, 0, 0);
        let blue = PackedRgba::rgb(0, 0, 255);
        p.point_colored(0, 0, red);
        p.point_colored(0, 1, blue);
        let (ch, fg, bg) = p.halfblock_cell(0, 0);
        assert_eq!(ch, '▀');
        assert_eq!(fg, Some(red));
        assert_eq!(bg, Some(blue));
    }

    #[test]
    fn block_cell_quantizes_multicolor_quadrants() {
        let red = PackedRgba::rgb(240, 20, 20);
        let blue = PackedRgba::rgb(20, 40, 240);

        // Vertical split: left column red, right column blue -> '▌'
        let mut p = Painter::new(2, 2, Mode::Block);
        p.point_colored(0, 0, red);
        p.point_colored(0, 1, red);
        p.point_colored(1, 0, blue);
        p.point_colored(1, 1, blue);
        assert_eq!(p.block_cell(0, 0), ('▌', Some(red), Some(blue)));

        // Horizontal split: top row red, bottom row blue -> '▀'
        p.point_colored(0, 0, red);
        p.point_colored(1, 0, red);
        p.point_colored(0, 1, blue);
        p.point_colored(1, 1, blue);
        assert_eq!(p.block_cell(0, 0), ('▀', Some(red), Some(blue)));

        // Single outlier quadrant: top-right red, rest blue -> '▝'
        p.point_colored(0, 0, blue);
        p.point_colored(1, 0, red);
        p.point_colored(0, 1, blue);
        p.point_colored(1, 1, blue);
        assert_eq!(p.block_cell(0, 0), ('▝', Some(red), Some(blue)));

        // Diagonal checkerboard: tl/br red, tr/bl blue -> '▚'
        p.point_colored(0, 0, red);
        p.point_colored(1, 0, blue);
        p.point_colored(0, 1, blue);
        p.point_colored(1, 1, red);
        assert_eq!(p.block_cell(0, 0), ('▚', Some(red), Some(blue)));

        // Uniform color stays solid '█' with bg=None
        p.point_colored(0, 0, red);
        p.point_colored(1, 0, red);
        p.point_colored(0, 1, red);
        p.point_colored(1, 1, red);
        assert_eq!(p.block_cell(0, 0), ('█', Some(red), None));
    }

    #[test]
    fn point_clears_stale_color() {
        let mut p = Painter::new(4, 4, Mode::Braille);
        let red = PackedRgba::rgb(255, 0, 0);
        p.point_colored(1, 1, red);
        assert_eq!(p.colors[p.index(1, 1).unwrap()], Some(red));

        // Setting an uncolored point should clear the color
        p.point(1, 1);
        assert_eq!(p.colors[p.index(1, 1).unwrap()], None);
    }

    #[test]
    fn cell_size_for_all_modes() {
        // Exact division
        let p_braille = Painter::new(20, 20, Mode::Braille);
        assert_eq!(p_braille.cell_size(), (10, 5)); // 20/2, 20/4

        let p_block = Painter::new(20, 20, Mode::Block);
        assert_eq!(p_block.cell_size(), (10, 10)); // 20/2, 20/2

        let p_half = Painter::new(20, 20, Mode::HalfBlock);
        assert_eq!(p_half.cell_size(), (20, 10)); // 20/1, 20/2
    }

    #[test]
    fn index_returns_none_for_out_of_bounds() {
        let p = Painter::new(10, 10, Mode::Braille);
        assert!(p.index(-1, 0).is_none());
        assert!(p.index(0, -1).is_none());
        assert!(p.index(10, 0).is_none());
        assert!(p.index(0, 10).is_none());
        assert!(p.index(5, 5).is_some());
    }

    // -----------------------------------------------------------------------
    // Metaball Canvas Adapter Tests (visual-fx feature)
    // -----------------------------------------------------------------------

    #[cfg(feature = "visual-fx")]
    mod metaball_adapter_tests {
        use super::*;
        use crate::visual_fx::FxQuality;
        use crate::visual_fx::effects::sampling::{BallState, MetaballFieldSampler};

        #[test]
        fn metaball_field_renders_pixels() {
            let balls = vec![BallState {
                x: 0.5,
                y: 0.5,
                r2: 0.04, // radius^2 = 0.04 -> radius = 0.2
                hue: 0.5,
            }];
            let sampler = MetaballFieldSampler::new(balls);

            let mut painter = Painter::new(20, 20, Mode::Braille);
            painter.render_metaball_field(
                &sampler,
                1.0,
                0.1,
                FxQuality::Full,
                |_hue, intensity| {
                    let c = (intensity * 255.0) as u8;
                    PackedRgba::rgb(c, c, c)
                },
            );

            // Center pixel should be set (ball is at center)
            assert!(painter.get(10, 10), "center pixel should be set");

            // Corners should be unset (too far from ball)
            assert!(!painter.get(0, 0), "corner should be unset");
            assert!(!painter.get(19, 19), "opposite corner should be unset");
        }

        #[test]
        fn metaball_field_respects_quality_off() {
            let balls = vec![BallState {
                x: 0.5,
                y: 0.5,
                r2: 0.25,
                hue: 0.0,
            }];
            let sampler = MetaballFieldSampler::new(balls);

            let mut painter = Painter::new(10, 10, Mode::Braille);
            painter
                .render_metaball_field(&sampler, 1.0, 0.0, FxQuality::Off, |_, _| PackedRgba::RED);

            // Nothing should be set when quality is Off
            for y in 0..10 {
                for x in 0..10 {
                    assert!(!painter.get(x, y), "no pixels should be set when off");
                }
            }
        }

        #[test]
        fn metaball_field_empty_painter_is_safe() {
            let sampler = MetaballFieldSampler::new(vec![]);

            let mut painter = Painter::new(0, 0, Mode::Braille);
            painter
                .render_metaball_field(&sampler, 1.0, 0.5, FxQuality::Full, |_, _| PackedRgba::RED);
            // Should not panic
        }

        #[test]
        fn metaball_field_colors_are_applied() {
            let balls = vec![BallState {
                x: 0.5,
                y: 0.5,
                r2: 0.25, // Large ball covering most of canvas
                hue: 0.3,
            }];
            let sampler = MetaballFieldSampler::new(balls);

            let expected_color = PackedRgba::rgb(255, 0, 0);
            let mut painter = Painter::new(4, 4, Mode::Braille);
            painter.render_metaball_field(
                &sampler,
                0.1, // Low threshold - most pixels should be set
                0.0,
                FxQuality::Full,
                |_, _| expected_color,
            );

            // At least the center should have color
            if let Some(idx) = painter.index(2, 2) {
                assert!(
                    painter.pixels[idx] == painter.generation,
                    "center should be set"
                );
                assert_eq!(
                    painter.colors[idx],
                    Some(expected_color),
                    "color should match"
                );
            }
        }

        #[test]
        fn metaball_field_multiple_balls() {
            let balls = vec![
                BallState {
                    x: 0.25,
                    y: 0.5,
                    r2: 0.02,
                    hue: 0.0,
                },
                BallState {
                    x: 0.75,
                    y: 0.5,
                    r2: 0.02,
                    hue: 0.5,
                },
            ];
            let sampler = MetaballFieldSampler::new(balls);

            let mut painter = Painter::new(20, 10, Mode::Braille);
            painter.render_metaball_field(&sampler, 0.5, 0.1, FxQuality::Full, |hue, _| {
                // Use hue to distinguish balls
                if hue < 0.25 {
                    PackedRgba::RED
                } else {
                    PackedRgba::BLUE
                }
            });

            // Left side should have pixels (near first ball)
            assert!(painter.get(5, 5), "left side should have pixels");
            // Right side should have pixels (near second ball)
            assert!(painter.get(15, 5), "right side should have pixels");
        }

        #[test]
        fn metaball_field_threshold_controls_visibility() {
            let balls = vec![BallState {
                x: 0.5,
                y: 0.5,
                r2: 0.01, // Small ball
                hue: 0.0,
            }];
            let sampler = MetaballFieldSampler::new(balls);

            // High threshold - fewer pixels
            let mut high_thresh = Painter::new(20, 20, Mode::Braille);
            high_thresh.render_metaball_field(
                &sampler,
                10.0, // Very high threshold
                5.0,
                FxQuality::Full,
                |_, _| PackedRgba::RED,
            );

            // Low threshold - more pixels
            let mut low_thresh = Painter::new(20, 20, Mode::Braille);
            low_thresh.render_metaball_field(
                &sampler,
                0.1, // Low threshold
                0.0,
                FxQuality::Full,
                |_, _| PackedRgba::RED,
            );

            let high_count: usize = (0..20)
                .flat_map(|y| (0..20).map(move |x| (x, y)))
                .filter(|&(x, y)| high_thresh.get(x, y))
                .count();

            let low_count: usize = (0..20)
                .flat_map(|y| (0..20).map(move |x| (x, y)))
                .filter(|&(x, y)| low_thresh.get(x, y))
                .count();

            assert!(
                low_count >= high_count,
                "lower threshold should render more pixels: low={low_count} high={high_count}"
            );
        }
    }

    #[test]
    fn offscreen_diagonal_does_not_fabricate_edge_pixels() {
        let mut p = Painter::new(10, 10, Mode::Braille);
        // Diagonal from (5, -10) to (20, 5) passes completely outside [0..=9, 0..=9]
        // (at y=0, x=15 > 9; at x=9, y=-6 < 0).
        p.line(5, -10, 20, 5);
        for y in 0..10 {
            for x in 0..10 {
                assert!(
                    !p.get(x, y),
                    "off-screen diagonal must not plot fabricated pixel at ({x}, {y})"
                );
            }
        }

        // Diagonal from (-5, 5) to (5, 15) passes through (0, 10) -> still outside [0..=9, 0..=9].
        p.line(-5, 5, 5, 15);
        for y in 0..10 {
            for x in 0..10 {
                assert!(
                    !p.get(x, y),
                    "second off-screen diagonal must not plot fabricated pixel at ({x}, {y})"
                );
            }
        }
    }

    #[test]
    fn canvas_emits_a11y_node_when_aria_label_is_set() {
        use ftui_a11y::node::A11yRole;
        use ftui_a11y::tree::A11yTreeBuilder;

        let mut p = Painter::new(10, 10, Mode::Braille);
        p.point(2, 2);

        let mut pool = GraphemePool::new();
        let mut builder = A11yTreeBuilder::new();
        {
            let mut frame = Frame::new(20, 10, &mut pool);
            frame.set_a11y(&mut builder);
            Canvas::from_painter(&p)
                .aria_label("Lissajous curve")
                .render(Rect::new(0, 0, 10, 5), &mut frame);
            CanvasRef::from_painter(&p)
                .aria_label("Borrowed plot")
                .render(Rect::new(10, 0, 10, 5), &mut frame);
            frame.finish_a11y();
        }
        let tree = builder.build();
        assert_eq!(tree.node_count(), 2);
        assert!(
            tree.nodes()
                .any(|n| n.role == A11yRole::Label && n.name.as_deref() == Some("Lissajous curve")),
            "Canvas with aria_label must emit an a11y node"
        );
        assert!(
            tree.nodes()
                .any(|n| n.role == A11yRole::Label && n.name.as_deref() == Some("Borrowed plot")),
            "CanvasRef with aria_label must emit an a11y node"
        );
    }

    #[test]
    fn block_cell_treats_transparent_subpixels_as_unlit() {
        let mut p = Painter::new(2, 2, Mode::Block);
        // All 4 transparent -> empty space, never a white-fg '█'
        for y in 0..2 {
            for x in 0..2 {
                p.point_colored(x, y, PackedRgba::TRANSPARENT);
            }
        }
        assert_eq!(p.block_cell(0, 0), (' ', None, None));

        // 1 transparent (TL) + 3 opaque red -> '▟' with fg=RED and bg=None
        let red = PackedRgba::rgb(220, 40, 30);
        p.clear();
        p.point_colored(0, 0, PackedRgba::TRANSPARENT);
        p.point_colored(1, 0, red);
        p.point_colored(0, 1, red);
        p.point_colored(1, 1, red);
        assert_eq!(p.block_cell(0, 0), ('▟', Some(red), None));

        // All 4 opaque/semi-transparent same RGB with 1 differing alpha -> isolated cleanly
        let hi = PackedRgba::rgba(100, 100, 100, 255);
        let lo = PackedRgba::rgba(100, 100, 100, 64);
        p.clear();
        p.point_colored(0, 0, hi);
        p.point_colored(1, 0, hi);
        p.point_colored(0, 1, hi);
        p.point_colored(1, 1, lo);
        assert_eq!(p.block_cell(0, 0), ('▗', Some(lo), Some(hi)));
    }
}
