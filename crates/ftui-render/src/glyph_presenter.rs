#![forbid(unsafe_code)]

//! Native cell-to-glyph presentation kernel with injected font, shaper, and mask providers.
//!
//! This module decouples native graphical cell presentation from ordinary terminal
//! ANSI output without pulling any font-parsing or rasterization crate into
//! `ftui-render` or terminal backends. Hosts inject their own [`GlyphFontProvider`],
//! [`GlyphShaper`], and [`GlyphMaskProvider`]; the rasterizer resolves cell clusters
//! from [`Buffer`] + [`GraphemePool`], recomputes display width at the receiving
//! boundary, tracks damage and clipping, caches coverage masks keyed by
//! `(font_id, font_epoch, glyph_id, style, span)`, and blends foreground over
//! background into an RGBA8 [`GlyphSurface`].
//!
//! # Safety & Degradation Invariants
//! - Zero terminal escape output is ever produced.
//! - Every cluster's display width is recomputed at the receiving boundary via
//!   `ftui_core::text_width::display_width`. Width disagreement, dangling
//!   [`GraphemeId`](crate::cell::GraphemeId) lookups, orphaned continuation cells,
//!   or row-edge overflows increment [`GlyphDegradationStats::width_disagreements`]
//!   and render a counted bounded placeholder strictly within the damaged cell.
//! - Missing glyphs increment [`GlyphDegradationStats::missing_glyphs`] and render
//!   a bounded placeholder.
//! - Rasterization errors or malformed coverage masks (wrong byte length or
//!   dimensions exceeding the damaged cell span) increment
//!   [`GlyphDegradationStats::raster_failures`] and fall back to a bounded
//!   placeholder without writing outside the damaged cells or active clip rect.
//! - Changing the injected font's `(font_id, font_epoch)` automatically purges
//!   cached coverage masks, increments
//!   [`GlyphDegradationStats::stale_cache_invalidations`], and forces a full
//!   repaint so stale masks cannot persist across incremental frames.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use ahash::AHashMap;
use ftui_core::geometry::Rect;

use crate::buffer::Buffer;
use crate::cell::{Cell, CellAttrs, PackedRgba, StyleFlags};
use crate::diff::BufferDiff;
use crate::display_width;
use crate::grapheme_pool::GraphemePool;

/// Opaque host-assigned identifier for an active font face.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct GlyphFontId(pub u64);

/// Monotonic generation for an injected font face.
///
/// Bumping this value invalidates cached coverage masks and forces a full
/// repaint on the next presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct GlyphFontEpoch(pub u64);

/// Pixel metrics for a single terminal grid cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CellMetrics {
    /// Width of one 1-column cell in pixels (must be >= 1).
    pub cell_width: u16,
    /// Height of one cell row in pixels (must be >= 1).
    pub cell_height: u16,
    /// Distance in pixels from the top of the cell to the typographic baseline.
    pub baseline: u16,
}

impl CellMetrics {
    /// Construct cell metrics, clamping dimensions to at least `1x1` and baseline
    /// within `[0, cell_height]`.
    #[must_use]
    pub const fn new(cell_width: u16, cell_height: u16, baseline: u16) -> Self {
        let w = if cell_width == 0 { 1 } else { cell_width };
        let h = if cell_height == 0 { 1 } else { cell_height };
        let b = if baseline > h { h } else { baseline };
        Self {
            cell_width: w,
            cell_height: h,
            baseline: b,
        }
    }
}

impl Default for CellMetrics {
    fn default() -> Self {
        Self::new(8, 16, 12)
    }
}

/// Cache and rasterization key for a single shaped glyph instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ShapedGlyphKey {
    pub font_id: GlyphFontId,
    pub font_epoch: GlyphFontEpoch,
    pub glyph_id: u32,
    pub x_offset: i16,
    pub y_offset: i16,
    pub style_bits: u8,
    pub cell_span: u8,
}

/// Output of shaping a single cell cluster.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedCellGlyph {
    /// Font-specific glyph identifier (`0` conventionally denotes `.notdef`).
    pub glyph_id: u32,
    /// Horizontal placement offset in pixels relative to the pen position.
    pub x_offset: i16,
    /// Vertical placement offset in pixels relative to the cell top.
    pub y_offset: i16,
    /// Horizontal advance in pixels within the cell span.
    pub x_advance: u16,
    /// True when the font had no mapping for this cluster (triggers `.notdef` fallback).
    pub missing: bool,
}

/// Alpha coverage mask (`0..=255`) for a single rasterized glyph or placeholder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphCoverageMask {
    pub width: u16,
    pub height: u16,
    pub coverage: Vec<u8>,
}

impl GlyphCoverageMask {
    /// Construct a mask and verify `coverage.len() == width * height`.
    #[must_use]
    pub fn new(width: u16, height: u16, coverage: Vec<u8>) -> Option<Self> {
        let expected = usize::from(width).checked_mul(usize::from(height))?;
        if coverage.len() != expected {
            return None;
        }
        Some(Self {
            width,
            height,
            coverage,
        })
    }

    /// Whether the mask satisfies its dimensional invariants and fits within `(max_w, max_h)`.
    #[must_use]
    pub fn is_valid_within(&self, max_w: u16, max_h: u16) -> bool {
        self.width <= max_w
            && self.height <= max_h
            && usize::from(self.width)
                .checked_mul(usize::from(self.height))
                .is_some_and(|expected| self.coverage.len() == expected)
    }
}

