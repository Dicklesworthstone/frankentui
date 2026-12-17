#![forbid(unsafe_code)]
#![cfg(feature = "runtime")]

//! FrankenOS audit (`Dicklesworthstone/frankentui#128`):
//! Exercise a real cell-to-glyph `BackendPresenter` driven by `Program` with no TTY
//! and zero terminal escape output.

use std::collections::HashSet;
use std::time::Duration;

use ftui::core::geometry::Rect;
use ftui::render::cell::{CellContent, GraphemeId, StyleFlags as RenderStyleFlags};
use ftui::{
    BackendFeatures, BackendPresenter, Buffer, BufferDiff, Cell, CellAttrs, CellMetrics, Cmd,
    Event, Frame, GlyphCellRasterizer, GlyphCoverageMask, GlyphFontEpoch, GlyphFontId,
    GlyphFontProvider, GlyphMaskProvider, GlyphPlaceholderReason, GlyphRasterError, GlyphShaper,
    GlyphSurface, HeadlessEventSource, KeyCode, KeyEvent, Model, NativeGlyphPresenter, PackedRgba,
    Program, ProgramConfig, ResizeBehavior, ShapedCellGlyph, ShapedGlyphKey,
    default_placeholder_mask,
};

// ---------------------------------------------------------------------------
// Reference injected font, shaper, and raster mask provider (zero font crates)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ReferenceBitmapFont {
    id: GlyphFontId,
    epoch: GlyphFontEpoch,
    metrics: CellMetrics,
    missing_clusters: HashSet<String>,
}

impl ReferenceBitmapFont {
    fn new(id: u64, epoch: u64) -> Self {
        let mut missing_clusters = HashSet::new();
        // Private Use Area sentinel explicitly unmapped in this font.
        missing_clusters.insert("\u{E000}".to_owned());
        Self {
            id: GlyphFontId(id),
            epoch: GlyphFontEpoch(epoch),
            metrics: CellMetrics::new(8, 12, 9),
            missing_clusters,
        }
    }

    fn bump_epoch(&mut self) {
        self.epoch = GlyphFontEpoch(self.epoch.0 + 1);
    }
}

impl GlyphFontProvider for ReferenceBitmapFont {
    fn font_id(&self) -> GlyphFontId {
        self.id
    }

    fn font_epoch(&self) -> GlyphFontEpoch {
        self.epoch
    }

    fn cell_metrics(&self) -> CellMetrics {
        self.metrics
    }

    fn resolve_glyph(&self, cluster: &str, style_flags: RenderStyleFlags) -> Option<u32> {
        if self.missing_clusters.contains(cluster) {
            return None;
        }
        // Deterministic, non-zero FNV-1a-derived glyph ID distinguishing cluster & style.
        let mut hash: u32 = 2166136261;
        for byte in cluster.as_bytes() {
            hash ^= u32::from(*byte);
            hash = hash.wrapping_mul(16777619);
        }
        hash ^= u32::from(style_flags.bits()) << 24;
        Some(hash.max(1))
    }
}

#[derive(Debug, Default, Clone)]
struct ReferenceShaper;

impl GlyphShaper for ReferenceShaper {
    fn shape_cluster(
        &self,
        font: &dyn GlyphFontProvider,
        cluster: &str,
        rtl: bool,
        style_flags: RenderStyleFlags,
    ) -> Vec<ShapedCellGlyph> {
        let Some(base_gid) = font.resolve_glyph(cluster, style_flags) else {
            return vec![ShapedCellGlyph {
                glyph_id: 0,
                x_offset: 0,
                y_offset: 0,
                x_advance: font.cell_metrics().cell_width,
                missing: true,
            }];
        };
        // Tag RTL-shaped glyphs distinctly so RTL shaping produces observably distinct
        // glyph identities and coverage masks from LTR shaping.
        let gid = if rtl {
            base_gid | 0x8000_0000
        } else {
            base_gid & 0x7FFF_FFFF
        };
        let mut out = vec![ShapedCellGlyph {
            glyph_id: gid.max(1),
            x_offset: 0,
            y_offset: 0,
            x_advance: font.cell_metrics().cell_width,
            missing: false,
        }];
        // For multi-codepoint combining clusters, emit an explicit combining mark overlay glyph.
        if cluster.chars().count() > 1 && !rtl {
            out.push(ShapedCellGlyph {
                glyph_id: gid.wrapping_mul(31).max(2) & 0x7FFF_FFFF,
                x_offset: 0,
                y_offset: 0,
                x_advance: 0,
                missing: false,
            });
        }
        out
    }
}

