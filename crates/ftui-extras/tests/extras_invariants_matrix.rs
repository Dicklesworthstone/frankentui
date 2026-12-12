#![forbid(unsafe_code)]

//! Workspace-wide `ftui-extras` invariant matrix (bd-hv1k5.9).
//!
//! Verifies scissor clipping and monotonic 6-tier `DegradationLevel` shedding
//! across `ftui-extras` heavy renderers:
//! - `TerminalEmulator` (including `apply_cursor` scissor boundary safety)
//! - `Canvas` / `CanvasRef` (`Braille`, `Block`, `HalfBlock`)
//! - `MarkdownRenderer::render_with_degradation`
//! - `MermaidRenderer` & `render_diagram_adaptive`
//! - `DoomEngine::render_with_degradation`
//! - `QuakeEngine::render_with_degradation`

#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
use ftui_core::geometry::Rect;
#[cfg(any(
    feature = "terminal-widget",
    feature = "canvas",
    feature = "markdown",
    feature = "diagram",
    feature = "doom",
    feature = "quake"
))]
use ftui_render::budget::DegradationLevel;
#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
use ftui_render::buffer::Buffer;
#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
use ftui_render::cell::{Cell, PackedRgba};

#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
const SENTINEL_FG: PackedRgba = PackedRgba::rgb(111, 22, 33);
#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
const SENTINEL_BG: PackedRgba = PackedRgba::rgb(44, 55, 66);

#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
fn sentinel_cell() -> Cell {
    Cell::from_char('#')
        .with_fg(SENTINEL_FG)
        .with_bg(SENTINEL_BG)
}

#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
fn fill_sentinel(buf: &mut Buffer) {
    let sentinel = sentinel_cell();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            buf.set_raw(x, y, sentinel);
        }
    }
}

#[cfg(any(feature = "terminal-widget", feature = "canvas", feature = "diagram"))]
fn assert_no_writes_outside(name: &str, buf: &Buffer, allowed: Rect) {
    let sentinel = sentinel_cell();
    for y in 0..buf.height() {
        for x in 0..buf.width() {
            if allowed.contains(x, y) {
                continue;
            }
            let actual = buf.get(x, y).copied().expect("in bounds");
            assert_eq!(
                actual, sentinel,
                "scissor leak in `{name}` at ({x}, {y}) outside {allowed:?}: got {actual:?}"
            );
        }
    }
}

#[cfg(feature = "terminal-widget")]
#[test]
fn terminal_emulator_apply_cursor_respects_scissor_and_degradation() {
    use ftui_extras::terminal::{TerminalEmulator, TerminalEmulatorState};
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;
    use ftui_widgets::StatefulWidget;

    let mut state = TerminalEmulatorState::new(20, 8);
    // Move cursor to (0, 0) which will lie OUTSIDE the pushed scissor (4, 2, 10, 4).
    state.terminal_mut().put_char('H');
    state.terminal_mut().move_cursor(0, 0);
    state.terminal_mut().set_cursor_visible(true);

    let widget = TerminalEmulator::new().show_cursor(true);
    let scissor = Rect::new(4, 2, 10, 4);
    let area = Rect::new(0, 0, 20, 8);

    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(20, 8, &mut pool);
    fill_sentinel(&mut frame.buffer);
    frame.buffer.push_scissor(scissor);
    widget.render(area, &mut frame, &mut state);
    frame.buffer.pop_scissor();

    // Cursor at (0, 0) was outside the scissor and must NOT mutate sentinel attrs.
    assert_no_writes_outside("TerminalEmulator", &frame.buffer, scissor);

    // SkipFrame and Skeleton must write zero cells.
    for level in [DegradationLevel::Skeleton, DegradationLevel::SkipFrame] {
        let mut f = Frame::new(20, 8, &mut pool);
        fill_sentinel(&mut f.buffer);
        f.set_degradation(level);
        widget.render(area, &mut f, &mut state);
        for y in 0..f.buffer.height() {
            for x in 0..f.buffer.width() {
                assert_eq!(
                    f.buffer.get(x, y).copied(),
                    Some(sentinel_cell()),
                    "TerminalEmulator mutated ({x}, {y}) at {level:?}"
                );
            }
        }
    }
}

