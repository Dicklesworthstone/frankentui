#![forbid(unsafe_code)]

//! Native graphical [`BackendPresenter`] adapter backed by [`GlyphCellRasterizer`].
//!
//! Connects a real [`Program`](crate::Program) to an injected font, shaper, and
//! coverage-mask provider without opening a TTY or emitting any terminal escape
//! sequences. Ordinary terminal presenters (`TerminalPresenter`, `TerminalWriter`)
//! remain completely decoupled from font/rasterization types.

use std::io;

use ftui_backend::BackendPresenter;
use ftui_core::geometry::Rect;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::cell::PackedRgba;
use ftui_render::diff::BufferDiff;
use ftui_render::glyph_presenter::{
    GlyphCellRasterizer, GlyphDegradationStats, GlyphFontProvider, GlyphMaskProvider, GlyphShaper,
    GlyphSurface,
};
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_runtime_screen::ScreenMode;

use crate::terminal_writer as ftui_runtime_screen;

/// Native cell-to-glyph [`BackendPresenter`] driving an RGBA8 [`GlyphSurface`]
/// with zero terminal escape output.
pub struct NativeGlyphPresenter<F, S, M> {
    rasterizer: GlyphCellRasterizer<F, S, M>,
    pool: GraphemePool,
    links: LinkRegistry,
    capabilities: TerminalCapabilities,
    screen_mode: ScreenMode,
    prev_buffer: Option<Buffer>,
    presented_frames: u64,
    flush_count: u64,
    shutdown_count: u64,
    logs: Vec<String>,
}

impl<F, S, M> NativeGlyphPresenter<F, S, M>
where
    F: GlyphFontProvider,
    S: GlyphShaper,
    M: GlyphMaskProvider,
{
    /// Construct a native cell-to-glyph presenter for an initial `cols x rows` surface.
    #[must_use]
    pub fn new(cols: u16, rows: u16, font: F, shaper: S, mask_provider: M) -> Self {
        Self {
            rasterizer: GlyphCellRasterizer::new(cols, rows, font, shaper, mask_provider),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            capabilities: TerminalCapabilities::basic(),
            screen_mode: ScreenMode::AltScreen,
            prev_buffer: None,
            presented_frames: 0,
            flush_count: 0,
            shutdown_count: 0,
            logs: Vec::new(),
        }
    }

    /// Configure default foreground and background colors for transparent cells.
    pub fn set_default_colors(&mut self, fg: PackedRgba, bg: PackedRgba) {
        self.rasterizer.set_default_colors(fg, bg);
    }

    /// Restrict rendering and occupied-span updates to `rect` in cell coordinates.
    pub fn set_clip_rect(&mut self, rect: Option<Rect>) {
        self.rasterizer.set_clip_rect(rect);
    }

    /// Active cell-space clip rectangle, if any.
    #[must_use]
    pub const fn clip_rect(&self) -> Option<Rect> {
        self.rasterizer.clip_rect()
    }

    /// Explicitly purge cached coverage masks and force a full repaint on the next frame.
    pub fn invalidate_font(&mut self) {
        self.rasterizer.invalidate_font();
        self.prev_buffer = None;
    }

    /// Borrow the rendered pixel surface and occupied cell spans.
    #[must_use]
    pub const fn surface(&self) -> &GlyphSurface {
        self.rasterizer.surface()
    }

    /// Borrow accumulated degradation, cache, and damage statistics.
    #[must_use]
    pub const fn stats(&self) -> &GlyphDegradationStats {
        self.rasterizer.stats()
    }

    /// Borrow the underlying [`GlyphCellRasterizer`].
    #[must_use]
    pub const fn rasterizer(&self) -> &GlyphCellRasterizer<F, S, M> {
        &self.rasterizer
    }

    /// Mutably borrow the underlying [`GlyphCellRasterizer`].
    pub fn rasterizer_mut(&mut self) -> &mut GlyphCellRasterizer<F, S, M> {
        &mut self.rasterizer
    }

    /// Borrow the last presented cell buffer, if any.
    #[must_use]
    pub fn last_buffer(&self) -> Option<&Buffer> {
        self.prev_buffer.as_ref()
    }

    /// Borrow the presenter's [`GraphemePool`].
    #[must_use]
    pub const fn pool(&self) -> &GraphemePool {
        &self.pool
    }

    /// Number of frames presented through this presenter.
    #[must_use]
    pub const fn presented_frames(&self) -> u64 {
        self.presented_frames
    }

    /// Number of flushes invoked by the runtime.
    #[must_use]
    pub const fn flush_count(&self) -> u64 {
        self.flush_count
    }

    /// Number of shutdown notifications invoked by the runtime.
    #[must_use]
    pub const fn shutdown_count(&self) -> u64 {
        self.shutdown_count
    }

    /// Recorded sanitized log lines (no TTY writes).
    #[must_use]
    pub fn logs(&self) -> &[String] {
        &self.logs
    }

    /// Access the injected font provider.
    pub fn font(&self) -> &F {
        self.rasterizer.font()
    }

    /// Mutably access the injected font provider (e.g. to bump `font_epoch` in-place).
    pub fn font_mut(&mut self) -> &mut F {
        self.rasterizer.font_mut()
    }

    /// Access the injected shaper.
    pub fn shaper(&self) -> &S {
        self.rasterizer.shaper()
    }

    /// Mutably access the injected shaper.
    pub fn shaper_mut(&mut self) -> &mut S {
        self.rasterizer.shaper_mut()
    }

    /// Access the injected mask provider.
    pub fn mask_provider(&self) -> &M {
        self.rasterizer.mask_provider()
    }

    /// Mutably access the injected mask provider.
    pub fn mask_provider_mut(&mut self) -> &mut M {
        self.rasterizer.mask_provider_mut()
    }
}