#[derive(Debug, Default, Clone)]
struct ReferenceMaskProvider {
    fail_glyph_ids: HashSet<u32>,
    oversized_glyph_ids: HashSet<u32>,
    raster_calls: u64,
}

impl ReferenceMaskProvider {
    fn fail_on(&mut self, glyph_id: u32) {
        self.fail_glyph_ids.insert(glyph_id);
    }

    fn oversize_on(&mut self, glyph_id: u32) {
        self.oversized_glyph_ids.insert(glyph_id);
    }
}

impl GlyphMaskProvider for ReferenceMaskProvider {
    fn rasterize_mask(
        &mut self,
        key: ShapedGlyphKey,
        cell_span: u8,
        metrics: CellMetrics,
    ) -> Result<GlyphCoverageMask, GlyphRasterError> {
        self.raster_calls += 1;
        if self.fail_glyph_ids.contains(&key.glyph_id) {
            return Err(GlyphRasterError::RasterFailed(format!(
                "injected raster failure for glyph {}",
                key.glyph_id
            )));
        }
        if self.oversized_glyph_ids.contains(&key.glyph_id) {
            // Deliberately violate cell dimensions so boundary validation rejects it.
            let w = metrics.cell_width * u16::from(cell_span.max(1)) + 32;
            let h = metrics.cell_height + 32;
            return Ok(GlyphCoverageMask {
                width: w,
                height: h,
                coverage: vec![255u8; usize::from(w) * usize::from(h)],
            });
        }

        let span = u16::from(cell_span.max(1));
        let w = metrics.cell_width * span;
        let h = metrics.cell_height;
        let mut coverage = vec![0u8; usize::from(w) * usize::from(h)];

        // Deterministic, epoch-dependent, style-dependent, glyph-dependent alpha pattern.
        // Changing `font_epoch` rotates every stroke so stale cached masks are unmistakable.
        let seed = key.glyph_id ^ ((key.font_epoch.0 as u32).wrapping_mul(0x9E37_79B9));
        let is_rtl = (key.glyph_id & 0x8000_0000) != 0;
        let bold = (key.style_bits & RenderStyleFlags::BOLD.bits()) != 0;
        let epoch_shift = (key.font_epoch.0 as usize) % usize::from(h.saturating_sub(2).max(1));

        for y in 1..usize::from(h.saturating_sub(1)) {
            for x in 1..usize::from(w.saturating_sub(1)) {
                let effective_x = if is_rtl { usize::from(w) - 1 - x } else { x };
                let effective_y = (y + epoch_shift) % usize::from(h);
                let bit = ((seed >> ((effective_x + effective_y * 3) & 31)) & 1) == 1;
                let stroke = bit || (bold && effective_x == 2);
                if stroke {
                    coverage[y * usize::from(w) + x] = if bold { 255 } else { 200 };
                }
            }
        }
        // Guarantee at least one non-zero coverage pixel in every cell column of `span`.
        let marker_y = (2 + epoch_shift).min(usize::from(h) - 1);
        for s in 0..usize::from(span) {
            let marker_x = s * usize::from(metrics.cell_width) + if is_rtl { 5 } else { 2 };
            coverage[marker_y * usize::from(w) + marker_x] = 255;
        }

        Ok(GlyphCoverageMask {
            width: w,
            height: h,
            coverage,
        })
    }
}

// ---------------------------------------------------------------------------
// Real FrankenTUI Model driven through Program::new_headless_with_presenter
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum AuditMsg {
    ScrollUp,
    MutateBanner,
    NoopRepaint,
}

impl From<Event> for AuditMsg {
    fn from(event: Event) -> Self {
        match event {
            Event::Key(KeyEvent {
                code: KeyCode::Up, ..
            }) => Self::ScrollUp,
            Event::Key(KeyEvent {
                code: KeyCode::Char('m'),
                ..
            }) => Self::MutateBanner,
            _ => Self::NoopRepaint,
        }
    }
}

struct GlyphAuditModel {
    scroll_offset: usize,
    banner_rev: u32,
}

impl GlyphAuditModel {
    fn new() -> Self {
        Self {
            scroll_offset: 0,
            banner_rev: 0,
        }
    }

