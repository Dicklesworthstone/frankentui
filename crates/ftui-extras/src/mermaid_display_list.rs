#![forbid(unsafe_code)]

//! Shared `frankenmermaid` bounded display-list consumer for FrankenTUI (UCR-27).
//!
//! Parses Mermaid sources with `fm-parser` (strict mode), emits a bounded
//! renderer-independent `DisplayList` v1 via `fm-layout`, and rasterizes its
//! ordered paint/clip/text commands into an [`ftui_render::buffer::Buffer`]
//! without linking or invoking the legacy in-tree Mermaid pipeline.
//!
//! Malformed inputs, non-finite geometry, and budget exhaustion fail atomically
//! without publishing any partial diagram.

use std::fmt;

use fm_core::MermaidParseMode;
pub use fm_layout::{
    BudgetResource, CoordinateSystem, DisplayClip, DisplayCommand, DisplayList, DisplayListBudget,
    DisplayListConfig, DisplayListDiagnostic, DisplayListError, DisplayListItem, DisplayListStats,
    DisplayMarkerKind, DisplayPathCmd, DisplayRect, DisplayRole, DisplaySource, TextMetricsInput,
};
use ftui_core::geometry::Rect;
use ftui_core::text_width::grapheme_width;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, CellAttrs, PackedRgba, StyleFlags};
use unicode_segmentation::UnicodeSegmentation;

/// Stable engine identifier proving the shared `frankenmermaid` display-list path was executed.
pub const SHARED_MERMAID_RENDERER_ID: &str = "frankenmermaid::display_list_v1";

/// Configuration for consuming and rasterizing a shared `frankenmermaid` [`DisplayList`].
#[derive(Debug, Clone, PartialEq)]
pub struct SharedMermaidConfig {
    /// Display-list emission config (pinned text metrics, paint flag, and strict budgets).
    pub display_list: DisplayListConfig,
    /// Emit Unicode box-drawing glyphs (`true`) or pure ASCII (`false`).
    pub use_unicode: bool,
    /// Apply resolved diagram colors and bold/italic attributes (`true`) or monochrome (`false`).
    pub apply_styling: bool,
    /// Default foreground color for node borders when no explicit stroke is provided.
    pub default_border_fg: PackedRgba,
    /// Default foreground color for edge strokes and markers.
    pub default_edge_fg: PackedRgba,
    /// Default foreground color for diagram text labels.
    pub default_text_fg: PackedRgba,
    /// Default foreground color for cluster/subgraph borders.
    pub default_cluster_fg: PackedRgba,
    /// Foreground color used for bounded atomic rejection panels.
    pub error_fg: PackedRgba,
}

impl Default for SharedMermaidConfig {
    fn default() -> Self {
        Self {
            display_list: DisplayListConfig {
                budget: default_embedded_budget(),
                ..DisplayListConfig::default()
            },
            use_unicode: true,
            apply_styling: true,
            default_border_fg: PackedRgba::rgb(120, 175, 225),
            default_edge_fg: PackedRgba::rgb(160, 175, 195),
            default_text_fg: PackedRgba::rgb(235, 240, 248),
            default_cluster_fg: PackedRgba::rgb(145, 155, 180),
            error_fg: PackedRgba::rgb(235, 110, 110),
        }
    }
}

/// Default conservative resource budget for embedded terminal Mermaid diagrams.
#[must_use]
pub fn default_embedded_budget() -> DisplayListBudget {
    DisplayListBudget {
        max_nodes: 256,
        max_edges: 1_024,
        max_clusters: 64,
        max_commands: 16_384,
        max_path_commands: 65_536,
        max_text_bytes: 262_144,
        max_nesting_depth: 32,
        max_diagnostics: 256,
    }
}

/// Errors returned atomically when a Mermaid diagram cannot be rendered through the shared path.
#[derive(Debug, Clone, PartialEq)]
pub enum SharedMermaidError {
    /// Target viewport has zero width or zero height.
    EmptyViewport { width: u16, height: u16 },
    /// Upstream `frankenmermaid` display-list emitter rejected the input or exceeded a budget.
    DisplayList(DisplayListError),
}