impl<F, S, M> BackendPresenter for NativeGlyphPresenter<F, S, M>
where
    F: GlyphFontProvider,
    S: GlyphShaper,
    M: GlyphMaskProvider,
{
    type Error = io::Error;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.capabilities
    }

    fn write_log(&mut self, text: &str) -> Result<(), Self::Error> {
        self.logs.push(text.to_owned());
        Ok(())
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        let computed_diff = if diff.is_none() && !full_repaint_hint {
            self.prev_buffer
                .as_ref()
                .filter(|prev| prev.width() == buf.width() && prev.height() == buf.height())
                .map(|prev| BufferDiff::compute(prev, buf))
        } else {
            None
        };
        let effective_diff = diff.or(computed_diff.as_ref());

        self.rasterizer
            .present_buffer(buf, &self.pool, effective_diff, full_repaint_hint);
        self.prev_buffer = Some(buf.clone());
        self.presented_frames += 1;
        Ok(())
    }

    fn present_ui_owned(
        &mut self,
        buf: Buffer,
        _cursor: Option<(u16, u16)>,
        _cursor_visible: bool,
    ) -> Result<(), Self::Error> {
        let computed_diff = self
            .prev_buffer
            .as_ref()
            .filter(|prev| prev.width() == buf.width() && prev.height() == buf.height())
            .map(|prev| BufferDiff::compute(prev, &buf));
        self.rasterizer
            .present_buffer(&buf, &self.pool, computed_diff.as_ref(), false);
        self.prev_buffer = Some(buf);
        self.presented_frames += 1;
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.rasterizer.resize(cols, rows);
        self.prev_buffer = None;
    }

    fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    fn set_screen_mode(&mut self, mode: ScreenMode) {
        self.screen_mode = mode;
    }

    fn begin_link_frame(&mut self) {
        self.links.clear();
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.flush_count += 1;
        Ok(())
    }

    fn begin_shutdown(&mut self) -> Result<(), Self::Error> {
        self.shutdown_count += 1;
        Ok(())
    }
}