/// Failure reported by an injected [`GlyphMaskProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlyphRasterError {
    /// The requested font face or epoch is unavailable.
    FontUnavailable,
    /// The provider produced invalid or out-of-bounds mask dimensions.
    InvalidMaskDimensions {
        width: u16,
        height: u16,
        max_width: u16,
        max_height: u16,
    },
    /// Provider-specific rasterization error.
    RasterFailed(String),
}

impl fmt::Display for GlyphRasterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FontUnavailable => write!(f, "glyph font unavailable"),
            Self::InvalidMaskDimensions {
                width,
                height,
                max_width,
                max_height,
            } => write!(
                f,
                "glyph mask {width}x{height} exceeds cell bounds {max_width}x{max_height}"
            ),
            Self::RasterFailed(msg) => write!(f, "glyph rasterization failed: {msg}"),
        }
    }
}

impl std::error::Error for GlyphRasterError {}

/// Reason a bounded placeholder mask was rendered instead of a normal glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlyphPlaceholderReason {
    /// Incoming cell width disagreed with the boundary's recomputed display width,
    /// a continuation cell was orphaned/missing, or a `GraphemeId` was dangling.
    WidthDisagreement,
    /// The injected font/shaper had no glyph for the cluster.
    MissingGlyph,
    /// The injected mask provider returned an error or malformed mask dimensions.
    RasterFailure,
}

/// Injected font face provider seam (no external font crate required).
pub trait GlyphFontProvider {
    /// Stable identifier of the active font face.
    fn font_id(&self) -> GlyphFontId;

    /// Monotonic generation; changing it purges cached masks and forces a full redraw.
    fn font_epoch(&self) -> GlyphFontEpoch;

    /// Cell pixel geometry for this font.
    fn cell_metrics(&self) -> CellMetrics;

    /// Resolve a grapheme cluster and style flags to a glyph ID, or `None` if missing.
    fn resolve_glyph(&self, cluster: &str, style_flags: StyleFlags) -> Option<u32>;
}

/// Injected shaper seam mapping a resolved cell cluster into shaped glyph placements.
pub trait GlyphShaper {
    /// Shape a single cluster using the active font and direction flag.
    fn shape_cluster(
        &self,
        font: &dyn GlyphFontProvider,
        cluster: &str,
        rtl: bool,
        style_flags: StyleFlags,
    ) -> Vec<ShapedCellGlyph>;
}

/// Injected coverage-mask rasterizer seam.
pub trait GlyphMaskProvider {
    /// Rasterize the alpha coverage mask for `key` within `cell_span * metrics.cell_width x metrics.cell_height`.
    fn rasterize_mask(
        &mut self,
        key: ShapedGlyphKey,
        cell_span: u8,
        metrics: CellMetrics,
    ) -> Result<GlyphCoverageMask, GlyphRasterError>;

    /// Deterministic, infallible bounded placeholder mask used on width disagreement,
    /// missing glyphs, or rasterization failures.
    fn placeholder_mask(&mut self, cell_span: u8, metrics: CellMetrics) -> GlyphCoverageMask {
        default_placeholder_mask(cell_span, metrics)
    }
}

/// Deterministic box-with-diagonal bounded placeholder mask strictly inside
/// `(cell_span * cell_width) x cell_height`.
#[must_use]
pub fn default_placeholder_mask(cell_span: u8, metrics: CellMetrics) -> GlyphCoverageMask {
    let span = u16::from(cell_span.max(1));
    let w = metrics.cell_width.saturating_mul(span).max(1);
    let h = metrics.cell_height.max(1);
    let mut coverage = vec![0u8; usize::from(w) * usize::from(h)];
    let inset_x = usize::from(w > 3);
    let inset_y = usize::from(h > 3);
    let x0 = inset_x;
    let x1 = usize::from(w).saturating_sub(1 + inset_x);
    let y0 = inset_y;
    let y1 = usize::from(h).saturating_sub(1 + inset_y);
    let inner_w = x1.saturating_sub(x0).max(1);
    let inner_h = y1.saturating_sub(y0).max(1);

    for y in y0..=y1 {
        for x in x0..=x1 {
            let border = x == x0 || x == x1 || y == y0 || y == y1;
            let dx = x - x0;
            let dy = y - y0;
            let diag = (dx * inner_h).abs_diff(dy * inner_w) <= inner_h.max(inner_w) / 2;
            if border || diag {
                coverage[y * usize::from(w) + x] = 224;
            }
        }
    }
    GlyphCoverageMask {
        width: w,
        height: h,
        coverage,
    }
}