impl fmt::Display for SharedMermaidError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyViewport { width, height } => {
                write!(f, "empty mermaid viewport ({width}x{height})")
            }
            Self::DisplayList(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for SharedMermaidError {}

/// One rasterized text span recorded in exact display-list draw order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RasterizedTextSpan {
    /// Monotonic [`DisplayListItem::order`] index from the upstream display list.
    pub order: u32,
    /// Full source label text from [`DisplayCommand::DrawText`].
    pub full_text: String,
    /// Actual text written into the viewport after active-clip truncation.
    pub rendered_text: String,
    /// Row index within the rasterized viewport buffer.
    pub row: u16,
    /// Inclusive start column within the viewport buffer.
    pub col_start: u16,
    /// Exclusive end column within the viewport buffer.
    pub col_end: u16,
    /// Whether any grapheme was clipped by the active clip rect or viewport edge.
    pub clipped: bool,
    /// Semantic role of the text command.
    pub role: DisplayRole,
}

/// Complete output and provenance trace of rendering a Mermaid diagram through the shared path.
#[derive(Debug, Clone)]
pub struct SharedMermaidRenderOutput {
    /// Constant identifier proving the shared `frankenmermaid` display-list path executed.
    pub renderer_id: &'static str,
    /// Bounded, renderer-independent display list produced by `fm-layout`.
    pub display_list: DisplayList,
    /// Deterministic FNV-1a 64-bit hex digest of `display_list`.
    pub display_list_digest: String,
    /// Target cell viewport used for rasterization.
    pub viewport: Rect,
    /// Rasterized terminal cell buffer clipped strictly to `viewport`.
    pub buffer: Buffer,
    /// Exact sequence of [`DisplayListItem::order`] indices executed during rasterization.
    pub draw_order: Vec<u32>,
    /// Ordered text spans placed into `buffer`.
    pub text_spans: Vec<RasterizedTextSpan>,
    /// Count of individual cell or grapheme writes rejected by active clip rects / viewport bounds.
    pub clip_rejections: usize,
}

/// Parse `source` with `fm-parser` (strict mode) and emit a bounded `DisplayList` via `fm-layout`.
///
/// Rejects malformed diagrams, non-finite geometry, and over-budget inputs/outputs atomically
/// without returning any partial [`DisplayList`].
pub fn parse_and_emit_display_list(
    source: &str,
    config: &DisplayListConfig,
) -> Result<DisplayList, SharedMermaidError> {
    let parsed = fm_parser::parse_with_mode(source, MermaidParseMode::Strict);
    fm_layout::emit_display_list(&parsed.ir, config).map_err(SharedMermaidError::DisplayList)
}

/// Parse, lay out, emit a bounded [`DisplayList`], and rasterize it into `area`.
pub fn render_mermaid_display_list(
    source: &str,
    area: Rect,
    config: &SharedMermaidConfig,
) -> Result<SharedMermaidRenderOutput, SharedMermaidError> {
    if area.width == 0 || area.height == 0 {
        return Err(SharedMermaidError::EmptyViewport {
            width: area.width,
            height: area.height,
        });
    }
    let display_list = parse_and_emit_display_list(source, &config.display_list)?;
    Ok(rasterize_display_list(&display_list, area, config))
}