#[cfg(feature = "canvas")]
#[test]
fn canvas_respects_scissor_and_monotonic_degradation() {
    use ftui_extras::canvas::{Canvas, Mode, Painter};
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;
    use ftui_style::Style;
    use ftui_widgets::Widget;

    for mode in [Mode::Braille, Mode::Block, Mode::HalfBlock] {
        let mut painter = Painter::for_area(Rect::new(0, 0, 16, 8), mode);
        let (pw, ph) = painter.size();
        for y in 0..ph as i32 {
            for x in 0..pw as i32 {
                painter.point_colored(x, y, PackedRgba::rgb(250, 120, 40));
            }
        }
        let style = Style::new()
            .fg(PackedRgba::rgb(200, 100, 50))
            .bg(PackedRgba::rgb(10, 20, 30));
        let canvas = Canvas::from_painter(&painter).style(style);
        let canvas_ref = Canvas::from_painter_ref(&painter).style(style);

        // 1. Scissor clipping
        let scissor = Rect::new(3, 2, 8, 4);
        let area = Rect::new(0, 0, 16, 8);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(16, 8, &mut pool);
        fill_sentinel(&mut frame.buffer);
        frame.buffer.push_scissor(scissor);
        canvas.render(area, &mut frame);
        frame.buffer.pop_scissor();
        assert_no_writes_outside("Canvas", &frame.buffer, scissor);

        // 2. SimpleBorders -> ASCII '#' only
        let mut f_simple = Frame::new(16, 8, &mut pool);
        f_simple.set_degradation(DegradationLevel::SimpleBorders);
        canvas_ref.render(area, &mut f_simple);
        let mut ascii_lit = 0usize;
        for y in 0..8 {
            for x in 0..16 {
                if let Some(ch) = f_simple.buffer.get(x, y).and_then(|c| c.content.as_char()) {
                    assert!(
                        ch.is_ascii(),
                        "Canvas ({mode:?}) emitted non-ASCII '{ch}' at SimpleBorders"
                    );
                    if ch == '#' {
                        ascii_lit += 1;
                    }
                }
            }
        }
        assert!(
            ascii_lit > 0,
            "Canvas ({mode:?}) should emit ASCII '#' at SimpleBorders"
        );

        // 3. NoStyling -> ASCII '#' with default colors only
        let mut f_nostyle = Frame::new(16, 8, &mut pool);
        f_nostyle.set_degradation(DegradationLevel::NoStyling);
        canvas.render(area, &mut f_nostyle);
        let default_cell = Cell::default();
        for y in 0..8 {
            for x in 0..16 {
                let c = f_nostyle.buffer.get(x, y).unwrap();
                assert_eq!(c.fg, default_cell.fg);
                assert_eq!(c.bg, default_cell.bg);
            }
        }

        // 4. EssentialOnly / Skeleton / SkipFrame -> 0 writes
        for level in [
            DegradationLevel::EssentialOnly,
            DegradationLevel::Skeleton,
            DegradationLevel::SkipFrame,
        ] {
            let mut f = Frame::new(16, 8, &mut pool);
            fill_sentinel(&mut f.buffer);
            f.set_degradation(level);
            canvas_ref.render(area, &mut f);
            for y in 0..8 {
                for x in 0..16 {
                    assert_eq!(
                        f.buffer.get(x, y).copied(),
                        Some(sentinel_cell()),
                        "Canvas ({mode:?}) wrote cell at {level:?}"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "markdown")]
#[test]
fn markdown_renderer_degrades_monotonically_across_all_levels() {
    use ftui_extras::markdown::{MarkdownRenderer, MarkdownTheme};

    let md = "# Title\n\n> Quoted line\n\n---\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n```rust\nlet x = 1;\n```\n";
    let renderer = MarkdownRenderer::new(MarkdownTheme::default()).rule_width(12);

    let full = renderer.render_with_degradation(md, DegradationLevel::Full);
    let full_text: String = full
        .lines()
        .iter()
        .map(|l| l.to_plain_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(full_text.contains('─') && full_text.contains('│'));

    let simple = renderer.render_with_degradation(md, DegradationLevel::SimpleBorders);
    let simple_text: String = simple
        .lines()
        .iter()
        .map(|l| l.to_plain_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !simple_text.contains('─') && !simple_text.contains('│') && !simple_text.contains('┌'),
        "SimpleBorders leaked Unicode box chars: {simple_text}"
    );
    assert!(simple_text.contains('+') && simple_text.contains('|') && simple_text.contains('>'));

    let nostyle = renderer.render_with_degradation(md, DegradationLevel::NoStyling);
    for line in nostyle.lines() {
        for span in line.spans() {
            if let Some(style) = span.style {
                assert!(
                    style.fg.is_none() && style.bg.is_none(),
                    "NoStyling leaked colors in span {:?}: {:?}",
                    span.content,
                    style
                );
            }
        }
    }

    let essential = renderer.render_with_degradation(md, DegradationLevel::EssentialOnly);
    let essential_text: String = essential
        .lines()
        .iter()
        .map(|l| l.to_plain_text())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !essential_text.contains("------------"),
        "EssentialOnly should omit decorative horizontal rules"
    );

    let skeleton = renderer.render_with_degradation(md, DegradationLevel::Skeleton);
    assert!(skeleton.height() > 0);
    for line in skeleton.lines() {
        for span in line.spans() {
            assert!(span.style.is_none(), "Skeleton lines must be unstyled");
        }
    }

    let skip = renderer.render_with_degradation(md, DegradationLevel::SkipFrame);
    assert!(skip.is_empty(), "SkipFrame must return empty Text");
}

#[cfg(feature = "diagram")]
#[test]
fn mermaid_renderer_respects_scissor_and_degradation() {
    use ftui_extras::mermaid::{
        MermaidCompatibilityMatrix, MermaidConfig, MermaidFallbackPolicy, MermaidGlyphMode,
        normalize_ast_to_ir, parse_with_diagnostics,
    };
    use ftui_extras::mermaid_layout::layout_diagram;
    use ftui_extras::mermaid_render::{MermaidRenderer, render_diagram_adaptive};

    let source = "flowchart LR\n  A[Start] --> B[End]\n";
    let parsed = parse_with_diagnostics(source);
    let config = MermaidConfig::default();
    let ir_parse = normalize_ast_to_ir(
        &parsed.ast,
        &config,
        &MermaidCompatibilityMatrix::default(),
        &MermaidFallbackPolicy::default(),
    );
    let layout = layout_diagram(&ir_parse.ir, &config);
    let area = Rect::new(0, 0, 50, 14);

    // 1. Scissor clipping
    let scissor = Rect::new(5, 2, 20, 8);
    let mut buf = Buffer::new(50, 14);
    fill_sentinel(&mut buf);
    buf.push_scissor(scissor);
    MermaidRenderer::with_mode(MermaidGlyphMode::Unicode).render(
        &layout,
        &ir_parse.ir,
        area,
        &mut buf,
    );
    buf.pop_scissor();
    assert_no_writes_outside("MermaidRenderer", &buf, scissor);

    // 2. SimpleBorders -> ASCII only (no Unicode box-drawing)
    let mut buf_simple = Buffer::new(50, 14);
    buf_simple.degradation = DegradationLevel::SimpleBorders;
    render_diagram_adaptive(&layout, &ir_parse.ir, &config, area, &mut buf_simple);
    for y in 0..14 {
        for x in 0..50 {
            if let Some(ch) = buf_simple.get(x, y).and_then(|c| c.content.as_char()) {
                assert!(
                    ch.is_ascii(),
                    "Mermaid emitted non-ASCII '{ch}' at ({x}, {y}) under SimpleBorders"
                );
            }
        }
    }

    // 3. NoStyling -> default fg/bg only
    let mut buf_nostyle = Buffer::new(50, 14);
    buf_nostyle.degradation = DegradationLevel::NoStyling;
    MermaidRenderer::with_mode(MermaidGlyphMode::Unicode).render(
        &layout,
        &ir_parse.ir,
        area,
        &mut buf_nostyle,
    );
    let default_cell = Cell::default();
    for y in 0..14 {
        for x in 0..50 {
            let c = buf_nostyle.get(x, y).unwrap();
            assert_eq!(c.fg, default_cell.fg);
            assert_eq!(c.bg, default_cell.bg);
        }
    }

    // 4. EssentialOnly / Skeleton -> compact ASCII summary
    for level in [DegradationLevel::EssentialOnly, DegradationLevel::Skeleton] {
        let mut buf_sum = Buffer::new(50, 14);
        buf_sum.degradation = level;
        render_diagram_adaptive(&layout, &ir_parse.ir, &config, area, &mut buf_sum);
        let row0: String = (0..50)
            .filter_map(|x| buf_sum.get(x, 0).and_then(|c| c.content.as_char()))
            .collect();
        assert!(
            row0.contains("[Mermaid"),
            "Expected compact Mermaid summary under {level:?}, got `{row0}`"
        );
    }

    // 5. SkipFrame -> 0 writes
    let mut buf_skip = Buffer::new(50, 14);
    fill_sentinel(&mut buf_skip);
    buf_skip.degradation = DegradationLevel::SkipFrame;
    render_diagram_adaptive(&layout, &ir_parse.ir, &config, area, &mut buf_skip);
    for y in 0..14 {
        for x in 0..50 {
            assert_eq!(buf_skip.get(x, y).copied(), Some(sentinel_cell()));
        }
    }
}

#[cfg(feature = "doom")]
#[test]
fn doom_engine_degradation_skips_raster_at_essential_only_and_above() {
    use ftui_extras::canvas::{Mode, Painter};
    use ftui_extras::doom::DoomEngine;

    let mut engine = DoomEngine::new();
    engine.set_resolution(64, 40);
    let mut painter = Painter::new(64, 40, Mode::HalfBlock);

    for level in [
        DegradationLevel::EssentialOnly,
        DegradationLevel::Skeleton,
        DegradationLevel::SkipFrame,
    ] {
        let before_frame = engine.frame;
        engine.render_with_degradation(&mut painter, 64, 40, 1, level);
        assert_eq!(
            engine.frame, before_frame,
            "DoomEngine must skip rasterization at {level:?}"
        );
    }

    engine.render_with_degradation(&mut painter, 64, 40, 1, DegradationLevel::SimpleBorders);
    assert_eq!(engine.frame, 1);

    engine.render_with_degradation(&mut painter, 64, 40, 1, DegradationLevel::Full);
    assert_eq!(engine.frame, 2);
}

#[cfg(feature = "quake")]
#[test]
fn quake_engine_degradation_skips_raster_at_essential_only_and_above() {
    use ftui_extras::canvas::{Mode, Painter};
    use ftui_extras::quake::QuakeEngine;

    let mut engine = QuakeEngine::new();
    engine.set_resolution(64, 40);
    let mut painter = Painter::new(64, 40, Mode::HalfBlock);

    for level in [
        DegradationLevel::EssentialOnly,
        DegradationLevel::Skeleton,
        DegradationLevel::SkipFrame,
    ] {
        let before_frame = engine.frame;
        engine.render_with_degradation(&mut painter, 64, 40, 1, level);
        assert_eq!(
            engine.frame, before_frame,
            "QuakeEngine must skip rasterization at {level:?}"
        );
    }

    engine.render_with_degradation(&mut painter, 64, 40, 1, DegradationLevel::NoStyling);
    assert_eq!(engine.frame, 1);

    engine.render_with_degradation(&mut painter, 64, 40, 1, DegradationLevel::Full);
    assert_eq!(engine.frame, 2);
}

#[cfg(feature = "markdown")]
#[test]
fn markdown_simple_borders_downgrades_bullets_tasks_and_admonitions() {
    use ftui_extras::markdown::{MarkdownRenderer, MarkdownTheme};

    let md = "# Heading\n\n- item one\n- [x] done\n- [ ] todo\n\n> [!NOTE]\n> body\n";
    let renderer = MarkdownRenderer::new(MarkdownTheme::default());
    let text = renderer.render_with_degradation(md, DegradationLevel::SimpleBorders);
    let plain = text.to_plain_text();
    assert!(
        !plain.contains('•')
            && !plain.contains('✓')
            && !plain.contains('☐')
            && !plain.contains('ℹ'),
        "SimpleBorders must downgrade bullets, tasks, and admonition icons to ASCII: {plain:?}"
    );
    assert!(plain.contains("- item one"), "{plain:?}");
    assert!(plain.contains("[x] done"), "{plain:?}");
    assert!(plain.contains("[ ] todo"), "{plain:?}");
    assert!(plain.contains("[i] NOTE"), "{plain:?}");
}

#[cfg(feature = "diagram")]
#[test]
fn mermaid_a11y_ids_stay_stable_under_scissor_and_skip_frame_is_noop() {
    use ftui_a11y::tree::A11yTreeBuilder;
    use ftui_extras::mermaid::{
        MermaidCompatibilityMatrix, MermaidConfig, MermaidFallbackPolicy, normalize_ast_to_ir,
        parse_with_diagnostics,
    };
    use ftui_extras::mermaid_render::push_mermaid_a11y_nodes;
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;

    let config = MermaidConfig::default();
    let parsed = parse_with_diagnostics("graph LR\n  A[Start] --> B[End]\n");
    let ir = normalize_ast_to_ir(
        &parsed.ast,
        &config,
        &MermaidCompatibilityMatrix::default(),
        &MermaidFallbackPolicy::default(),
    )
    .ir;
    let area = Rect::new(0, 0, 40, 12);

    let mut pool = GraphemePool::new();
    let mut b1 = A11yTreeBuilder::new();
    let mut f1 = Frame::new(40, 12, &mut pool);
    f1.set_a11y(&mut b1);
    push_mermaid_a11y_nodes(&ir, area, &mut f1);
    f1.finish_a11y();
    drop(f1);
    let root1 = b1.build().root().map(|n| n.id);

    let mut b2 = A11yTreeBuilder::new();
    let mut f2 = Frame::new(40, 12, &mut pool);
    f2.set_a11y(&mut b2);
    f2.buffer.push_scissor(Rect::new(4, 2, 20, 6));
    push_mermaid_a11y_nodes(&ir, area, &mut f2);
    f2.buffer.pop_scissor();
    f2.finish_a11y();
    drop(f2);
    let root2 = b2.build().root().map(|n| n.id);
    assert!(root1.is_some());
    assert_eq!(
        root1, root2,
        "scissor clipping must not churn Mermaid a11y root ID"
    );

    let mut b3 = A11yTreeBuilder::new();
    let mut f3 = Frame::new(40, 12, &mut pool);
    f3.set_a11y(&mut b3);
    f3.set_degradation(DegradationLevel::SkipFrame);
    push_mermaid_a11y_nodes(&ir, area, &mut f3);
    f3.finish_a11y();
    drop(f3);
    assert!(
        b3.build().is_empty(),
        "SkipFrame must not push Mermaid a11y nodes"
    );
}

#[cfg(all(feature = "markdown", feature = "diagram"))]
#[test]
fn markdown_mermaid_error_panel_downgrades_borders_to_ascii_under_simple_borders() {
    use ftui_extras::markdown::MarkdownRenderer;
    let renderer = MarkdownRenderer::new();
    let bad_md = "```mermaid\nthis is not valid mermaid syntax !!!\n```\n";
    for level in [DegradationLevel::SimpleBorders, DegradationLevel::NoStyling] {
        let text = renderer.render_with_degradation(bad_md, level);
        let plain = text.to_plain_text();
        assert!(
            !plain.contains('╔') && !plain.contains('╗') && !plain.contains('═'),
            "Mermaid error panel under {level:?} must use ASCII borders, got:\n{plain}"
        );
    }
}

#[cfg(all(feature = "canvas", feature = "doom", feature = "quake"))]
#[test]
fn doom_and_quake_framebuffer_blit_handles_huge_stride_without_panic() {
    use ftui_extras::canvas::Painter;
    use ftui_extras::doom::DoomFramebuffer;
    use ftui_extras::quake::QuakeFramebuffer;

    let mut doom_fb = DoomFramebuffer::new(32, 24);
    doom_fb.clear(PackedRgba::rgb(12, 34, 56));
    let mut p1 = Painter::new(16, 12, ftui_extras::canvas::Mode::HalfBlock);
    #[cfg(target_pointer_width = "64")]
    doom_fb.blit_to_painter(&mut p1, 1usize << 32);
    doom_fb.blit_to_painter(&mut p1, usize::MAX);

    let mut quake_fb = QuakeFramebuffer::new(32, 24);
    quake_fb.clear(PackedRgba::rgb(56, 34, 12));
    let mut p2 = Painter::new(16, 12, ftui_extras::canvas::Mode::HalfBlock);
    #[cfg(target_pointer_width = "64")]
    quake_fb.blit_to_painter(&mut p2, 1usize << 32);
    quake_fb.blit_to_painter(&mut p2, usize::MAX);
}