/// Recorded placement of a single occupied cell span on the rendered [`GlyphSurface`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphCellSpan {
    /// Leading cell column.
    pub col: u16,
    /// Cell row.
    pub row: u16,
    /// Occupied cell width (`1` for narrow/fallback, `>= 2` for wide clusters).
    pub span_cols: u8,
    /// Resolved grapheme cluster text (empty string for blank cells).
    pub cluster: String,
    /// Incoming cell-claimed display width before boundary recomputation.
    pub reported_width: u8,
    /// Boundary-recomputed display width (`display_width(&cluster)`).
    pub recomputed_width: u8,
    /// Foreground color used to composite the glyph.
    pub fg: PackedRgba,
    /// Background color painted across the cell span.
    pub bg: PackedRgba,
    /// Cell style flags and link metadata.
    pub attrs: CellAttrs,
    /// Shaped glyph IDs placed in this span.
    pub glyph_ids: Vec<u32>,
    /// True if the cluster was shaped as right-to-left.
    pub rtl: bool,
    /// Active font identity when this span was rasterized.
    pub font_id: GlyphFontId,
    /// Active font epoch when this span was rasterized.
    pub font_epoch: GlyphFontEpoch,
    /// Non-`None` if a counted bounded placeholder was used instead of normal glyphs.
    pub placeholder: Option<GlyphPlaceholderReason>,
}

/// Observable degradation, cache, and damage counters for native glyph presentation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GlyphDegradationStats {
    pub width_disagreements: u64,
    pub missing_glyphs: u64,
    pub raster_failures: u64,
    pub stale_cache_invalidations: u64,
    pub damaged_cells_rasterized: u64,
    pub full_repaints: u64,
    pub incremental_updates: u64,
    pub mask_cache_hits: u64,
    pub mask_cache_misses: u64,
    /// Always zero for the native cell-to-glyph presenter (no terminal escapes emitted).
    pub terminal_escape_bytes_emitted: u64,
}

/// RGBA8 pixel surface and occupied cell-span map produced by [`GlyphCellRasterizer`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphSurface {
    cols: u16,
    rows: u16,
    metrics: CellMetrics,
    width_px: u32,
    height_px: u32,
    pixels: Vec<u8>,
    /// Keyed by `(row, col)` for deterministic ordering and O(log N) incremental updates.
    spans: BTreeMap<(u16, u16), GlyphCellSpan>,
}

impl GlyphSurface {
    /// Create a zeroed surface for a `cols x rows` cell grid.
    #[must_use]
    pub fn new(cols: u16, rows: u16, metrics: CellMetrics) -> Self {
        let width_px = u32::from(cols) * u32::from(metrics.cell_width);
        let height_px = u32::from(rows) * u32::from(metrics.cell_height);
        let byte_len = (width_px as usize)
            .saturating_mul(height_px as usize)
            .saturating_mul(4);
        Self {
            cols,
            rows,
            metrics,
            width_px,
            height_px,
            pixels: vec![0u8; byte_len],
            spans: BTreeMap::new(),
        }
    }

    #[inline]
    #[must_use]
    pub const fn cols(&self) -> u16 {
        self.cols
    }

    #[inline]
    #[must_use]
    pub const fn rows(&self) -> u16 {
        self.rows
    }

    #[inline]
    #[must_use]
    pub const fn metrics(&self) -> CellMetrics {
        self.metrics
    }

    #[inline]
    #[must_use]
    pub const fn width_px(&self) -> u32 {
        self.width_px
    }

    #[inline]
    #[must_use]
    pub const fn height_px(&self) -> u32 {
        self.height_px
    }

    /// Raw tightly-packed RGBA8 pixel buffer (`width_px * height_px * 4` bytes).
    #[inline]
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Read a single RGBA8 pixel at `(px, py)`.
    #[inline]
    #[must_use]
    pub fn pixel(&self, px: u32, py: u32) -> Option<[u8; 4]> {
        if px >= self.width_px || py >= self.height_px {
            return None;
        }
        let idx = ((py as usize) * (self.width_px as usize) + (px as usize)) * 4;
        Some([
            self.pixels[idx],
            self.pixels[idx + 1],
            self.pixels[idx + 2],
            self.pixels[idx + 3],
        ])
    }

    /// Extract the tightly-packed RGBA8 pixel rectangle for the cell span `(col, row, span_cols)`.
    #[must_use]
    pub fn cell_pixels(&self, col: u16, row: u16, span_cols: u8) -> Vec<u8> {
        let cw = u32::from(self.metrics.cell_width);
        let ch = u32::from(self.metrics.cell_height);
        let x0 = u32::from(col) * cw;
        let y0 = u32::from(row) * ch;
        let x1 = (x0 + u32::from(span_cols.max(1)) * cw).min(self.width_px);
        let y1 = (y0 + ch).min(self.height_px);
        if x0 >= x1 || y0 >= y1 {
            return Vec::new();
        }
        let row_bytes = ((x1 - x0) as usize) * 4;
        let mut out = Vec::with_capacity(((y1 - y0) as usize) * row_bytes);
        for py in y0..y1 {
            let start = ((py as usize) * (self.width_px as usize) + (x0 as usize)) * 4;
            out.extend_from_slice(&self.pixels[start..start + row_bytes]);
        }
        out
    }

    /// Ordered snapshot of all occupied cell spans on the surface.
    #[must_use]
    pub fn occupied_spans(&self) -> Vec<GlyphCellSpan> {
        self.spans.values().cloned().collect()
    }

    /// Lookup the occupied span starting at `(col, row)`.
    #[must_use]
    pub fn span_at(&self, col: u16, row: u16) -> Option<&GlyphCellSpan> {
        self.spans.get(&(row, col))
    }