/// Rasterize an already-emitted [`DisplayList`] into a bounded terminal [`Buffer`].
#[must_use]
pub fn rasterize_display_list(
    list: &DisplayList,
    area: Rect,
    config: &SharedMermaidConfig,
) -> SharedMermaidRenderOutput {
    let width = area.width.max(1);
    let height = area.height.max(1);
    let mut buf = Buffer::new(width, height);
    let root_clip = CellClip::new(0, 0, width, height);
    let mut clip_stack = vec![root_clip];
    let mapper = CoordMapper::from_bounds(list.bounds, width, height);

    let mut draw_order = Vec::with_capacity(list.items.len());
    let mut text_spans = Vec::new();
    let mut clip_rejections = 0_usize;

    for item in &list.items {
        draw_order.push(item.order);
        match &item.command {
            DisplayCommand::PushGroup { .. } | DisplayCommand::PopGroup => {}
            DisplayCommand::PushClip { clip } => {
                let mapped = match clip {
                    DisplayClip::Rect { rect } => mapper.map_rect_to_clip(*rect),
                    DisplayClip::Path { commands } => {
                        let (pts, _) = flatten_path_points(commands);
                        mapper.map_points_to_clip(&pts)
                    }
                };
                let current = clip_stack.last().copied().unwrap_or(root_clip);
                let next = current.intersect(mapped);
                clip_stack.push(next);
                buf.push_scissor(next.to_rect());
            }
            DisplayCommand::PopClip => {
                if clip_stack.len() > 1 {
                    clip_stack.pop();
                    buf.pop_scissor();
                }
            }
            DisplayCommand::DrawPath {
                role,
                commands,
                fill,
                stroke,
                marker_start,
                marker_end,
                ..
            } => {
                let active_clip = clip_stack.last().copied().unwrap_or(root_clip);
                rasterize_path(
                    &mut buf,
                    &mapper,
                    active_clip,
                    *role,
                    commands,
                    fill.as_ref().map(|f| f.color.as_str()),
                    stroke.as_ref().map(|s| s.color.as_str()),
                    *marker_start,
                    *marker_end,
                    config,
                    &mut clip_rejections,
                );
            }
            DisplayCommand::DrawText {
                role,
                text,
                bounds,
                fill,
                font,
                ..
            } => {
                let active_clip = clip_stack.last().copied().unwrap_or(root_clip);
                let bold = font.weight.as_deref().is_some_and(|w| {
                    w.eq_ignore_ascii_case("bold") || w.parse::<u16>().is_ok_and(|n| n >= 600)
                });
                let italic = font.style.as_deref().is_some_and(|s| {
                    s.eq_ignore_ascii_case("italic") || s.eq_ignore_ascii_case("oblique")
                });
                let span = rasterize_text(
                    &mut buf,
                    &mapper,
                    active_clip,
                    item.order,
                    *role,
                    text,
                    *bounds,
                    fill.as_ref().map(|f| f.color.as_str()),
                    bold,
                    italic,
                    config,
                    &mut clip_rejections,
                );
                text_spans.push(span);
            }
        }
    }

    while clip_stack.len() > 1 {
        clip_stack.pop();
        buf.pop_scissor();
    }

    SharedMermaidRenderOutput {
        renderer_id: SHARED_MERMAID_RENDERER_ID,
        display_list_digest: list.digest_fnv1a64(),
        display_list: list.clone(),
        viewport: Rect::from_size(width, height),
        buffer: buf,
        draw_order,
        text_spans,
        clip_rejections,
    }
}