    fn write_str(
        frame: &mut Frame<'_>,
        mut col: u16,
        row: u16,
        text: &str,
        fg: PackedRgba,
        bg: PackedRgba,
        attrs: CellAttrs,
    ) {
        if row >= frame.height() {
            return;
        }
        for ch in text.chars() {
            let w = ftui_core::text_width::char_width(ch) as u16;
            if w == 0 || col + w > frame.width() {
                break;
            }
            let cell = Cell::from_char(ch)
                .with_fg(fg)
                .with_bg(bg)
                .with_attrs(attrs);
            frame.buffer.set(col, row, cell);
            col += w;
        }
    }

    fn write_grapheme(
        frame: &mut Frame<'_>,
        pos: (u16, u16),
        cluster: &str,
        width: u8,
        fg: PackedRgba,
        bg: PackedRgba,
        attrs: CellAttrs,
    ) {
        let (col, row) = pos;
        if row >= frame.height() || col + u16::from(width) > frame.width() {
            return;
        }
        let gid = frame.intern_with_width(cluster, width);
        let cell = Cell::new(CellContent::from_grapheme(gid))
            .with_fg(fg)
            .with_bg(bg)
            .with_attrs(attrs);
        frame.buffer.set(col, row, cell);
    }
}

impl Model for GlyphAuditModel {
    type Message = AuditMsg;

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            AuditMsg::ScrollUp => {
                self.scroll_offset += 1;
                Cmd::none()
            }
            AuditMsg::MutateBanner => {
                self.banner_rev += 1;
                Cmd::none()
            }
            AuditMsg::NoopRepaint => Cmd::none(),
        }
    }

    fn view(&self, frame: &mut Frame<'_>) {
        let fg_white = PackedRgba::rgb(240, 240, 245);
        let bg_dark = PackedRgba::rgb(18, 22, 30);
        let fg_red = PackedRgba::rgb(250, 70, 70);
        let bg_navy = PackedRgba::rgb(12, 24, 96);
        let fg_green = PackedRgba::rgb(60, 235, 110);
        let bg_gold = PackedRgba::rgb(120, 90, 12);

        let lines: [u8; 6] = [0, 1, 2, 3, 4, 5];
        for vis_row in 0..frame.height() {
            let logical = lines[(usize::from(vis_row) + self.scroll_offset) % lines.len()];
            match logical {
                // Row 0: ASCII + dynamic revision digit
                0 => {
                    let banner = format!("ASCII-r{}", self.banner_rev);
                    Self::write_str(
                        frame,
                        0,
                        vis_row,
                        &banner,
                        fg_white,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                }
                // Row 1: Combining mark cluster ("e\u{0301}") + wide CJK ('界') + wide emoji ("🚀")
                1 => {
                    Self::write_grapheme(
                        frame,
                        (0, vis_row),
                        "e\u{0301}",
                        1,
                        fg_white,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                    Self::write_str(frame, 2, vis_row, "界", fg_white, bg_dark, CellAttrs::NONE);
                    Self::write_grapheme(
                        frame,
                        (5, vis_row),
                        "🚀",
                        2,
                        fg_white,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                }
                // Row 2: Missing glyph sentinel + RTL Hebrew word ("שלום")
                2 => {
                    Self::write_str(
                        frame,
                        0,
                        vis_row,
                        "\u{E000}",
                        fg_red,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                    Self::write_str(
                        frame,
                        2,
                        vis_row,
                        "שלום",
                        fg_white,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                }
                // Row 3: Adjacent styled cells with distinct fg/bg and bold/italic attrs
                3 => {
                    Self::write_str(
                        frame,
                        0,
                        vis_row,
                        "X",
                        fg_red,
                        bg_navy,
                        CellAttrs::new(RenderStyleFlags::BOLD, 0),
                    );
                    Self::write_str(
                        frame,
                        1,
                        vis_row,
                        "Y",
                        fg_green,
                        bg_gold,
                        CellAttrs::new(RenderStyleFlags::ITALIC, 0),
                    );
                }
                // Row 4: Arabic RTL + ASCII mix
                4 => {
                    Self::write_str(
                        frame,
                        0,
                        vis_row,
                        "مرحبا",
                        fg_white,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                }
                // Row 5: Trailing scroll content
                _ => {
                    Self::write_str(
                        frame,
                        0,
                        vis_row,
                        "SCROLL-END",
                        fg_green,
                        bg_dark,
                        CellAttrs::NONE,
                    );
                }
            }
        }
    }
}

fn has_non_bg_pixel(pixels: &[u8], bg: [u8; 4]) -> bool {
    pixels.as_chunks::<4>().0.iter().any(|&px| px != bg)
}

fn render_full_reference(
    buf: &Buffer,
    pool: &ftui::GraphemePool,
    font: ReferenceBitmapFont,
    shaper: ReferenceShaper,
    mask_provider: ReferenceMaskProvider,
) -> GlyphSurface {
    let mut ref_rasterizer =
        GlyphCellRasterizer::new(buf.width(), buf.height(), font, shaper, mask_provider);
    ref_rasterizer.present_buffer(buf, pool, None, true);
    ref_rasterizer.surface().clone()
}

// ---------------------------------------------------------------------------
// Acceptance Test 1:
// Real Program through native-facing path with no TTY; verify masks for ASCII,
// combining marks, wide clusters, missing glyphs, RTL text, adjacent styled cells,
// and clipping.
// ---------------------------------------------------------------------------

#[test]
fn program_renders_native_glyph_masks_without_tty_for_all_cluster_classes() {
    let presenter = NativeGlyphPresenter::new(
        20,
        6,
        ReferenceBitmapFont::new(1, 1),
        ReferenceShaper,
        ReferenceMaskProvider::default(),
    );
    let config = ProgramConfig::fullscreen().with_forced_size(20, 6);
    let mut program =
        Program::new_headless_with_presenter(GlyphAuditModel::new(), config, presenter)
            .expect("construct headless Program with NativeGlyphPresenter");

    program
        .init_headless(Duration::from_millis(200))
        .expect("init headless program without TTY");

    let presenter = program.presenter();
    let surface = presenter.surface();
    let stats = presenter.stats();

    assert_eq!(stats.terminal_escape_bytes_emitted, 0);
    assert_eq!(presenter.presented_frames(), 1);
    assert_eq!(surface.cols(), 20);
    assert_eq!(surface.rows(), 6);
    assert_eq!(surface.width_px(), 20 * 8);
    assert_eq!(surface.height_px(), 6 * 12);

    let bg_dark = [18, 22, 30, 255];

    // 1. ASCII cell ('A' at col 0, row 0)
    let ascii_span = surface.span_at(0, 0).expect("ASCII span");
    assert_eq!(ascii_span.cluster, "A");
    assert_eq!(ascii_span.span_cols, 1);
    assert!(!ascii_span.rtl);
    assert_eq!(ascii_span.placeholder, None);
    assert!(has_non_bg_pixel(&surface.cell_pixels(0, 0, 1), bg_dark));

    // 2. Combining mark cluster ("e\u{0301}" at col 0, row 1) preserves cluster identity & produces 2 shaped glyphs
    let comb_span = surface.span_at(0, 1).expect("combining cluster span");
    assert_eq!(comb_span.cluster, "e\u{0301}");
    assert_eq!(comb_span.span_cols, 1);
    assert_eq!(comb_span.reported_width, 1);
    assert_eq!(comb_span.recomputed_width, 1);
    assert_eq!(comb_span.glyph_ids.len(), 2);
    assert_eq!(comb_span.placeholder, None);
    assert!(has_non_bg_pixel(&surface.cell_pixels(0, 1, 1), bg_dark));

    // 3. Wide CJK ('界' at col 2, row 1) and wide emoji ("🚀" at col 5, row 1)
    let cjk_span = surface.span_at(2, 1).expect("wide CJK span");
    assert_eq!(cjk_span.cluster, "界");
    assert_eq!(cjk_span.span_cols, 2);
    assert_eq!(cjk_span.placeholder, None);
    assert!(
        surface.span_at(3, 1).is_none(),
        "continuation slot owns no separate span"
    );
    assert_eq!(surface.span_covering(3, 1).map(|s| s.col), Some(2));
    // Verify coverage spans BOTH columns of the 2-cell glyph.
    assert!(has_non_bg_pixel(&surface.cell_pixels(2, 1, 1), bg_dark));
    assert!(has_non_bg_pixel(&surface.cell_pixels(3, 1, 1), bg_dark));

    let emoji_span = surface.span_at(5, 1).expect("wide emoji span");
    assert_eq!(emoji_span.cluster, "🚀");
    assert_eq!(emoji_span.span_cols, 2);
    assert_eq!(emoji_span.placeholder, None);
    assert!(has_non_bg_pixel(&surface.cell_pixels(5, 1, 1), bg_dark));
    assert!(has_non_bg_pixel(&surface.cell_pixels(6, 1, 1), bg_dark));

    // 4. Missing glyph ('\u{E000}' at col 0, row 2) renders counted placeholder with cell fg/bg
    let missing_span = surface.span_at(0, 2).expect("missing glyph span");
    assert_eq!(missing_span.cluster, "\u{E000}");
    assert_eq!(
        missing_span.placeholder,
        Some(GlyphPlaceholderReason::MissingGlyph)
    );
    assert_eq!(stats.missing_glyphs, 1);
    assert!(has_non_bg_pixel(&surface.cell_pixels(0, 2, 1), bg_dark));

    // 5. RTL text (Hebrew at row 2 col 2..6, Arabic at row 4 col 0..5)
    let rtl_heb = surface.span_at(2, 2).expect("Hebrew RTL span");
    assert_eq!(rtl_heb.cluster, "ש");
    assert!(rtl_heb.rtl, "Hebrew cluster must be shaped as RTL");
    assert_eq!(rtl_heb.placeholder, None);
    assert!(has_non_bg_pixel(&surface.cell_pixels(2, 2, 1), bg_dark));

    let rtl_arb = surface.span_at(0, 4).expect("Arabic RTL span");
    assert_eq!(rtl_arb.cluster, "م");
    assert!(rtl_arb.rtl, "Arabic cluster must be shaped as RTL");
    assert_eq!(rtl_arb.placeholder, None);
    assert!(has_non_bg_pixel(&surface.cell_pixels(0, 4, 1), bg_dark));

    // 6. Adjacent styled cells (row 3 col 0: red/navy BOLD 'X', col 1: green/gold ITALIC 'Y')
    let styled_x = surface.span_at(0, 3).expect("styled X span");
    let styled_y = surface.span_at(1, 3).expect("styled Y span");
    assert_eq!(styled_x.fg, PackedRgba::rgb(250, 70, 70));
    assert_eq!(styled_x.bg, PackedRgba::rgb(12, 24, 96));
    assert!(styled_x.attrs.has_flag(RenderStyleFlags::BOLD));
    assert_eq!(styled_y.fg, PackedRgba::rgb(60, 235, 110));
    assert_eq!(styled_y.bg, PackedRgba::rgb(120, 90, 12));
    assert!(styled_y.attrs.has_flag(RenderStyleFlags::ITALIC));
    let px_x = surface.cell_pixels(0, 3, 1);
    let px_y = surface.cell_pixels(1, 3, 1);
    // Corner pixel (0, 0) in each cell is pure background (mask leaves 1px inset border);
    // verify zero color bleed between adjacent styled cells.
    assert_eq!(&px_x[0..4], &[12, 24, 96, 255]);
    assert_eq!(&px_y[0..4], &[120, 90, 12, 255]);
    assert!(px_x.as_chunks::<4>().0.contains(&[250, 70, 70, 255]));
    assert!(px_y.as_chunks::<4>().0.contains(&[60, 235, 110, 255]));

    // 7. Clipping: mutating banner while clipped to row 1..2 leaves row 0 pixels frozen.
    let row0_before = surface.cell_pixels(0, 0, 10);
    program
        .presenter_mut()
        .set_clip_rect(Some(Rect::new(0, 1, 20, 2)));
    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Char('m'))),
            Duration::from_millis(200),
        )
        .expect("step clipped mutation");
    assert_eq!(
        program.presenter().surface().cell_pixels(0, 0, 10),
        row0_before,
        "pixels outside clip_rect must remain untouched"
    );

    program
        .shutdown_headless()
        .expect("clean headless shutdown");
    assert_eq!(program.presenter().shutdown_count(), 1);
    assert_eq!(program.presenter().stats().terminal_escape_bytes_emitted, 0);
}

// ---------------------------------------------------------------------------
// Acceptance Test 2:
// Resize, scroll, and font invalidation during incremental updates.
// Compare final pixels and occupied cell spans with a full redraw and ensure
// stale masks cannot persist.
// ---------------------------------------------------------------------------

#[test]
fn resize_scroll_and_font_invalidation_match_full_redraw_without_stale_masks() {
    let presenter = NativeGlyphPresenter::new(
        20,
        6,
        ReferenceBitmapFont::new(7, 1),
        ReferenceShaper,
        ReferenceMaskProvider::default(),
    );
    let features = BackendFeatures::default();
    let events = HeadlessEventSource::new(20, 6, features);
    let config = ProgramConfig::fullscreen().with_resize_behavior(ResizeBehavior::Immediate);
    let mut program =
        Program::with_event_source(GlyphAuditModel::new(), events, features, presenter, config)
            .expect("construct headless Program");

    program
        .init_headless(Duration::from_millis(200))
        .expect("init frame");

    // Step 1: Incremental update mutating only row 0 banner.
    let rasterized_after_init = program.presenter().stats().damaged_cells_rasterized;
    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Char('m'))),
            Duration::from_millis(200),
        )
        .expect("incremental banner update");
    assert!(program.presenter().stats().incremental_updates >= 1);
    let delta_cells = program.presenter().stats().damaged_cells_rasterized - rasterized_after_init;
    assert!(
        delta_cells < 20 * 6,
        "incremental update must rasterize only damaged cells, got {delta_cells}"
    );

    // Step 2: Scroll twice through real Program events and verify pixel + span parity with full redraw.
    for _ in 0..2 {
        program
            .step_headless_event(
                Event::Key(KeyEvent::new(KeyCode::Up)),
                Duration::from_millis(200),
            )
            .expect("scroll step");
        let last_buf = program
            .presenter()
            .last_buffer()
            .expect("last buffer recorded")
            .clone();
        let reference = render_full_reference(
            &last_buf,
            program.presenter().pool(),
            program.presenter().font().clone(),
            ReferenceShaper,
            ReferenceMaskProvider::default(),
        );
        assert_eq!(
            program.presenter().surface().pixels(),
            reference.pixels(),
            "scrolled incremental surface pixels must match fresh full redraw"
        );
        assert_eq!(
            program.presenter().surface().occupied_spans(),
            reference.occupied_spans(),
            "scrolled incremental spans must match fresh full redraw"
        );
    }

    // Step 3: Resize larger (26x8), then smaller (16x5), verifying parity after each resize.
    for (cols, rows) in [(26u16, 8u16), (16u16, 5u16)] {
        program
            .step_headless_event(
                Event::Resize {
                    width: cols,
                    height: rows,
                },
                Duration::from_millis(200),
            )
            .expect("resize event");
        program
            .step_headless_frame()
            .expect("render post-resize frame");
        assert_eq!(program.presenter().surface().cols(), cols);
        assert_eq!(program.presenter().surface().rows(), rows);
        let last_buf = program
            .presenter()
            .last_buffer()
            .expect("last buffer after resize")
            .clone();
        let reference = render_full_reference(
            &last_buf,
            program.presenter().pool(),
            program.presenter().font().clone(),
            ReferenceShaper,
            ReferenceMaskProvider::default(),
        );
        assert_eq!(
            program.presenter().surface().pixels(),
            reference.pixels(),
            "resized {cols}x{rows} pixels must match fresh full redraw"
        );
        assert_eq!(
            program.presenter().surface().occupied_spans(),
            reference.occupied_spans(),
            "resized {cols}x{rows} spans must match fresh full redraw"
        );
    }

    // Step 4: Font invalidation during an incremental update — bump epoch 1 -> 2 in-place
    // (without calling resize) and trigger a 1-cell incremental mutation. Every visible cell
    // must re-rasterize under epoch 2 and match a clean epoch-2 full redraw byte-for-byte.
    let epoch1_pixels = program.presenter().surface().pixels().to_vec();
    program.presenter_mut().font_mut().bump_epoch();
    assert_eq!(program.presenter().font().font_epoch(), GlyphFontEpoch(2));

    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Char('m'))),
            Duration::from_millis(200),
        )
        .expect("post-invalidation incremental frame");

    assert!(
        program.presenter().stats().stale_cache_invalidations >= 1,
        "bumping font_epoch must trigger cache invalidation"
    );
    assert_ne!(
        program.presenter().surface().pixels(),
        epoch1_pixels.as_slice(),
        "font invalidation must change rendered glyph bitmaps"
    );
    assert!(
        program
            .presenter()
            .surface()
            .occupied_spans()
            .iter()
            .all(|s| s.font_epoch == GlyphFontEpoch(2)),
        "no stale epoch-1 spans may survive font invalidation"
    );

    let last_buf = program
        .presenter()
        .last_buffer()
        .expect("last buffer after font invalidation")
        .clone();
    let reference_epoch2 = render_full_reference(
        &last_buf,
        program.presenter().pool(),
        ReferenceBitmapFont::new(7, 2),
        ReferenceShaper,
        ReferenceMaskProvider::default(),
    );
    assert_eq!(
        program.presenter().surface().pixels(),
        reference_epoch2.pixels(),
        "post-font-invalidation pixels must match a fresh epoch-2 full redraw byte-for-byte"
    );
    assert_eq!(
        program.presenter().surface().occupied_spans(),
        reference_epoch2.occupied_spans(),
        "post-font-invalidation spans must match a fresh epoch-2 full redraw"
    );

    program.shutdown_headless().expect("clean shutdown");
}