    /// Find the span covering cell `(col, row)` (either leading or continuation).
    #[must_use]
    pub fn span_covering(&self, col: u16, row: u16) -> Option<&GlyphCellSpan> {
        if let Some(span) = self.spans.get(&(row, col)) {
            return Some(span);
        }
        // Check up to 3 columns left for wide clusters covering `col`.
        let min_col = col.saturating_sub(3);
        for candidate in (min_col..col).rev() {
            if let Some(span) = self.spans.get(&(row, candidate))
                && candidate.saturating_add(u16::from(span.span_cols)) > col
            {
                return Some(span);
            }
        }
        None
    }

    fn set_pixel_clipped(&mut self, px: u32, py: u32, rgba: [u8; 4], clip_px: PixelBounds) {
        if px < clip_px.x0 || px >= clip_px.x1 || py < clip_px.y0 || py >= clip_px.y1 {
            return;
        }
        let idx = ((py as usize) * (self.width_px as usize) + (px as usize)) * 4;
        self.pixels[idx..idx + 4].copy_from_slice(&rgba);
    }

    fn fill_rect_clipped(
        &mut self,
        x0: u32,
        y0: u32,
        x1: u32,
        y1: u32,
        rgba: [u8; 4],
        clip_px: PixelBounds,
    ) {
        let rx0 = x0.max(clip_px.x0);
        let ry0 = y0.max(clip_px.y0);
        let rx1 = x1.min(clip_px.x1);
        let ry1 = y1.min(clip_px.y1);
        if rx0 >= rx1 || ry0 >= ry1 {
            return;
        }
        for py in ry0..ry1 {
            let row_base = (py as usize) * (self.width_px as usize);
            for px in rx0..rx1 {
                let idx = (row_base + (px as usize)) * 4;
                self.pixels[idx..idx + 4].copy_from_slice(&rgba);
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PixelBounds {
    x0: u32,
    y0: u32,
    x1: u32,
    y1: u32,
}

impl PixelBounds {
    fn intersect(self, other: Self) -> Self {
        let x0 = self.x0.max(other.x0);
        let y0 = self.y0.max(other.y0);
        let x1 = self.x1.min(other.x1).max(x0);
        let y1 = self.y1.min(other.y1).max(y0);
        Self { x0, y0, x1, y1 }
    }
}

/// Return true if a cluster contains strong RTL codepoints (Hebrew, Arabic, Syriac,
/// Thaana, NKo, or explicit RLO/RLI isolates).
#[must_use]
pub fn cluster_is_rtl(cluster: &str) -> bool {
    cluster.chars().any(|ch| {
        matches!(
            ch as u32,
            0x0590..=0x08FF
                | 0x200F
                | 0x202B
                | 0x202E
                | 0x2067
                | 0xFB1D..=0xFDFF
                | 0xFE70..=0xFEFF
        )
    })
}

/// Resolve an opaque RGBA8 color for a cell background, substituting `default_bg`
/// when `color.a() == 0` (transparent terminal default background).
#[inline]
fn resolve_opaque_color(color: PackedRgba, fallback: PackedRgba) -> [u8; 4] {
    if color.a() == 0 {
        [fallback.r(), fallback.g(), fallback.b(), 255]
    } else if color.a() == 255 {
        [color.r(), color.g(), color.b(), 255]
    } else {
        let blended = color.over(fallback);
        [blended.r(), blended.g(), blended.b(), 255]
    }
}

/// Alpha-blend `fg` over `bg` weighted by glyph coverage `alpha` (`0..=255`).
#[inline]
fn blend_coverage(fg: [u8; 4], bg: [u8; 4], alpha: u8) -> [u8; 4] {
    if alpha == 0 {
        return bg;
    }
    if alpha == 255 {
        return fg;
    }
    let a = u16::from(alpha);
    let inv = 255 - a;
    let r = ((u16::from(fg[0]) * a + u16::from(bg[0]) * inv + 127) / 255) as u8;
    let g = ((u16::from(fg[1]) * a + u16::from(bg[1]) * inv + 127) / 255) as u8;
    let b = ((u16::from(fg[2]) * a + u16::from(bg[2]) * inv + 127) / 255) as u8;
    [r, g, b, 255]
}

/// Stateful cell-to-glyph rasterizer connecting an injected font, shaper, and mask
/// provider to an RGBA8 [`GlyphSurface`].
pub struct GlyphCellRasterizer<F, S, M> {
    font: F,
    shaper: S,
    mask_provider: M,
    surface: GlyphSurface,
    default_fg: PackedRgba,
    default_bg: PackedRgba,
    clip_rect: Option<Rect>,
    mask_cache: AHashMap<ShapedGlyphKey, GlyphCoverageMask>,
    last_font_state: Option<(GlyphFontId, GlyphFontEpoch, CellMetrics)>,
    force_full_repaint: bool,
    stats: GlyphDegradationStats,
}

impl<F, S, M> GlyphCellRasterizer<F, S, M>
where
    F: GlyphFontProvider,
    S: GlyphShaper,
    M: GlyphMaskProvider,
{
    /// Construct a new cell-to-glyph rasterizer for an initial `cols x rows` grid.
    #[must_use]
    pub fn new(cols: u16, rows: u16, font: F, shaper: S, mask_provider: M) -> Self {
        let metrics = font.cell_metrics();
        Self {
            font,
            shaper,
            mask_provider,
            surface: GlyphSurface::new(cols, rows, metrics),
            default_fg: PackedRgba::WHITE,
            default_bg: PackedRgba::BLACK,
            clip_rect: None,
            mask_cache: AHashMap::new(),
            last_font_state: None,
            force_full_repaint: true,
            stats: GlyphDegradationStats::default(),
        }
    }

    /// Set the default foreground/background colors used when cells carry transparent channels.
    pub fn set_default_colors(&mut self, fg: PackedRgba, bg: PackedRgba) {
        if self.default_fg != fg || self.default_bg != bg {
            self.default_fg = fg;
            self.default_bg = bg;
            self.force_full_repaint = true;
        }
    }

    /// Restrict pixel and span updates to `rect` in cell coordinates (`None` = unclipped).
    pub fn set_clip_rect(&mut self, rect: Option<Rect>) {
        self.clip_rect = rect;
    }

    /// Current cell-space clip rectangle, if any.
    #[must_use]
    pub const fn clip_rect(&self) -> Option<Rect> {
        self.clip_rect
    }

    /// Explicitly purge cached coverage masks and require a full repaint on the next frame.
    pub fn invalidate_font(&mut self) {
        self.mask_cache.clear();
        self.force_full_repaint = true;
        self.stats.stale_cache_invalidations += 1;
    }

    /// Resize the surface to `cols x rows`, discarding old pixels/spans and forcing a full repaint.
    pub fn resize(&mut self, cols: u16, rows: u16) {
        let metrics = self.font.cell_metrics();
        self.surface = GlyphSurface::new(cols, rows, metrics);
        self.force_full_repaint = true;
    }

    /// Borrow the current rendered surface.
    #[must_use]
    pub const fn surface(&self) -> &GlyphSurface {
        &self.surface
    }

    /// Borrow accumulated degradation, cache, and damage statistics.
    #[must_use]
    pub const fn stats(&self) -> &GlyphDegradationStats {
        &self.stats
    }

    /// Number of coverage masks currently held in the cache.
    #[must_use]
    pub fn cached_mask_count(&self) -> usize {
        self.mask_cache.len()
    }

    pub fn font(&self) -> &F {
        &self.font
    }

    pub fn font_mut(&mut self) -> &mut F {
        &mut self.font
    }

    pub fn shaper(&self) -> &S {
        &self.shaper
    }

    pub fn shaper_mut(&mut self) -> &mut S {
        &mut self.shaper
    }

    pub fn mask_provider(&self) -> &M {
        &self.mask_provider
    }

    pub fn mask_provider_mut(&mut self) -> &mut M {
        &mut self.mask_provider
    }

    /// Rasterize `buf` (using `pool` to resolve interned graphemes) onto the surface.
    ///
    /// When `diff` is `Some` and no full-repaint condition is active (first frame,
    /// resize, `full_repaint_hint`, or font `(id, epoch, metrics)` change), only the
    /// damaged cells and any overlapping prior/new wide spans are touched.
    pub fn present_buffer(
        &mut self,
        buf: &Buffer,
        pool: &GraphemePool,
        diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) {
        let font_id = self.font.font_id();
        let font_epoch = self.font.font_epoch();
        let metrics = self.font.cell_metrics();
        let current_font_state = (font_id, font_epoch, metrics);

        let font_changed = self
            .last_font_state
            .is_some_and(|prev| prev != current_font_state);
        if font_changed {
            self.mask_cache.clear();
            self.stats.stale_cache_invalidations += 1;
        }
        self.last_font_state = Some(current_font_state);

        let size_changed = self.surface.cols() != buf.width()
            || self.surface.rows() != buf.height()
            || self.surface.metrics() != metrics;
        if size_changed {
            self.surface = GlyphSurface::new(buf.width(), buf.height(), metrics);
        }

        let do_full = full_repaint_hint
            || self.force_full_repaint
            || font_changed
            || size_changed
            || diff.is_none();
        self.force_full_repaint = false;

        let clip_cells = self.effective_clip_cells(buf.width(), buf.height());
        let clip_px = self.cell_rect_to_pixels(clip_cells, metrics);

        if do_full {
            self.stats.full_repaints += 1;
            if self.clip_rect.is_none() {
                self.surface.spans.clear();
            }
            for row in clip_cells.y..clip_cells.bottom() {
                self.rasterize_row_range(
                    buf,
                    pool,
                    row,
                    clip_cells.x,
                    clip_cells.right(),
                    font_id,
                    font_epoch,
                    metrics,
                    clip_px,
                );
            }
            return;
        }

        let Some(diff) = diff else {
            return;
        };
        if diff.is_empty() {
            return;
        }
        self.stats.incremental_updates += 1;

        // Group damaged cells by row, expanding each damaged coordinate to include
        // any prior or new wide-cluster span that touches it (clamped strictly to
        // clip bounds and row width).
        let mut dirty_by_row: BTreeMap<u16, BTreeSet<u16>> = BTreeMap::new();
        for &(x, y) in diff.changes() {
            if x < clip_cells.x
                || x >= clip_cells.right()
                || y < clip_cells.y
                || y >= clip_cells.bottom()
            {
                continue;
            }
            let row_set = dirty_by_row.entry(y).or_default();
            row_set.insert(x);

            // If an existing wide span on the surface covered `x`, mark its entire span dirty.
            if let Some(old_span) = self.surface.span_covering(x, y) {
                let start = old_span.col.max(clip_cells.x);
                let end = old_span
                    .col
                    .saturating_add(u16::from(old_span.span_cols))
                    .min(clip_cells.right());
                for c in start..end {
                    row_set.insert(c);
                }
            }

            // If the new cell at `(x, y)` is a continuation cell, include its owning lead cell.
            if let Some(cell) = buf.get(x, y)
                && cell.is_continuation()
            {
                let min_lead = x.saturating_sub(3).max(clip_cells.x);
                for lead in (min_lead..x).rev() {
                    if let Some(lead_cell) = buf.get(lead, y)
                        && !lead_cell.is_continuation()
                    {
                        let claimed = lead_cell.content.width().max(1);
                        if lead.saturating_add(claimed as u16) > x {
                            let end = lead.saturating_add(claimed as u16).min(clip_cells.right());
                            for c in lead..end {
                                row_set.insert(c);
                            }
                        }
                        break;
                    }
                }
            }
        }

        // Convert each row's dirty columns into contiguous spans and rasterize them.
        for (row, cols) in dirty_by_row {
            let mut iter = cols.into_iter();
            let Some(mut run_start) = iter.next() else {
                continue;
            };
            let mut run_end = run_start + 1;
            for col in iter {
                if col == run_end {
                    run_end += 1;
                } else {
                    self.rasterize_row_range(
                        buf, pool, row, run_start, run_end, font_id, font_epoch, metrics, clip_px,
                    );
                    run_start = col;
                    run_end = col + 1;
                }
            }
            self.rasterize_row_range(
                buf, pool, row, run_start, run_end, font_id, font_epoch, metrics, clip_px,
            );
        }
    }

    fn effective_clip_cells(&self, cols: u16, rows: u16) -> Rect {
        let full = Rect::new(0, 0, cols, rows);
        match self.clip_rect {
            Some(clip) => full.intersection(&clip),
            None => full,
        }
    }

    fn cell_rect_to_pixels(&self, rect: Rect, metrics: CellMetrics) -> PixelBounds {
        let cw = u32::from(metrics.cell_width);
        let ch = u32::from(metrics.cell_height);
        PixelBounds {
            x0: (u32::from(rect.x) * cw).min(self.surface.width_px),
            y0: (u32::from(rect.y) * ch).min(self.surface.height_px),
            x1: (u32::from(rect.right()) * cw).min(self.surface.width_px),
            y1: (u32::from(rect.bottom()) * ch).min(self.surface.height_px),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn rasterize_row_range(
        &mut self,
        buf: &Buffer,
        pool: &GraphemePool,
        row: u16,
        start_col: u16,
        end_col: u16,
        font_id: GlyphFontId,
        font_epoch: GlyphFontEpoch,
        metrics: CellMetrics,
        clip_px: PixelBounds,
    ) {
        // Clear any existing spans whose starting column falls in [start_col, end_col).
        for c in start_col..end_col {
            self.surface.spans.remove(&(row, c));
        }

        let mut col = start_col;
        while col < end_col {
            let Some(cell) = buf.get(col, row) else {
                col += 1;
                continue;
            };
            self.stats.damaged_cells_rasterized += 1;

            let fg_rgba = resolve_opaque_color(cell.fg, self.default_fg);
            let bg_rgba = resolve_opaque_color(cell.bg, self.default_bg);

            // Empty cell: paint background only, span = 1.
            if cell.is_empty() {
                let cell_px = self.cell_rect_to_pixels(Rect::new(col, row, 1, 1), metrics);
                let bounds = cell_px.intersect(clip_px);
                self.surface.fill_rect_clipped(
                    cell_px.x0, cell_px.y0, cell_px.x1, cell_px.y1, bg_rgba, bounds,
                );
                self.surface.spans.insert(
                    (row, col),
                    GlyphCellSpan {
                        col,
                        row,
                        span_cols: 1,
                        cluster: String::new(),
                        reported_width: 1,
                        recomputed_width: 1,
                        fg: cell.fg,
                        bg: cell.bg,
                        attrs: cell.attrs,
                        glyph_ids: Vec::new(),
                        rtl: false,
                        font_id,
                        font_epoch,
                        placeholder: None,
                    },
                );
                col += 1;
                continue;
            }

            // Orphaned continuation cell (was not consumed by a valid leading wide cell):
            // count width disagreement and draw bounded 1-cell placeholder strictly inside `(col, row)`.
            if cell.is_continuation() {
                self.stats.width_disagreements += 1;
                self.render_placeholder_cell(
                    col,
                    row,
                    1,
                    String::new(),
                    0,
                    0,
                    *cell,
                    fg_rgba,
                    bg_rgba,
                    false,
                    font_id,
                    font_epoch,
                    metrics,
                    clip_px,
                    GlyphPlaceholderReason::WidthDisagreement,
                );
                col += 1;
                continue;
            }

            // Resolve cluster text and compare incoming claimed width vs receiving-boundary width.
            let (cluster, reported_width, recomputed_width, dangling_grapheme) =
                if let Some(ch) = cell.content.as_char() {
                    let mut text = String::with_capacity(4);
                    text.push(ch);
                    let reported = cell.content.width() as u8;
                    let recomputed = display_width(&text) as u8;
                    (text, reported, recomputed, false)
                } else if let Some(gid) = cell.content.grapheme_id() {
                    let reported = gid.width() as u8;
                    match pool.get(gid) {
                        Some(text) => {
                            let recomputed = display_width(text) as u8;
                            (text.to_owned(), reported, recomputed, false)
                        }
                        None => (String::new(), reported, 0, true),
                    }
                } else {
                    (String::new(), 0, 0, true)
                };

            let rtl = cluster_is_rtl(&cluster);

            // Verify continuation cells for multi-column clusters AND bounds within `end_col` / row width.
            let continuations_valid = reported_width >= 1
                && col.saturating_add(u16::from(reported_width)) <= buf.width()
                && (1..u16::from(reported_width)).all(|offset| {
                    buf.get(col + offset, row)
                        .is_some_and(Cell::is_continuation)
                });

            let width_agrees = !dangling_grapheme
                && recomputed_width >= 1
                && reported_width == recomputed_width
                && continuations_valid;

            if !width_agrees {
                self.stats.width_disagreements += 1;
                // Bound fallback strictly to damaged column `col` (span 1) so an inconsistent
                // width claim can never overwrite undamaged neighbor cells.
                self.render_placeholder_cell(
                    col,
                    row,
                    1,
                    cluster,
                    reported_width,
                    recomputed_width,
                    *cell,
                    fg_rgba,
                    bg_rgba,
                    rtl,
                    font_id,
                    font_epoch,
                    metrics,
                    clip_px,
                    GlyphPlaceholderReason::WidthDisagreement,
                );
                col += 1;
                continue;
            }

            let span_cols = recomputed_width;
            // Remove any stale surface span entries under this wide cell's continuation slots.
            for offset in 1..u16::from(span_cols) {
                self.surface.spans.remove(&(row, col + offset));
            }

            // Ensure pixel writes are strictly bounded to `[col, min(col + span_cols, end_col))`
            // intersected with `clip_px`, preventing any bleed outside damaged/clipped regions.
            let visible_span_end = col.saturating_add(u16::from(span_cols)).min(end_col);
            let cell_px = self.cell_rect_to_pixels(
                Rect::new(col, row, visible_span_end.saturating_sub(col), 1),
                metrics,
            );
            let damage_clip = cell_px.intersect(clip_px);

            // Paint cell background across the damaged cell span.
            self.surface.fill_rect_clipped(
                cell_px.x0,
                cell_px.y0,
                cell_px.x1,
                cell_px.y1,
                bg_rgba,
                damage_clip,
            );

            // Whitespace renders background cleanly without invoking rasterizer/notdef.
            if cluster == " " {
                self.surface.spans.insert(
                    (row, col),
                    GlyphCellSpan {
                        col,
                        row,
                        span_cols,
                        cluster,
                        reported_width,
                        recomputed_width,
                        fg: cell.fg,
                        bg: cell.bg,
                        attrs: cell.attrs,
                        glyph_ids: Vec::new(),
                        rtl,
                        font_id,
                        font_epoch,
                        placeholder: None,
                    },
                );
                col = col.saturating_add(u16::from(span_cols));
                continue;
            }

            let style_flags = cell.attrs.flags();
            let shaped = self
                .shaper
                .shape_cluster(&self.font, &cluster, rtl, style_flags);

            let max_mask_w = metrics.cell_width.saturating_mul(u16::from(span_cols));
            let max_mask_h = metrics.cell_height;

            if shaped.is_empty() || shaped.iter().any(|g| g.missing) {
                self.stats.missing_glyphs += 1;
                let mask = self.bounded_placeholder_mask(span_cols, metrics);
                self.composite_mask(cell_px.x0, cell_px.y0, &mask, fg_rgba, bg_rgba, damage_clip);
                self.surface.spans.insert(
                    (row, col),
                    GlyphCellSpan {
                        col,
                        row,
                        span_cols,
                        cluster,
                        reported_width,
                        recomputed_width,
                        fg: cell.fg,
                        bg: cell.bg,
                        attrs: cell.attrs,
                        glyph_ids: shaped.iter().map(|g| g.glyph_id).collect(),
                        rtl,
                        font_id,
                        font_epoch,
                        placeholder: Some(GlyphPlaceholderReason::MissingGlyph),
                    },
                );
                col = col.saturating_add(u16::from(span_cols));
                continue;
            }

            let mut pen_x: i32 = 0;
            let mut glyph_ids = Vec::with_capacity(shaped.len());
            let mut raster_failed = false;

            for glyph in &shaped {
                glyph_ids.push(glyph.glyph_id);
                let key = ShapedGlyphKey {
                    font_id,
                    font_epoch,
                    glyph_id: glyph.glyph_id,
                    x_offset: glyph.x_offset,
                    y_offset: glyph.y_offset,
                    style_bits: style_flags.bits(),
                    cell_span: span_cols,
                };
                let mask_result = if let Some(cached) = self.mask_cache.get(&key) {
                    self.stats.mask_cache_hits += 1;
                    Ok(cached.clone())
                } else {
                    self.stats.mask_cache_misses += 1;
                    match self.mask_provider.rasterize_mask(key, span_cols, metrics) {
                        Ok(mask) if mask.is_valid_within(max_mask_w, max_mask_h) => {
                            self.mask_cache.insert(key, mask.clone());
                            Ok(mask)
                        }
                        Ok(bad_mask) => Err(GlyphRasterError::InvalidMaskDimensions {
                            width: bad_mask.width,
                            height: bad_mask.height,
                            max_width: max_mask_w,
                            max_height: max_mask_h,
                        }),
                        Err(err) => Err(err),
                    }
                };

                match mask_result {
                    Ok(mask) => {
                        let gx = (cell_px.x0 as i64) + i64::from(pen_x) + i64::from(glyph.x_offset);
                        let gy = (cell_px.y0 as i64) + i64::from(glyph.y_offset);
                        self.composite_mask_signed(gx, gy, &mask, fg_rgba, bg_rgba, damage_clip);
                        pen_x = pen_x.saturating_add(i32::from(glyph.x_advance));
                    }
                    Err(_) => {
                        raster_failed = true;
                        break;
                    }
                }
            }

            let placeholder = if raster_failed {
                self.stats.raster_failures += 1;
                // Reset cell background before drawing bounded fallback placeholder so
                // partial glyphs from a multi-glyph cluster cannot mix with the placeholder.
                self.surface.fill_rect_clipped(
                    cell_px.x0,
                    cell_px.y0,
                    cell_px.x1,
                    cell_px.y1,
                    bg_rgba,
                    damage_clip,
                );
                let mask = self.bounded_placeholder_mask(span_cols, metrics);
                self.composite_mask(cell_px.x0, cell_px.y0, &mask, fg_rgba, bg_rgba, damage_clip);
                Some(GlyphPlaceholderReason::RasterFailure)
            } else {
                None
            };

            self.surface.spans.insert(
                (row, col),
                GlyphCellSpan {
                    col,
                    row,
                    span_cols,
                    cluster,
                    reported_width,
                    recomputed_width,
                    fg: cell.fg,
                    bg: cell.bg,
                    attrs: cell.attrs,
                    glyph_ids,
                    rtl,
                    font_id,
                    font_epoch,
                    placeholder,
                },
            );

            col = col.saturating_add(u16::from(span_cols));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn render_placeholder_cell(
        &mut self,
        col: u16,
        row: u16,
        span_cols: u8,
        cluster: String,
        reported_width: u8,
        recomputed_width: u8,
        cell: Cell,
        fg_rgba: [u8; 4],
        bg_rgba: [u8; 4],
        rtl: bool,
        font_id: GlyphFontId,
        font_epoch: GlyphFontEpoch,
        metrics: CellMetrics,
        clip_px: PixelBounds,
        reason: GlyphPlaceholderReason,
    ) {
        let cell_px =
            self.cell_rect_to_pixels(Rect::new(col, row, u16::from(span_cols), 1), metrics);
        let damage_clip = cell_px.intersect(clip_px);
        self.surface.fill_rect_clipped(
            cell_px.x0,
            cell_px.y0,
            cell_px.x1,
            cell_px.y1,
            bg_rgba,
            damage_clip,
        );
        let mask = self.bounded_placeholder_mask(span_cols, metrics);
        self.composite_mask(cell_px.x0, cell_px.y0, &mask, fg_rgba, bg_rgba, damage_clip);
        self.surface.spans.insert(
            (row, col),
            GlyphCellSpan {
                col,
                row,
                span_cols,
                cluster,
                reported_width,
                recomputed_width,
                fg: cell.fg,
                bg: cell.bg,
                attrs: cell.attrs,
                glyph_ids: vec![0],
                rtl,
                font_id,
                font_epoch,
                placeholder: Some(reason),
            },
        );
    }

    fn bounded_placeholder_mask(
        &mut self,
        span_cols: u8,
        metrics: CellMetrics,
    ) -> GlyphCoverageMask {
        let max_w = metrics
            .cell_width
            .saturating_mul(u16::from(span_cols.max(1)));
        let max_h = metrics.cell_height;
        let provided = self.mask_provider.placeholder_mask(span_cols, metrics);
        if provided.is_valid_within(max_w, max_h) {
            provided
        } else {
            default_placeholder_mask(span_cols, metrics)
        }
    }

    fn composite_mask(
        &mut self,
        origin_x: u32,
        origin_y: u32,
        mask: &GlyphCoverageMask,
        fg: [u8; 4],
        bg: [u8; 4],
        clip_px: PixelBounds,
    ) {
        self.composite_mask_signed(
            i64::from(origin_x),
            i64::from(origin_y),
            mask,
            fg,
            bg,
            clip_px,
        );
    }

    fn composite_mask_signed(
        &mut self,
        origin_x: i64,
        origin_y: i64,
        mask: &GlyphCoverageMask,
        fg: [u8; 4],
        bg: [u8; 4],
        clip_px: PixelBounds,
    ) {
        let w = usize::from(mask.width);
        let h = usize::from(mask.height);
        for my in 0..h {
            let py_i64 = origin_y + (my as i64);
            if py_i64 < i64::from(clip_px.y0) || py_i64 >= i64::from(clip_px.y1) {
                continue;
            }
            let py = py_i64 as u32;
            let row_offset = my * w;
            for mx in 0..w {
                let px_i64 = origin_x + (mx as i64);
                if px_i64 < i64::from(clip_px.x0) || px_i64 >= i64::from(clip_px.x1) {
                    continue;
                }
                let alpha = mask.coverage[row_offset + mx];
                if alpha == 0 {
                    continue;
                }
                let px = px_i64 as u32;
                let dst = self.surface.pixel(px, py).unwrap_or(bg);
                let out = blend_coverage(fg, dst, alpha);
                self.surface.set_pixel_clipped(px, py, out, clip_px);
            }
        }
    }
}