/// Render a bounded, width-clipped error box for an atomically rejected Mermaid diagram.
///
/// Guarantees no partial diagram geometry is ever emitted when parsing or budget enforcement fails.
#[must_use]
pub fn render_mermaid_error_buffer(
    error: &SharedMermaidError,
    width: u16,
    config: &SharedMermaidConfig,
) -> Buffer {
    let width = width.max(12);
    let height = 3_u16;
    let mut buf = Buffer::new(width, height);
    let clip = CellClip::new(0, 0, width, height);
    let fg = if config.apply_styling {
        config.error_fg
    } else {
        PackedRgba::WHITE
    };

    let (tl, tr, bl, br, h, v) = if config.use_unicode {
        ('┌', '┐', '└', '┘', '─', '│')
    } else {
        ('+', '+', '+', '+', '-', '|')
    };

    let mut dummy_clips = 0_usize;
    write_cell(
        &mut buf,
        clip,
        0,
        0,
        tl,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );
    write_cell(
        &mut buf,
        clip,
        width - 1,
        0,
        tr,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );
    write_cell(
        &mut buf,
        clip,
        0,
        2,
        bl,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );
    write_cell(
        &mut buf,
        clip,
        width - 1,
        2,
        br,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );
    for x in 1..(width - 1) {
        write_cell(
            &mut buf,
            clip,
            x,
            0,
            h,
            fg,
            None,
            StyleFlags::empty(),
            &mut dummy_clips,
        );
        write_cell(
            &mut buf,
            clip,
            x,
            2,
            h,
            fg,
            None,
            StyleFlags::empty(),
            &mut dummy_clips,
        );
    }
    write_cell(
        &mut buf,
        clip,
        0,
        1,
        v,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );
    write_cell(
        &mut buf,
        clip,
        width - 1,
        1,
        v,
        fg,
        None,
        StyleFlags::empty(),
        &mut dummy_clips,
    );

    let msg = format!("Mermaid rejected: {error}");
    let inner_clip = CellClip::new(2, 1, width.saturating_sub(2), 2);
    let mut col = 2_u16;
    for grapheme in msg.graphemes(true) {
        let sanitized: String = grapheme.chars().filter(|ch| !ch.is_control()).collect();
        if sanitized.is_empty() {
            continue;
        }
        let w = grapheme_width(&sanitized) as u16;
        if w == 0 {
            continue;
        }
        if col.saturating_add(w) > inner_clip.x_end {
            if col < inner_clip.x_end {
                let ell = if config.use_unicode { '…' } else { '.' };
                write_cell(
                    &mut buf,
                    inner_clip,
                    inner_clip.x_end.saturating_sub(1),
                    1,
                    ell,
                    fg,
                    None,
                    StyleFlags::empty(),
                    &mut dummy_clips,
                );
            }
            break;
        }
        if let Some(ch) = sanitized.chars().next() {
            write_cell(
                &mut buf,
                inner_clip,
                col,
                1,
                ch,
                fg,
                None,
                if config.apply_styling {
                    StyleFlags::BOLD
                } else {
                    StyleFlags::empty()
                },
                &mut dummy_clips,
            );
            col = col.saturating_add(w);
        }
    }

    buf
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CellClip {
    x_start: u16,
    y_start: u16,
    x_end: u16,
    y_end: u16,
}

impl CellClip {
    const fn new(x_start: u16, y_start: u16, x_end: u16, y_end: u16) -> Self {
        Self {
            x_start,
            y_start,
            x_end,
            y_end,
        }
    }

    fn intersect(self, other: Self) -> Self {
        let x_start = self.x_start.max(other.x_start);
        let y_start = self.y_start.max(other.y_start);
        let x_end = self.x_end.min(other.x_end).max(x_start);
        let y_end = self.y_end.min(other.y_end).max(y_start);
        Self {
            x_start,
            y_start,
            x_end,
            y_end,
        }
    }

    const fn contains(self, x: u16, y: u16) -> bool {
        x >= self.x_start && x < self.x_end && y >= self.y_start && y < self.y_end
    }

    const fn to_rect(self) -> Rect {
        Rect::new(
            self.x_start,
            self.y_start,
            self.x_end.saturating_sub(self.x_start),
            self.y_end.saturating_sub(self.y_start),
        )
    }
}

#[derive(Debug, Clone, Copy)]
struct CoordMapper {
    origin_x: f32,
    origin_y: f32,
    scale_x: f32,
    scale_y: f32,
    pad_x: f32,
    pad_y: f32,
    width: u16,
    height: u16,
}

impl CoordMapper {
    fn from_bounds(bounds: DisplayRect, width: u16, height: u16) -> Self {
        let pad_x = if width >= 6 { 1.0 } else { 0.0 };
        let pad_y = if height >= 4 { 1.0 } else { 0.0 };
        let usable_w = (f32::from(width) - pad_x * 2.0).max(1.0);
        let usable_h = (f32::from(height) - pad_y * 2.0).max(1.0);
        let src_w = bounds.width.max(1.0);
        let src_h = bounds.height.max(1.0);
        Self {
            origin_x: bounds.x,
            origin_y: bounds.y,
            scale_x: (usable_w - 1.0).max(1.0) / src_w,
            scale_y: (usable_h - 1.0).max(1.0) / src_h,
            pad_x,
            pad_y,
            width,
            height,
        }
    }

    fn map_x(&self, x: f32) -> i32 {
        (((x - self.origin_x) * self.scale_x) + self.pad_x).round() as i32
    }

    fn map_y(&self, y: f32) -> i32 {
        (((y - self.origin_y) * self.scale_y) + self.pad_y).round() as i32
    }

    fn map_rect_to_clip(&self, rect: DisplayRect) -> CellClip {
        let x0 = self.map_x(rect.x).clamp(0, i32::from(self.width)) as u16;
        let y0 = self.map_y(rect.y).clamp(0, i32::from(self.height)) as u16;
        let x1 = self
            .map_x(rect.x + rect.width)
            .saturating_add(1)
            .clamp(i32::from(x0), i32::from(self.width)) as u16;
        let y1 = self
            .map_y(rect.y + rect.height)
            .saturating_add(1)
            .clamp(i32::from(y0), i32::from(self.height)) as u16;
        CellClip::new(x0, y0, x1, y1)
    }

    fn map_points_to_clip(&self, pts: &[(f32, f32)]) -> CellClip {
        if pts.is_empty() {
            return CellClip::new(0, 0, self.width, self.height);
        }
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(x, y) in pts {
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        self.map_rect_to_clip(DisplayRect {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_path(
    buf: &mut Buffer,
    mapper: &CoordMapper,
    clip: CellClip,
    role: DisplayRole,
    commands: &[DisplayPathCmd],
    fill_css: Option<&str>,
    stroke_css: Option<&str>,
    marker_start: DisplayMarkerKind,
    marker_end: DisplayMarkerKind,
    config: &SharedMermaidConfig,
    clip_rejections: &mut usize,
) {
    if matches!(
        role,
        DisplayRole::Root | DisplayRole::Band | DisplayRole::Label
    ) {
        return;
    }

    let (points, closed) = flatten_path_points(commands);
    if points.is_empty() {
        return;
    }

    let default_fg = match role {
        DisplayRole::Cluster => config.default_cluster_fg,
        DisplayRole::Edge => config.default_edge_fg,
        _ => config.default_border_fg,
    };
    let stroke_fg = if config.apply_styling {
        stroke_css.and_then(parse_css_color).unwrap_or(default_fg)
    } else {
        PackedRgba::WHITE
    };
    let fill_bg = if config.apply_styling {
        fill_css.and_then(parse_css_color)
    } else {
        None
    };

    if matches!(role, DisplayRole::Node | DisplayRole::Cluster) && closed && points.len() >= 3 {
        let mut min_x = i32::MAX;
        let mut max_x = i32::MIN;
        let mut min_y = i32::MAX;
        let mut max_y = i32::MIN;
        for &(px, py) in &points {
            let cx = mapper.map_x(px);
            let cy = mapper.map_y(py);
            min_x = min_x.min(cx);
            max_x = max_x.max(cx);
            min_y = min_y.min(cy);
            max_y = max_y.max(cy);
        }
        let x0 = min_x.clamp(0, i32::from(mapper.width.saturating_sub(1))) as u16;
        let y0 = min_y.clamp(0, i32::from(mapper.height.saturating_sub(1))) as u16;
        let x1 = max_x
            .max(min_x + 2)
            .clamp(i32::from(x0), i32::from(mapper.width.saturating_sub(1)))
            as u16;
        let y1 = max_y
            .max(min_y + 2)
            .clamp(i32::from(y0), i32::from(mapper.height.saturating_sub(1)))
            as u16;

        draw_box(
            buf,
            clip,
            x0,
            y0,
            x1,
            y1,
            role == DisplayRole::Cluster,
            stroke_fg,
            fill_bg,
            config.use_unicode,
            clip_rejections,
        );
        return;
    }

    // Open polylines and edge routes.
    let mut first: Option<(i32, i32)> = None;
    let mut first_dir: Option<(i32, i32)> = None;
    let mut prev: Option<(i32, i32)> = None;
    let mut last_dir: (i32, i32) = (1, 0);
    for &(px, py) in &points {
        let cur = (mapper.map_x(px), mapper.map_y(py));
        if first.is_none() {
            first = Some(cur);
        }
        if let Some(p) = prev
            && p != cur
        {
            let dir = (cur.0 - p.0, cur.1 - p.1);
            if first_dir.is_none() {
                first_dir = Some(dir);
            }
            last_dir = dir;
            draw_segment(
                buf,
                clip,
                p.0,
                p.1,
                cur.0,
                cur.1,
                stroke_fg,
                config.use_unicode,
                clip_rejections,
            );
        }
        prev = Some(cur);
    }

    if marker_start != DisplayMarkerKind::None
        && let Some((sx, sy)) = first
        && let (Ok(ux), Ok(uy)) = (u16::try_from(sx), u16::try_from(sy))
    {
        let (dx, dy) = first_dir.unwrap_or((1, 0));
        let arrow = directional_arrow(-dx, -dy, config.use_unicode);
        write_cell(
            buf,
            clip,
            ux,
            uy,
            arrow,
            stroke_fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
    }

    if marker_end != DisplayMarkerKind::None
        && let Some((ex, ey)) = prev
        && let (Ok(ux), Ok(uy)) = (u16::try_from(ex), u16::try_from(ey))
    {
        let arrow = directional_arrow(last_dir.0, last_dir.1, config.use_unicode);
        write_cell(
            buf,
            clip,
            ux,
            uy,
            arrow,
            stroke_fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn rasterize_text(
    buf: &mut Buffer,
    mapper: &CoordMapper,
    clip: CellClip,
    order: u32,
    role: DisplayRole,
    text: &str,
    bounds: DisplayRect,
    color_css: Option<&str>,
    bold: bool,
    italic: bool,
    config: &SharedMermaidConfig,
    clip_rejections: &mut usize,
) -> RasterizedTextSpan {
    let fg = if config.apply_styling {
        color_css
            .and_then(parse_css_color)
            .unwrap_or(config.default_text_fg)
    } else {
        PackedRgba::WHITE
    };

    let mut flags = StyleFlags::empty();
    if config.apply_styling {
        if bold {
            flags |= StyleFlags::BOLD;
        }
        if italic {
            flags |= StyleFlags::ITALIC;
        }
    }

    let center_x = mapper.map_x(bounds.x + bounds.width * 0.5);
    let center_y = mapper.map_y(bounds.y + bounds.height * 0.5);
    let text_cols: usize = text
        .graphemes(true)
        .map(|g| {
            let clean: String = g.chars().filter(|c| !c.is_control()).collect();
            grapheme_width(&clean)
        })
        .sum();
    let half = (text_cols / 2) as i32;
    let start_x = (center_x - half).max(i32::from(clip.x_start));
    let row = center_y.clamp(0, i32::from(mapper.height.saturating_sub(1))) as u16;
    let col_start = start_x.clamp(0, i32::from(mapper.width)) as u16;

    let mut col = col_start;
    let mut rendered_text = String::new();
    let mut clipped = false;

    if row < clip.y_start || row >= clip.y_end {
        *clip_rejections = clip_rejections.saturating_add(1);
        return RasterizedTextSpan {
            order,
            full_text: text.to_owned(),
            rendered_text,
            row,
            col_start,
            col_end: col_start,
            clipped: !text.is_empty(),
            role,
        };
    }

    for grapheme in text.graphemes(true) {
        let sanitized: String = grapheme.chars().filter(|ch| !ch.is_control()).collect();
        if sanitized.is_empty() {
            continue;
        }
        let w = grapheme_width(&sanitized) as u16;
        if w == 0 {
            continue;
        }
        if col.saturating_add(w) > clip.x_end {
            clipped = true;
            *clip_rejections = clip_rejections.saturating_add(1);
            break;
        }
        if let Some(ch) = sanitized.chars().next() {
            let existing_bg = buf
                .get(col, row)
                .map(|cell| cell.bg)
                .filter(|bg| bg.a() > 0);
            write_cell(
                buf,
                clip,
                col,
                row,
                ch,
                fg,
                existing_bg,
                flags,
                clip_rejections,
            );
            rendered_text.push(ch);
            col = col.saturating_add(w);
        }
    }

    RasterizedTextSpan {
        order,
        full_text: text.to_owned(),
        rendered_text,
        row,
        col_start,
        col_end: col,
        clipped,
        role,
    }
}

fn flatten_path_points(commands: &[DisplayPathCmd]) -> (Vec<(f32, f32)>, bool) {
    let mut points = Vec::new();
    let mut closed = false;
    let mut cur = (0.0_f32, 0.0_f32);

    for cmd in commands {
        match *cmd {
            DisplayPathCmd::MoveTo { x, y } | DisplayPathCmd::LineTo { x, y } => {
                cur = (x, y);
                points.push(cur);
            }
            DisplayPathCmd::QuadTo { cx, cy, x, y } => {
                let p0 = cur;
                for step in 1..=4 {
                    let t = step as f32 / 4.0;
                    let mt = 1.0 - t;
                    let px = mt * mt * p0.0 + 2.0 * mt * t * cx + t * t * x;
                    let py = mt * mt * p0.1 + 2.0 * mt * t * cy + t * t * y;
                    points.push((px, py));
                }
                cur = (x, y);
            }
            DisplayPathCmd::CubicTo {
                c1x,
                c1y,
                c2x,
                c2y,
                x,
                y,
            } => {
                let p0 = cur;
                for step in 1..=4 {
                    let t = step as f32 / 4.0;
                    let mt = 1.0 - t;
                    let px = mt * mt * mt * p0.0
                        + 3.0 * mt * mt * t * c1x
                        + 3.0 * mt * t * t * c2x
                        + t * t * t * x;
                    let py = mt * mt * mt * p0.1
                        + 3.0 * mt * mt * t * c1y
                        + 3.0 * mt * t * t * c2y
                        + t * t * t * y;
                    points.push((px, py));
                }
                cur = (x, y);
            }
            DisplayPathCmd::Close => {
                closed = true;
            }
        }
    }

    (points, closed)
}

#[allow(clippy::too_many_arguments)]
fn draw_box(
    buf: &mut Buffer,
    clip: CellClip,
    x0: u16,
    y0: u16,
    x1: u16,
    y1: u16,
    is_cluster: bool,
    fg: PackedRgba,
    fill_bg: Option<PackedRgba>,
    use_unicode: bool,
    clip_rejections: &mut usize,
) {
    let (tl, tr, bl, br, h, v) = if !use_unicode {
        ('+', '+', '+', '+', '-', '|')
    } else if is_cluster {
        ('╭', '╮', '╰', '╯', '─', '│')
    } else {
        ('┌', '┐', '└', '┘', '─', '│')
    };

    if let Some(bg) = fill_bg
        && x1 > x0 + 1
        && y1 > y0 + 1
    {
        for y in (y0 + 1)..y1 {
            for x in (x0 + 1)..x1 {
                write_cell(
                    buf,
                    clip,
                    x,
                    y,
                    ' ',
                    fg,
                    Some(bg),
                    StyleFlags::empty(),
                    clip_rejections,
                );
            }
        }
    }

    write_cell(
        buf,
        clip,
        x0,
        y0,
        tl,
        fg,
        None,
        StyleFlags::empty(),
        clip_rejections,
    );
    write_cell(
        buf,
        clip,
        x1,
        y0,
        tr,
        fg,
        None,
        StyleFlags::empty(),
        clip_rejections,
    );
    write_cell(
        buf,
        clip,
        x0,
        y1,
        bl,
        fg,
        None,
        StyleFlags::empty(),
        clip_rejections,
    );
    write_cell(
        buf,
        clip,
        x1,
        y1,
        br,
        fg,
        None,
        StyleFlags::empty(),
        clip_rejections,
    );

    for x in (x0 + 1)..x1 {
        write_cell(
            buf,
            clip,
            x,
            y0,
            h,
            fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
        write_cell(
            buf,
            clip,
            x,
            y1,
            h,
            fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
    }
    for y in (y0 + 1)..y1 {
        write_cell(
            buf,
            clip,
            x0,
            y,
            v,
            fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
        write_cell(
            buf,
            clip,
            x1,
            y,
            v,
            fg,
            None,
            StyleFlags::empty(),
            clip_rejections,
        );
    }
}

#[allow(clippy::too_many_arguments)]
fn draw_segment(
    buf: &mut Buffer,
    clip: CellClip,
    mut x0: i32,
    mut y0: i32,
    x1: i32,
    y1: i32,
    fg: PackedRgba,
    use_unicode: bool,
    clip_rejections: &mut usize,
) {
    let dx = (x1 - x0).abs();
    let dy = (y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx - dy;

    let glyph = if dx == 0 {
        if use_unicode { '│' } else { '|' }
    } else if dy == 0 {
        if use_unicode { '─' } else { '-' }
    } else if (sx > 0 && sy > 0) || (sx < 0 && sy < 0) {
        if use_unicode { '╲' } else { '\\' }
    } else if use_unicode {
        '╱'
    } else {
        '/'
    };

    let max_steps = dx.saturating_add(dy).saturating_add(2).min(4_096);
    for _ in 0..max_steps {
        if let (Ok(ux), Ok(uy)) = (u16::try_from(x0), u16::try_from(y0)) {
            let preserve_existing = buf
                .get(ux, uy)
                .and_then(|c| c.content.as_char())
                .is_some_and(|ch| matches!(ch, '┌' | '┐' | '└' | '┘' | '╭' | '╮' | '╰' | '╯'));
            if !preserve_existing {
                write_cell(
                    buf,
                    clip,
                    ux,
                    uy,
                    glyph,
                    fg,
                    None,
                    StyleFlags::empty(),
                    clip_rejections,
                );
            }
        } else {
            *clip_rejections = clip_rejections.saturating_add(1);
        }
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = err.saturating_mul(2);
        if e2 > -dy {
            err -= dy;
            x0 += sx;
        }
        if e2 < dx {
            err += dx;
            y0 += sy;
        }
    }
}

const fn directional_arrow(dx: i32, dy: i32, use_unicode: bool) -> char {
    if dx.abs() >= dy.abs() {
        if dx >= 0 {
            if use_unicode { '▶' } else { '>' }
        } else if use_unicode {
            '◀'
        } else {
            '<'
        }
    } else if dy >= 0 {
        if use_unicode { '▼' } else { 'v' }
    } else if use_unicode {
        '▲'
    } else {
        '^'
    }
}

#[allow(clippy::too_many_arguments)]
fn write_cell(
    buf: &mut Buffer,
    clip: CellClip,
    x: u16,
    y: u16,
    ch: char,
    fg: PackedRgba,
    bg: Option<PackedRgba>,
    flags: StyleFlags,
    clip_rejections: &mut usize,
) {
    if !clip.contains(x, y) {
        *clip_rejections = clip_rejections.saturating_add(1);
        return;
    }
    let mut cell = Cell::from_char(ch).with_fg(fg);
    if let Some(bg_color) = bg {
        cell = cell.with_bg(bg_color);
    }
    if !flags.is_empty() {
        cell = cell.with_attrs(CellAttrs::new(flags, 0));
    }
    buf.set(x, y, cell);
}

/// Parse common CSS color notations (`#rgb`, `#rrggbb`, `#rrggbbaa`, `rgb(...)`, named colors).
#[must_use]
pub fn parse_css_color(raw: &str) -> Option<PackedRgba> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("none")
        || trimmed.eq_ignore_ascii_case("transparent")
    {
        return None;
    }

    if let Some(hex) = trimmed.strip_prefix('#') {
        return match hex.len() {
            3 => {
                let r = u8::from_str_radix(&hex[0..1], 16).ok()?;
                let g = u8::from_str_radix(&hex[1..2], 16).ok()?;
                let b = u8::from_str_radix(&hex[2..3], 16).ok()?;
                Some(PackedRgba::rgb(r * 17, g * 17, b * 17))
            }
            6 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                Some(PackedRgba::rgb(r, g, b))
            }
            8 => {
                let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
                let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
                let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
                let a = u8::from_str_radix(&hex[6..8], 16).ok()?;
                if a == 0 {
                    None
                } else {
                    Some(PackedRgba::rgba(r, g, b, a))
                }
            }
            _ => None,
        };
    }

    let lower = trimmed.to_ascii_lowercase();
    if let Some(inner) = lower
        .strip_prefix("rgb(")
        .or_else(|| lower.strip_prefix("rgba("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let parts: Vec<&str> = inner
            .split([',', '/', ' '])
            .filter(|p| !p.is_empty())
            .collect();
        if parts.len() >= 3 {
            let r = parts[0].parse::<u8>().ok()?;
            let g = parts[1].parse::<u8>().ok()?;
            let b = parts[2].parse::<u8>().ok()?;
            return Some(PackedRgba::rgb(r, g, b));
        }
    }

    fm_core::css_named_color_rgb(&lower).map(|[r, g, b]| PackedRgba::rgb(r, g, b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_display_list_renders_valid_flowchart_and_rejects_malformed_atomically() {
        let cfg = SharedMermaidConfig::default();
        let out = render_mermaid_display_list(
            "flowchart LR\n  A[Start] -->|go| B[Finish]\n",
            Rect::from_size(60, 14),
            &cfg,
        )
        .expect("valid flowchart renders via shared display list");

        assert_eq!(out.renderer_id, SHARED_MERMAID_RENDERER_ID);
        assert!(!out.draw_order.is_empty());
        assert!(out.draw_order.windows(2).all(|w| w[0] < w[1]));
        assert!(out.text_spans.iter().any(|s| s.full_text.contains("Start")));
        assert!(
            out.text_spans
                .iter()
                .any(|s| s.full_text.contains("Finish"))
        );

        // Malformed init directive rejected atomically.
        let malformed = render_mermaid_display_list(
            "%%{init: {broken json}%%\nflowchart LR\n  A --> B\n",
            Rect::from_size(60, 14),
            &cfg,
        );
        assert!(matches!(
            malformed,
            Err(SharedMermaidError::DisplayList(
                DisplayListError::MalformedInput { .. }
            ))
        ));

        // Tight command budget rejected atomically.
        let mut tight = cfg;
        tight.display_list.budget.max_commands = 2;
        let over_budget = render_mermaid_display_list(
            "flowchart LR\n  A[One] --> B[Two]\n",
            Rect::from_size(60, 14),
            &tight,
        );
        assert!(matches!(
            over_budget,
            Err(SharedMermaidError::DisplayList(
                DisplayListError::BudgetExceeded { .. }
            ))
        ));
    }
}