// ---------------------------------------------------------------------------
// Acceptance Test 3:
// Inconsistent width + failed raster request (error AND oversized mask).
// Require bounded fallback and observable degradation without writing outside
// the damaged cells.
// ---------------------------------------------------------------------------

#[test]
fn inconsistent_width_and_failed_raster_preserve_undamaged_pixels_and_count_degradation() {
    let cols = 16u16;
    let rows = 4u16;
    let mut presenter = NativeGlyphPresenter::new(
        cols,
        rows,
        ReferenceBitmapFont::new(3, 1),
        ReferenceShaper,
        ReferenceMaskProvider::default(),
    );

    // Seed an initial valid baseline buffer filled with distinct sentinel cells.
    let fg = PackedRgba::rgb(230, 230, 240);
    let bg = PackedRgba::rgb(25, 35, 55);
    let mut base = Buffer::new(cols, rows);
    for y in 0..rows {
        for x in 0..cols {
            let ch = char::from(b'a' + ((x + y * 5) % 26) as u8);
            base.set(x, y, Cell::from_char(ch).with_fg(fg).with_bg(bg));
        }
    }
    presenter
        .present_ui(&base, None, true)
        .expect("initial baseline present");
    let baseline_pixels = presenter.surface().pixels().to_vec();
    let cw = usize::from(presenter.surface().metrics().cell_width);
    let ch = usize::from(presenter.surface().metrics().cell_height);
    let width_px = presenter.surface().width_px() as usize;

    // Helper: assert every pixel outside `damaged_cells` is byte-for-byte identical to `before`.
    let assert_undamaged_pixels_identical =
        |before: &[u8], after: &[u8], damaged: &[(u16, u16)]| {
            let damaged_set: HashSet<(u16, u16)> = damaged.iter().copied().collect();
            for row in 0..rows {
                for col in 0..cols {
                    if damaged_set.contains(&(col, row)) {
                        continue;
                    }
                    for dy in 0..ch {
                        let py = usize::from(row) * ch + dy;
                        let start = (py * width_px + usize::from(col) * cw) * 4;
                        let end = start + cw * 4;
                        assert_eq!(
                            &after[start..end],
                            &before[start..end],
                            "pixel write escaped outside damaged cells into undamaged cell ({col}, {row}) scanline {dy}"
                        );
                    }
                }
            }
        };

    // --- Subcase A: 4 inconsistent-width cells in an incremental update ---
    let mut width_bad = base.clone();
    // (1, 1): narrow "A" falsely claiming width 2
    let bad_wide_id = presenter.pool_mut().intern("A", 2);
    width_bad.set_raw(
        1,
        1,
        Cell::new(CellContent::from_grapheme(bad_wide_id))
            .with_fg(PackedRgba::RED)
            .with_bg(bg),
    );
    // (4, 1): wide CJK "界" falsely claiming width 1
    let bad_narrow_id = presenter.pool_mut().intern("界", 1);
    width_bad.set_raw(
        4,
        1,
        Cell::new(CellContent::from_grapheme(bad_narrow_id))
            .with_fg(PackedRgba::RED)
            .with_bg(bg),
    );
    // (7, 1): orphaned continuation cell with narrow neighbor at (6, 1)
    width_bad.set_raw(7, 1, Cell::CONTINUATION);
    // (10, 1): dangling/nonexistent GraphemeId not present in the pool
    let dangling_id = GraphemeId::new(4096, 1, 1);
    width_bad.set_raw(
        10,
        1,
        Cell::new(CellContent::from_grapheme(dangling_id))
            .with_fg(PackedRgba::RED)
            .with_bg(bg),
    );

    let damaged_width = [(1u16, 1u16), (4, 1), (7, 1), (10, 1)];
    let diff_width = BufferDiff::compute(&base, &width_bad);
    presenter
        .present_ui(&width_bad, Some(&diff_width), false)
        .expect("inconsistent-width incremental present must succeed with bounded fallback");

    assert_eq!(presenter.stats().width_disagreements, 4);
    for &(col, row) in &damaged_width {
        let span = presenter
            .surface()
            .span_at(col, row)
            .expect("placeholder span recorded");
        assert_eq!(
            span.placeholder,
            Some(GlyphPlaceholderReason::WidthDisagreement),
            "cell ({col}, {row}) must record WidthDisagreement placeholder"
        );
        assert_eq!(span.span_cols, 1);
    }
    assert_undamaged_pixels_identical(
        &baseline_pixels,
        presenter.surface().pixels(),
        &damaged_width,
    );

    // --- Subcase B: Failed raster request (Err) AND malformed oversized mask ---
    let before_raster_fail = presenter.surface().pixels().to_vec();
    let gid_bang = presenter
        .font()
        .resolve_glyph("!", RenderStyleFlags::empty())
        .expect("glyph id for '!'");
    let gid_qmark = presenter
        .font()
        .resolve_glyph("?", RenderStyleFlags::empty())
        .expect("glyph id for '?'");
    presenter.mask_provider_mut().fail_on(gid_bang);
    presenter.mask_provider_mut().oversize_on(gid_qmark);

    let mut raster_bad = width_bad.clone();
    raster_bad.set(
        2,
        2,
        Cell::from_char('!').with_fg(PackedRgba::GREEN).with_bg(bg),
    );
    raster_bad.set(
        9,
        2,
        Cell::from_char('?').with_fg(PackedRgba::BLUE).with_bg(bg),
    );
    let damaged_raster = [(2u16, 2u16), (9, 2)];
    let diff_raster = BufferDiff::compute(&width_bad, &raster_bad);
    presenter
        .present_ui(&raster_bad, Some(&diff_raster), false)
        .expect("failed/oversized raster requests must degrade safely without error");

    assert_eq!(presenter.stats().raster_failures, 2);
    for &(col, row) in &damaged_raster {
        let span = presenter
            .surface()
            .span_at(col, row)
            .expect("raster-fallback span recorded");
        assert_eq!(
            span.placeholder,
            Some(GlyphPlaceholderReason::RasterFailure),
            "cell ({col}, {row}) must record RasterFailure placeholder"
        );
        // Verify placeholder actually rendered non-background pixels inside the damaged cell.
        assert!(has_non_bg_pixel(
            &presenter.surface().cell_pixels(col, row, 1),
            [25, 35, 55, 255]
        ));
    }
    assert_undamaged_pixels_identical(
        &before_raster_fail,
        presenter.surface().pixels(),
        &damaged_raster,
    );

    // Confirm bounded placeholder helper itself respects dimensions strictly.
    let ph = default_placeholder_mask(2, presenter.surface().metrics());
    assert!(ph.is_valid_within(16, 12));
    assert_eq!(presenter.stats().terminal_escape_bytes_emitted, 0);
}

#[test]
#[ignore = "child entry point: spawned in isolated subprocess to verify zero stdout/stderr bytes"]
fn glyph_presenter_no_tty_stdio_escape_child() {
    let presenter = NativeGlyphPresenter::new(
        20,
        6,
        ReferenceBitmapFont::new(11, 1),
        ReferenceShaper,
        ReferenceMaskProvider::default(),
    );
    let config = ProgramConfig::fullscreen().with_forced_size(20, 6);
    let mut program =
        Program::new_headless_with_presenter(GlyphAuditModel::new(), config, presenter)
            .expect("construct headless Program");
    program
        .init_headless(Duration::from_millis(200))
        .expect("init headless program");
    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Up)),
            Duration::from_millis(200),
        )
        .expect("scroll step");
    program.shutdown_headless().expect("shutdown headless");
    assert_eq!(program.presenter().stats().terminal_escape_bytes_emitted, 0);
    assert!(program.presenter().presented_frames() >= 2);
}

#[test]
fn native_glyph_program_emits_zero_stdout_or_stderr_terminal_escapes() {
    let exe = std::env::current_exe().expect("test binary path");
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "glyph_presenter_no_tty_stdio_escape_child",
            "--ignored",
            "--nocapture",
            "--quiet",
        ])
        .output()
        .expect("spawn isolated glyph presenter child");
    assert!(
        output.status.success(),
        "isolated child failed: status={:?} stderr={}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = &output.stdout;
    let stderr = &output.stderr;
    assert!(
        !stdout.contains(&0x1B) && !stderr.contains(&0x1B),
        "native glyph presenter must never emit ESC (0x1B) bytes to stdout/stderr"
    );
    assert!(
        stderr.is_empty(),
        "expected empty stderr from native glyph presenter child, got: {}",
        String::from_utf8_lossy(stderr)
    );
}
