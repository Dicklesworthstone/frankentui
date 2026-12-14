#![forbid(unsafe_code)]

//! `ftui-web` provides a WASM-friendly backend implementation for FrankenTUI.
//!
//! Design goals:
//! - **Host-driven I/O**: the embedding environment (JS) pushes input events and size changes.
//! - **Deterministic time**: the host advances a monotonic clock explicitly.
//! - **No blocking / no threads**: suitable for `wasm32-unknown-unknown`.
//!
//! This crate intentionally does not bind to `wasm-bindgen` yet. The primary
//! purpose is to provide backend building blocks that `frankenterm-web` can
//! wrap with a stable JS API.

#[cfg(feature = "input-parser")]
pub mod input_parser;
pub mod pane_keyboard;
pub mod pane_pointer_capture;
pub mod release_readiness;
pub mod runtime_options;
pub mod sdk_adapter;
pub mod sdk_event_model;
pub mod session_record;
pub mod step_program;

/// Curated web-host pane surface (bd-zpnp5).
///
/// **Decision:** `ftui-web` is the canonical import path for the pane web
/// adapters; the terminal-oriented `ftui::pane` facade deliberately does NOT
/// re-export them. Each host crate curates its own pane surface — this module
/// mirrors the shape of `ftui::pane::keyboard` for the web host — and
/// cross-host behavioral alignment is guaranteed by the parity contract
/// (`docs/spec/pane-parity-contract-and-program.md`) plus the
/// `pane_cross_host_parity` suite, not by a unified import path. Rationale
/// and the supported-surface listing live in
/// `docs/api/pane-stability-contract.md` (§ Web host surface).
pub mod pane {
    /// Pointer capture: browser pointer events → pane drag/resize semantics.
    pub mod pointer {
        pub use crate::pane_pointer_capture::{
            PanePointerCaptureAdapter, PanePointerCaptureCommand, PanePointerCaptureConfig,
            PanePointerDispatch, PanePointerIgnoredReason, PanePointerLifecyclePhase,
            PanePointerLogEntry, PanePointerLogOutcome,
        };
    }

    /// Browser-safe keyboard bindings + accessibility tree projection.
    pub mod keyboard {
        pub use crate::pane_keyboard::{
            PaneAriaNode, PaneAriaOrientation, PaneAriaRole, PaneWebKeyOutcome,
            PaneWebKeyboardController, key_to_pane_command, pane_accessibility_tree,
        };
    }
}

use core::time::Duration;
use std::collections::VecDeque;

use ftui_backend::{
    Backend, BackendClock, BackendEventSource, BackendFeatures, BackendPresenter, ScreenMode,
};
use ftui_core::event::Event;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::cell::{Cell, CellAttrs, CellContent};
use ftui_render::diff::BufferDiff;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;

const GRAPHEME_FALLBACK_CODEPOINT: u32 = '□' as u32;
const ATTR_STYLE_MASK: u32 = 0xFF;
const ATTR_LINK_ID_MAX: u32 = CellAttrs::LINK_ID_MAX;
const WEB_PATCH_CELL_BYTES: u64 = 16;
const PATCH_HASH_ALGO: &str = "fnv1a64";
const FNV64_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
const FNV64_PRIME: u64 = 0x100000001b3;

/// Web backend error type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WebBackendError {
    /// Generic unsupported operation.
    Unsupported(&'static str),
    /// Presenter failed while rendering, logging, flushing, or shutting down.
    Presenter(String),
    /// Input was rejected before admission. The caller retains ownership of
    /// the event and can retry after draining the queue.
    InputQueueFull {
        /// Which bound prevented admission.
        limit: WebInputLimit,
        /// The event that was not accepted.
        event: Event,
    },
}

/// Resource bound enforced by the host-driven input queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WebInputLimit {
    /// The pending event count reached its bound.
    Events,
    /// Retained paste, IME and clipboard allocations would exceed the byte bound.
    PayloadBytes,
}

impl core::fmt::Display for WebBackendError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Unsupported(msg) => write!(f, "unsupported: {msg}"),
            Self::Presenter(msg) => write!(f, "web presenter error: {msg}"),
            Self::InputQueueFull { limit, .. } => {
                write!(f, "input queue full ({limit:?}); drain before retrying")
            }
        }
    }
}

impl std::error::Error for WebBackendError {}

/// Deterministic monotonic clock controlled by the host.
#[derive(Debug, Default, Clone)]
pub struct DeterministicClock {
    now: Duration,
}

impl DeterministicClock {
    /// Create a clock starting at `0`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            now: Duration::ZERO,
        }
    }

    /// Set current monotonic time.
    pub fn set(&mut self, now: Duration) {
        self.now = now;
    }

    /// Advance monotonic time by `dt`.
    pub fn advance(&mut self, dt: Duration) {
        self.now = self.now.saturating_add(dt);
    }
}

impl BackendClock for DeterministicClock {
    fn now_mono(&self) -> Duration {
        self.now
    }
}

/// Host-driven event source for WASM.
///
/// The host is responsible for pushing [`Event`] values and updating size.
#[derive(Debug)]
pub struct WebEventSource {
    size: (u16, u16),
    features: BackendFeatures,
    queue: VecDeque<Event>,
    queued_payload_bytes: usize,
}

impl Clone for WebEventSource {
    fn clone(&self) -> Self {
        let queue = self.queue.clone();
        // String::clone may reduce spare capacity; account for the allocations
        // actually retained by the clone rather than copying the original sum.
        let queued_payload_bytes = queue.iter().map(event_payload_bytes).sum();
        Self {
            size: self.size,
            features: self.features,
            queue,
            queued_payload_bytes,
        }
    }
}

fn event_payload_bytes(event: &Event) -> usize {
    match event {
        Event::Paste(paste) => paste.text.capacity(),
        Event::Ime(ime) => ime.text.capacity(),
        Event::Clipboard(clipboard) => clipboard.content.capacity(),
        Event::TerminalResponse(resp) => match resp {
            ftui_core::event::TerminalResponse::Dcs { payload, .. }
            | ftui_core::event::TerminalResponse::Apc { payload, .. } => payload.capacity(),
            ftui_core::event::TerminalResponse::CellSize { .. } => 0,
        },
        Event::Key(_) | Event::Mouse(_) | Event::Resize { .. } | Event::Focus(_) | Event::Tick => 0,
    }
}

impl WebEventSource {
    /// Maximum pending events. Accepted input is never evicted to admit new input.
    pub const MAX_EVENTS: usize = 4096;
    /// Maximum retained payload allocation bytes (including String spare capacity).
    pub const MAX_PAYLOAD_BYTES: usize = 1024 * 1024;

    /// Create a new event source with an initial size.
    #[must_use]
    pub fn new(width: u16, height: u16) -> Self {
        Self {
            size: (width, height),
            features: BackendFeatures::default(),
            queue: VecDeque::new(),
            queued_payload_bytes: 0,
        }
    }

    /// Update the current size.
    pub fn set_size(&mut self, width: u16, height: u16) {
        self.size = (width, height);
    }

    /// Read back the currently requested backend features.
    #[must_use]
    pub const fn features(&self) -> BackendFeatures {
        self.features
    }

    /// Admit a canonical event without evicting previously accepted input.
    ///
    /// On overflow, returns the rejected event. Drain pending events before
    /// retrying; an oversized individual payload must be rejected by the host.
    pub fn push_event(&mut self, event: Event) -> Result<(), WebBackendError> {
        if self.queue.len() >= Self::MAX_EVENTS {
            return Err(WebBackendError::InputQueueFull {
                limit: WebInputLimit::Events,
                event,
            });
        }
        let payload_bytes = event_payload_bytes(&event);
        if payload_bytes > Self::MAX_PAYLOAD_BYTES - self.queued_payload_bytes {
            return Err(WebBackendError::InputQueueFull {
                limit: WebInputLimit::PayloadBytes,
                event,
            });
        }
        self.queued_payload_bytes += payload_bytes;
        self.queue.push_back(event);
        Ok(())
    }

    /// Number of pending accepted events.
    #[must_use]
    pub fn queued_events(&self) -> usize {
        self.queue.len()
    }

    /// Total allocation bytes retained by pending text payloads.
    #[must_use]
    pub const fn queued_payload_bytes(&self) -> usize {
        self.queued_payload_bytes
    }

    fn pop_event(&mut self) -> Option<Event> {
        let event = self.queue.pop_front()?;
        self.queued_payload_bytes -= event_payload_bytes(&event);
        Some(event)
    }

    /// Drain pending events in FIFO order. Dropping the iterator early leaves
    /// unconsumed input queued for the next drain or read.
    pub fn drain_events(&mut self) -> impl Iterator<Item = Event> + '_ {
        std::iter::from_fn(|| self.pop_event())
    }
}

impl BackendEventSource for WebEventSource {
    type Error = WebBackendError;

    fn size(&self) -> Result<(u16, u16), Self::Error> {
        Ok(self.size)
    }

    fn set_features(&mut self, features: BackendFeatures) -> Result<(), Self::Error> {
        self.features = features;
        Ok(())
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<bool, Self::Error> {
        // WASM backend is host-driven; we never block.
        let _ = timeout;
        Ok(!self.queue.is_empty())
    }

    fn read_event(&mut self) -> Result<Option<Event>, Self::Error> {
        Ok(self.pop_event())
    }
}

/// Captured presentation outputs for host consumption.
#[derive(Debug, Default, Clone)]
pub struct WebOutputs {
    /// Log lines written by the runtime.
    pub logs: Vec<String>,
    /// Last fully-rendered buffer presented.
    pub last_buffer: Option<Buffer>,
    /// Last emitted incremental/full patch runs in row-major order.
    pub last_patches: Vec<WebPatchRun>,
    /// Aggregate patch upload accounting for the last present.
    pub last_patch_stats: Option<WebPatchStats>,
    /// Deterministic hash of the last patch batch (lazy — computed on first read).
    pub last_patch_hash: Option<String>,
    /// Whether the last present requested a full repaint.
    pub last_full_repaint_hint: bool,
    /// Whether the hash has been computed for the current patches.
    hash_computed: bool,
}

impl WebOutputs {
    /// Compute and return the patch hash, caching the result.
    ///
    /// The hash is computed lazily on first call and cached for subsequent reads.
    pub fn compute_patch_hash(&mut self) -> Option<&str> {
        if !self.hash_computed && !self.last_patches.is_empty() {
            self.last_patch_hash = Some(patch_batch_hash(&self.last_patches));
            self.hash_computed = true;
        }
        self.last_patch_hash.as_deref()
    }
}

impl WebOutputs {
    /// Flatten patch runs for low-overhead JS/WASM bridge transport.
    ///
    /// Cells are emitted as a contiguous `u32` payload in:
    /// `[bg, fg, glyph, attrs]` order. Spans are emitted as `u32` pairs:
    /// `[offset, len, offset, len, ...]`.
    #[must_use]
    pub fn flatten_patches_u32(&self) -> WebFlatPatchBatch {
        let total_cells = self
            .last_patches
            .iter()
            .map(|patch| patch.cells.len())
            .sum::<usize>();
        let mut cells = Vec::with_capacity(total_cells.saturating_mul(4));
        let mut spans = Vec::with_capacity(self.last_patches.len().saturating_mul(2));

        for patch in &self.last_patches {
            spans.push(patch.offset);
            let len = patch.cells.len().min(u32::MAX as usize) as u32;
            spans.push(len);

            for cell in &patch.cells {
                cells.push(cell.bg);
                cells.push(cell.fg);
                cells.push(cell.glyph);
                cells.push(cell.attrs);
            }
        }

        WebFlatPatchBatch { cells, spans }
    }
}

/// One GPU patch cell payload (`bg`, `fg`, `glyph`, `attrs`) matching the
/// `frankenterm-web` `applyPatch` schema.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebPatchCell {
    pub bg: u32,
    pub fg: u32,
    pub glyph: u32,
    pub attrs: u32,
}

/// One contiguous run of changed cells starting at linear `offset`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebPatchRun {
    pub offset: u32,
    pub cells: Vec<WebPatchCell>,
}

/// Compact, flat patch payload for JS/WASM transport.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct WebFlatPatchBatch {
    /// Cell payload in `[bg, fg, glyph, attrs]` order.
    pub cells: Vec<u32>,
    /// Span payload in `[offset, len, offset, len, ...]` order.
    pub spans: Vec<u32>,
}

/// Aggregate patch-upload stats for host instrumentation and JSONL reporting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WebPatchStats {
    pub dirty_cells: u32,
    pub patch_count: u32,
    pub bytes_uploaded: u64,
}

/// WASM presenter that captures buffers and logs for the host.
#[derive(Debug, Clone)]
pub struct WebPresenter {
    caps: TerminalCapabilities,
    outputs: WebOutputs,
    pool: GraphemePool,
    links: LinkRegistry,
    screen_mode: ScreenMode,
    width: u16,
    height: u16,
}

impl WebPresenter {
    /// Create a new presenter with modern capabilities.
    #[must_use]
    pub fn new() -> Self {
        Self {
            caps: TerminalCapabilities::modern(),
            outputs: WebOutputs::default(),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            screen_mode: ScreenMode::default(),
            width: 80,
            height: 24,
        }
    }

    /// Create a new presenter with explicit initial dimensions.
    #[must_use]
    pub fn with_size(width: u16, height: u16) -> Self {
        Self {
            caps: TerminalCapabilities::modern(),
            outputs: WebOutputs::default(),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            screen_mode: ScreenMode::default(),
            width,
            height,
        }
    }

    /// Get captured outputs.
    #[must_use]
    pub const fn outputs(&self) -> &WebOutputs {
        &self.outputs
    }

    /// Mutably access captured outputs.
    pub fn outputs_mut(&mut self) -> &mut WebOutputs {
        &mut self.outputs
    }

    /// Take captured outputs, leaving empty defaults.
    pub fn take_outputs(&mut self) -> WebOutputs {
        std::mem::take(&mut self.outputs)
    }

    /// Reference to the grapheme pool.
    #[must_use]
    pub const fn pool(&self) -> &GraphemePool {
        &self.pool
    }

    /// Mutably access the grapheme pool.
    pub fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    /// Reference to the link registry.
    #[must_use]
    pub const fn links(&self) -> &LinkRegistry {
        &self.links
    }

    /// Mutably access the link registry.
    pub fn links_mut(&mut self) -> &mut LinkRegistry {
        &mut self.links
    }

    /// Mutably access both the grapheme pool and link registry simultaneously.
    pub fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    /// Current width of the presenter.
    #[must_use]
    pub const fn width(&self) -> u16 {
        self.width
    }

    /// Current height of the presenter.
    #[must_use]
    pub const fn height(&self) -> u16 {
        self.height
    }

    /// Flatten patch runs into caller-provided reusable buffers.
    ///
    /// Clears and refills the provided `cells` and `spans` Vecs, reusing
    /// their heap capacity across frames to avoid per-frame allocation.
    pub fn flatten_patches_into(&self, cells: &mut Vec<u32>, spans: &mut Vec<u32>) {
        cells.clear();
        spans.clear();

        let total_cells = self
            .outputs
            .last_patches
            .iter()
            .map(|p| p.cells.len())
            .sum::<usize>();
        cells.reserve(total_cells.saturating_mul(4));
        spans.reserve(self.outputs.last_patches.len().saturating_mul(2));

        for patch in &self.outputs.last_patches {
            spans.push(patch.offset);
            let len = patch.cells.len().min(u32::MAX as usize) as u32;
            spans.push(len);

            for cell in &patch.cells {
                cells.push(cell.bg);
                cells.push(cell.fg);
                cells.push(cell.glyph);
                cells.push(cell.attrs);
            }
        }
    }

    /// Present a frame, taking ownership of the buffer to avoid cloning.
    ///
    /// This is the zero-copy fast path for callers that can give up ownership
    /// (e.g. `StepProgram::render_frame`). The buffer is moved directly into
    /// `last_buffer` instead of being cloned.
    pub fn present_ui_owned(
        &mut self,
        buf: Buffer,
        diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) {
        let patches = build_patch_runs(&buf, diff, full_repaint_hint);
        let stats = patch_batch_stats(&patches);
        self.outputs.last_buffer = Some(buf);
        self.outputs.last_patches = patches;
        self.outputs.last_patch_stats = Some(stats);
        self.outputs.last_patch_hash = None;
        self.outputs.hash_computed = false;
        self.outputs.last_full_repaint_hint = full_repaint_hint;
    }
}

impl Default for WebPresenter {
    fn default() -> Self {
        Self::new()
    }
}

impl BackendPresenter for WebPresenter {
    type Error = WebBackendError;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.caps
    }

    fn write_log(&mut self, text: &str) -> Result<(), Self::Error> {
        self.outputs.logs.push(text.to_owned());
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.width = cols;
        self.height = rows;
    }

    fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    fn set_screen_mode(&mut self, mode: ScreenMode) {
        self.screen_mode = mode;
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        let patches = build_patch_runs(buf, diff, full_repaint_hint);
        let stats = patch_batch_stats(&patches);
        self.outputs.last_buffer = Some(buf.clone());
        self.outputs.last_patches = patches;
        self.outputs.last_patch_stats = Some(stats);
        self.outputs.last_patch_hash = None;
        self.outputs.hash_computed = false;
        self.outputs.last_full_repaint_hint = full_repaint_hint;
        Ok(())
    }

    fn present_ui_owned(
        &mut self,
        buf: Buffer,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> Result<(), Self::Error> {
        let _ = (cursor, cursor_visible);
        self.present_ui_owned(buf, None, false);
        Ok(())
    }
}

#[must_use]
fn fnv1a64_extend(mut hash: u64, bytes: &[u8]) -> u64 {
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(FNV64_PRIME);
    }
    hash
}

#[must_use]
fn cell_to_patch(cell: &Cell) -> WebPatchCell {
    let glyph = match cell.content {
        CellContent::EMPTY | CellContent::CONTINUATION => 0,
        other if other.is_grapheme() => GRAPHEME_FALLBACK_CODEPOINT,
        other => other.as_char().map_or(0, |c| c as u32),
    };
    let style_bits = u32::from(cell.attrs.flags().bits()) & ATTR_STYLE_MASK;
    let link_id = cell.attrs.link_id().min(ATTR_LINK_ID_MAX);
    WebPatchCell {
        bg: cell.bg.0,
        fg: cell.fg.0,
        glyph,
        attrs: style_bits | (link_id << 8),
    }
}

#[must_use]
fn full_buffer_patch(buffer: &Buffer) -> WebPatchRun {
    let cols = buffer.width();
    let rows = buffer.height();
    let total = usize::from(cols) * usize::from(rows);
    let mut cells = Vec::with_capacity(total);
    for y in 0..rows {
        for x in 0..cols {
            cells.push(cell_to_patch(buffer.get_unchecked(x, y)));
        }
    }
    WebPatchRun { offset: 0, cells }
}

#[must_use]
fn diff_to_patches(buffer: &Buffer, diff: &BufferDiff) -> Vec<WebPatchRun> {
    if diff.is_empty() {
        return Vec::new();
    }
    let width = buffer.width();
    let height = buffer.height();
    let cols = u32::from(width);
    // Heuristic: most sparse diffs produce one patch per ~8 dirty cells.
    let est_patches = diff.len().div_ceil(8).max(1);
    let mut patches = Vec::with_capacity(est_patches);
    let mut span_start: u32 = 0;
    let mut span_cells: Vec<WebPatchCell> = Vec::with_capacity(diff.len());
    let mut prev_offset: u32 = 0;
    let mut has_span = false;

    for &(x, y) in diff.changes() {
        // Safety: diffs can become stale across resize; fall back to a full patch.
        if x >= width || y >= height {
            return vec![full_buffer_patch(buffer)];
        }
        let offset = u32::from(y) * cols + u32::from(x);
        if !has_span {
            span_start = offset;
            prev_offset = offset;
            has_span = true;
            span_cells.push(cell_to_patch(buffer.get_unchecked(x, y)));
            continue;
        }
        if offset == prev_offset {
            continue;
        }
        if offset == prev_offset + 1 {
            span_cells.push(cell_to_patch(buffer.get_unchecked(x, y)));
        } else {
            patches.push(WebPatchRun {
                offset: span_start,
                cells: std::mem::take(&mut span_cells),
            });
            span_start = offset;
            span_cells.push(cell_to_patch(buffer.get_unchecked(x, y)));
        }
        prev_offset = offset;
    }
    if !span_cells.is_empty() {
        patches.push(WebPatchRun {
            offset: span_start,
            cells: span_cells,
        });
    }
    patches
}

#[must_use]
fn build_patch_runs(
    buffer: &Buffer,
    diff: Option<&BufferDiff>,
    full_repaint_hint: bool,
) -> Vec<WebPatchRun> {
    if full_repaint_hint {
        return vec![full_buffer_patch(buffer)];
    }
    match diff {
        Some(dirty) => diff_to_patches(buffer, dirty),
        None => vec![full_buffer_patch(buffer)],
    }
}

#[must_use]
fn patch_batch_stats(patches: &[WebPatchRun]) -> WebPatchStats {
    let dirty_cells_u64 = patches
        .iter()
        .map(|patch| patch.cells.len() as u64)
        .sum::<u64>();
    let dirty_cells = dirty_cells_u64.min(u64::from(u32::MAX)) as u32;
    let patch_count = patches.len().min(u32::MAX as usize) as u32;
    let bytes_uploaded = dirty_cells_u64.saturating_mul(WEB_PATCH_CELL_BYTES);
    WebPatchStats {
        dirty_cells,
        patch_count,
        bytes_uploaded,
    }
}

#[must_use]
fn patch_batch_hash(patches: &[WebPatchRun]) -> String {
    let mut hash = FNV64_OFFSET_BASIS;
    let patch_count = u64::try_from(patches.len()).unwrap_or(u64::MAX);
    hash = fnv1a64_extend(hash, &patch_count.to_le_bytes());

    // Pre-allocate a 16-byte buffer for batching cell fields into a single
    // fnv1a64_extend call (4× fewer function calls per cell).
    let mut cell_bytes = [0u8; 16];
    for patch in patches {
        let cell_count = u64::try_from(patch.cells.len()).unwrap_or(u64::MAX);
        hash = fnv1a64_extend(hash, &patch.offset.to_le_bytes());
        hash = fnv1a64_extend(hash, &cell_count.to_le_bytes());
        for cell in &patch.cells {
            cell_bytes[0..4].copy_from_slice(&cell.bg.to_le_bytes());
            cell_bytes[4..8].copy_from_slice(&cell.fg.to_le_bytes());
            cell_bytes[8..12].copy_from_slice(&cell.glyph.to_le_bytes());
            cell_bytes[12..16].copy_from_slice(&cell.attrs.to_le_bytes());
            hash = fnv1a64_extend(hash, &cell_bytes);
        }
    }

    format!("{PATCH_HASH_ALGO}:{hash:016x}")
}

/// A minimal, host-driven WASM backend.
///
/// This backend is intended to be driven by a JS host:
/// - push events via [`Self::events_mut`]
/// - advance time via [`Self::clock_mut`]
/// - read rendered buffers via [`Self::presenter_mut`]
#[derive(Debug, Clone)]
pub struct WebBackend<P = WebPresenter> {
    clock: DeterministicClock,
    events: WebEventSource,
    presenter: P,
}

impl WebBackend<WebPresenter> {
    /// Create a backend with an initial size and the default [`WebPresenter`].
    #[must_use]
    pub fn new(width: u16, height: u16) -> Self {
        Self::with_presenter(width, height, WebPresenter::with_size(width, height))
    }
}

impl<P: BackendPresenter<Error = WebBackendError>> WebBackend<P> {
    /// Create a backend with an initial size and a caller-supplied [`BackendPresenter`].
    #[must_use]
    pub fn with_presenter(width: u16, height: u16, mut presenter: P) -> Self {
        presenter.resize(width, height);
        Self {
            clock: DeterministicClock::new(),
            events: WebEventSource::new(width, height),
            presenter,
        }
    }

    /// Mutably access the clock.
    pub fn clock_mut(&mut self) -> &mut DeterministicClock {
        &mut self.clock
    }

    /// Mutably access the event source.
    pub fn events_mut(&mut self) -> &mut WebEventSource {
        &mut self.events
    }

    /// Access the presenter.
    #[must_use]
    pub const fn presenter(&self) -> &P {
        &self.presenter
    }

    /// Mutably access the presenter.
    pub fn presenter_mut(&mut self) -> &mut P {
        &mut self.presenter
    }

    /// Consume the backend and return its presenter.
    #[must_use]
    pub fn into_presenter(self) -> P {
        self.presenter
    }
}

impl<P: BackendPresenter<Error = WebBackendError>> Backend for WebBackend<P> {
    type Error = WebBackendError;

    type Clock = DeterministicClock;
    type Events = WebEventSource;

    fn clock(&self) -> &Self::Clock {
        &self.clock
    }

    fn events(&mut self) -> &mut Self::Events {
        &mut self.events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_core::event::{
        ClipboardEvent, ClipboardSource, ImeEvent, KeyCode, KeyEvent, PasteEvent,
    };
    use ftui_render::cell::Cell;

    use pretty_assertions::assert_eq;

    #[test]
    fn deterministic_clock_advances_monotonically() {
        let mut c = DeterministicClock::new();
        assert_eq!(c.now_mono(), Duration::ZERO);

        c.advance(Duration::from_millis(10));
        assert_eq!(c.now_mono(), Duration::from_millis(10));

        c.advance(Duration::from_millis(5));
        assert_eq!(c.now_mono(), Duration::from_millis(15));

        // Saturation: don't panic or wrap.
        c.set(Duration::MAX);
        c.advance(Duration::from_secs(1));
        assert_eq!(c.now_mono(), Duration::MAX);
    }

    #[test]
    fn web_event_source_fifo_queue() {
        let mut ev = WebEventSource::new(80, 24);
        assert_eq!(ev.size().unwrap(), (80, 24));
        assert_eq!(ev.poll_event(Duration::from_millis(0)).unwrap(), false);

        ev.push_event(Event::Tick).unwrap();
        ev.push_event(Event::Resize {
            width: 100,
            height: 40,
        })
        .unwrap();

        assert_eq!(ev.poll_event(Duration::from_millis(0)).unwrap(), true);
        assert_eq!(ev.read_event().unwrap(), Some(Event::Tick));
        assert_eq!(
            ev.read_event().unwrap(),
            Some(Event::Resize {
                width: 100,
                height: 40,
            })
        );
        assert_eq!(ev.read_event().unwrap(), None);
    }

    #[test]
    fn presenter_captures_logs_and_last_buffer() {
        let mut p = WebPresenter::new();
        p.write_log("hello").unwrap();
        p.write_log("world").unwrap();

        let buf = Buffer::new(2, 2);
        p.present_ui(&buf, None, true).unwrap();

        let mut outputs = p.take_outputs();
        assert_eq!(outputs.logs, vec!["hello", "world"]);
        assert_eq!(outputs.last_full_repaint_hint, true);
        assert_eq!(outputs.last_buffer.as_ref().unwrap().width(), 2);
        assert_eq!(outputs.last_patches.len(), 1);
        let stats = outputs.last_patch_stats.expect("stats should be present");
        assert_eq!(stats.patch_count, 1);
        assert_eq!(stats.dirty_cells, 4);
        assert_eq!(stats.bytes_uploaded, 64);
        let hash = outputs
            .compute_patch_hash()
            .expect("hash should be present");
        assert!(hash.starts_with("fnv1a64:"));
    }

    #[test]
    fn presenter_emits_incremental_patch_runs_from_diff() {
        let mut presenter = WebPresenter::new();
        let old = Buffer::new(6, 2);
        presenter.present_ui(&old, None, true).unwrap();

        let mut next = Buffer::new(6, 2);
        next.set_raw(2, 0, Cell::from_char('A'));
        next.set_raw(3, 0, Cell::from_char('B'));
        next.set_raw(0, 1, Cell::from_char('C'));
        let diff = BufferDiff::compute(&old, &next);
        presenter.present_ui(&next, Some(&diff), false).unwrap();

        let mut outputs = presenter.take_outputs();
        assert_eq!(outputs.last_full_repaint_hint, false);
        assert_eq!(outputs.last_patches.len(), 2);
        assert_eq!(outputs.last_patches[0].offset, 2);
        assert_eq!(outputs.last_patches[0].cells.len(), 2);
        assert_eq!(outputs.last_patches[1].offset, 6);
        assert_eq!(outputs.last_patches[1].cells.len(), 1);
        let stats = outputs.last_patch_stats.expect("stats should be present");
        assert_eq!(stats.patch_count, 2);
        assert_eq!(stats.dirty_cells, 3);
        assert_eq!(stats.bytes_uploaded, 48);
        let hash = outputs
            .compute_patch_hash()
            .expect("hash should be present");
        assert!(hash.starts_with("fnv1a64:"));
    }

    #[test]
    fn stale_diff_falls_back_to_full_patch() {
        let old = Buffer::new(4, 2);
        let mut next = Buffer::new(4, 2);
        next.set_raw(3, 1, Cell::from_char('X'));
        let stale_diff = BufferDiff::compute(&old, &next);

        let resized = Buffer::new(2, 1);
        let patches = build_patch_runs(&resized, Some(&stale_diff), false);

        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].offset, 0);
        assert_eq!(patches[0].cells.len(), 2);
    }

    #[test]
    fn patch_batch_hash_is_deterministic() {
        let patches = vec![
            WebPatchRun {
                offset: 2,
                cells: vec![
                    WebPatchCell {
                        bg: 0x1122_3344,
                        fg: 0x5566_7788,
                        glyph: 'A' as u32,
                        attrs: 0x0000_0001,
                    },
                    WebPatchCell {
                        bg: 0x1122_3344,
                        fg: 0x5566_7788,
                        glyph: 'B' as u32,
                        attrs: 0x0000_0002,
                    },
                ],
            },
            WebPatchRun {
                offset: 10,
                cells: vec![WebPatchCell {
                    bg: 0xAABB_CCDD,
                    fg: 0xDDEE_FF00,
                    glyph: '中' as u32,
                    attrs: 0x0000_0010,
                }],
            },
        ];

        let hash_a = patch_batch_hash(&patches);
        let hash_b = patch_batch_hash(&patches);
        assert_eq!(hash_a, hash_b);
        assert!(hash_a.starts_with("fnv1a64:"));
    }

    #[test]
    fn patch_batch_hash_changes_with_patch_payload() {
        let baseline = vec![WebPatchRun {
            offset: 4,
            cells: vec![WebPatchCell {
                bg: 0x0000_00FF,
                fg: 0xFFFF_FFFF,
                glyph: 'x' as u32,
                attrs: 0x0000_0001,
            }],
        }];
        let mut changed = baseline.clone();
        changed[0].offset = 5;

        let base_hash = patch_batch_hash(&baseline);
        let changed_hash = patch_batch_hash(&changed);
        assert_ne!(base_hash, changed_hash);

        changed[0].offset = 4;
        changed[0].cells[0].glyph = 'y' as u32;
        let changed_glyph_hash = patch_batch_hash(&changed);
        assert_ne!(base_hash, changed_glyph_hash);
    }

    #[test]
    fn flatten_patches_u32_emits_row_major_cells_and_spans() {
        let outputs = WebOutputs {
            last_patches: vec![
                WebPatchRun {
                    offset: 2,
                    cells: vec![
                        WebPatchCell {
                            bg: 10,
                            fg: 11,
                            glyph: 12,
                            attrs: 13,
                        },
                        WebPatchCell {
                            bg: 20,
                            fg: 21,
                            glyph: 22,
                            attrs: 23,
                        },
                    ],
                },
                WebPatchRun {
                    offset: 9,
                    cells: vec![WebPatchCell {
                        bg: 30,
                        fg: 31,
                        glyph: 32,
                        attrs: 33,
                    }],
                },
            ],
            ..WebOutputs::default()
        };

        let flat = outputs.flatten_patches_u32();
        assert_eq!(flat.spans, vec![2, 2, 9, 1]);
        assert_eq!(
            flat.cells,
            vec![
                10, 11, 12, 13, //
                20, 21, 22, 23, //
                30, 31, 32, 33
            ]
        );
    }

    #[test]
    fn flatten_patches_u32_handles_empty_payload() {
        let outputs = WebOutputs::default();
        let flat = outputs.flatten_patches_u32();
        assert!(flat.cells.is_empty());
        assert!(flat.spans.is_empty());
    }

    // --- WebBackendError ---

    #[test]
    fn web_backend_error_display() {
        let err = WebBackendError::Unsupported("test op");
        assert_eq!(format!("{err}"), "unsupported: test op");
    }

    #[test]
    fn web_backend_error_is_std_error() {
        let err = WebBackendError::Unsupported("foo");
        let _: &dyn std::error::Error = &err;
    }

    #[test]
    fn web_backend_error_eq() {
        assert_eq!(
            WebBackendError::Unsupported("a"),
            WebBackendError::Unsupported("a")
        );
        assert_ne!(
            WebBackendError::Unsupported("a"),
            WebBackendError::Unsupported("b")
        );
    }

    // --- DeterministicClock ---

    #[test]
    fn clock_set_overrides_current() {
        let mut c = DeterministicClock::new();
        c.set(Duration::from_secs(42));
        assert_eq!(c.now_mono(), Duration::from_secs(42));
    }

    #[test]
    fn clock_default_is_zero() {
        let c = DeterministicClock::default();
        assert_eq!(c.now_mono(), Duration::ZERO);
    }

    #[test]
    fn clock_clone() {
        let mut c = DeterministicClock::new();
        c.advance(Duration::from_millis(100));
        let c2 = c.clone();
        assert_eq!(c2.now_mono(), Duration::from_millis(100));
    }

    // --- WebEventSource ---

    #[test]
    fn event_source_set_size() {
        let mut ev = WebEventSource::new(80, 24);
        ev.set_size(120, 50);
        assert_eq!(ev.size().unwrap(), (120, 50));
    }

    #[test]
    fn event_source_drain_events() {
        let mut ev = WebEventSource::new(80, 24);
        ev.push_event(Event::Tick).unwrap();
        ev.push_event(Event::Tick).unwrap();

        let drained: Vec<_> = ev.drain_events().collect();
        assert_eq!(drained.len(), 2);
        assert_eq!(ev.poll_event(Duration::ZERO).unwrap(), false);
    }

    #[test]
    fn event_source_count_limit_preserves_every_accepted_event_and_retry_order() {
        let mut source = WebEventSource::new(80, 24);
        let accepted: Vec<_> = (0..WebEventSource::MAX_EVENTS)
            .map(|index| {
                Event::Key(KeyEvent::new(KeyCode::Char(
                    char::from_u32(0x1000 + index as u32).unwrap(),
                )))
            })
            .collect();
        for event in &accepted {
            source.push_event(event.clone()).unwrap();
        }
        let tail = Event::Paste(PasteEvent::bracketed("rejected tail: 日本語 👩‍💻"));
        let error = source.push_event(tail.clone()).unwrap_err();
        assert_eq!(
            error,
            WebBackendError::InputQueueFull {
                limit: WebInputLimit::Events,
                event: tail.clone(),
            }
        );
        assert_eq!(source.queued_events(), WebEventSource::MAX_EVENTS);
        assert_eq!(source.queued_payload_bytes(), 0);
        assert_eq!(source.read_event().unwrap(), Some(accepted[0].clone()));
        let WebBackendError::InputQueueFull { event, .. } = error else {
            unreachable!();
        };
        source.push_event(event).unwrap();
        let delivered: Vec<_> = source.drain_events().collect();
        assert_eq!(&delivered[..delivered.len() - 1], &accepted[1..]);
        assert_eq!(delivered.last(), Some(&tail));
        assert_eq!(source.queued_events(), 0);
        assert_eq!(source.queued_payload_bytes(), 0);
    }

    #[test]
    fn event_source_bounds_cumulative_paste_ime_and_clipboard_allocations() {
        let half = "x".repeat(WebEventSource::MAX_PAYLOAD_BYTES / 2);
        let events = [
            Event::Paste(PasteEvent::bracketed(half.clone())),
            Event::Ime(ImeEvent::commit(half.clone())),
            Event::Clipboard(ClipboardEvent::new(half, ClipboardSource::Osc52)),
        ];
        for event in events {
            let mut source = WebEventSource::new(80, 24);
            source.push_event(event.clone()).unwrap();
            source.push_event(event.clone()).unwrap();
            assert_eq!(
                source.queued_payload_bytes(),
                WebEventSource::MAX_PAYLOAD_BYTES
            );
            let error = source.push_event(event.clone()).unwrap_err();
            assert_eq!(
                error,
                WebBackendError::InputQueueFull {
                    limit: WebInputLimit::PayloadBytes,
                    event: event.clone(),
                }
            );
            // A byte-full queue can still admit non-text control input.
            source.push_event(Event::Focus(false)).unwrap();
            assert_eq!(source.read_event().unwrap(), Some(event.clone()));
            let WebBackendError::InputQueueFull { event: retry, .. } = error else {
                unreachable!();
            };
            source.push_event(retry).unwrap();
            assert_eq!(
                source.drain_events().collect::<Vec<_>>(),
                vec![event.clone(), Event::Focus(false), event]
            );
            assert_eq!(source.queued_payload_bytes(), 0);
        }
    }

    #[test]
    fn event_source_rejects_oversized_allocation_without_retaining_or_logging_text() {
        let mut text = String::with_capacity(WebEventSource::MAX_PAYLOAD_BYTES + 1);
        text.push_str("private clipboard text");
        let event = Event::Clipboard(ClipboardEvent::new(text, ClipboardSource::Unknown));
        let allocation = event_payload_bytes(&event);
        let mut source = WebEventSource::new(80, 24);
        let error = source.push_event(event).unwrap_err();
        assert_eq!(
            error.to_string(),
            "input queue full (PayloadBytes); drain before retrying"
        );
        let WebBackendError::InputQueueFull { limit, event } = error else {
            unreachable!();
        };
        assert_eq!(limit, WebInputLimit::PayloadBytes);
        assert_eq!(event_payload_bytes(&event), allocation);
        assert_eq!(source.queued_events(), 0);
        assert_eq!(source.queued_payload_bytes(), 0);
        source.push_event(Event::Ime(ImeEvent::cancel())).unwrap();
        assert_eq!(
            source.read_event().unwrap(),
            Some(Event::Ime(ImeEvent::cancel()))
        );
    }

    #[test]
    fn event_source_partial_drain_and_clone_account_for_actual_allocations() {
        let mut text = String::with_capacity(4096);
        text.push('中');
        let allocation = text.capacity();
        let mut source = WebEventSource::new(80, 24);
        source.push_event(Event::Tick).unwrap();
        source
            .push_event(Event::Paste(PasteEvent::bracketed(text)))
            .unwrap();
        {
            let mut drain = source.drain_events();
            assert_eq!(drain.next(), Some(Event::Tick));
        }
        assert_eq!(source.queued_events(), 1);
        assert_eq!(source.queued_payload_bytes(), allocation);
        let mut cloned = source.clone();
        let clone_bytes = cloned.queued_payload_bytes();
        let delivered = cloned.read_event().unwrap().unwrap();
        assert_eq!(clone_bytes, event_payload_bytes(&delivered));
        assert_eq!(delivered, Event::Paste(PasteEvent::bracketed("中")));
        assert_eq!(cloned.queued_payload_bytes(), 0);
        assert_eq!(source.queued_payload_bytes(), allocation);
        assert_eq!(source.read_event().unwrap(), Some(delivered));
        assert_eq!(source.queued_payload_bytes(), 0);
    }

    #[test]
    fn event_source_features() {
        let mut ev = WebEventSource::new(80, 24);
        let f = BackendFeatures::default();
        ev.set_features(f).unwrap();
        let _ = ev.features(); // should not panic
    }

    #[test]
    fn event_source_empty_read_returns_none() {
        let mut ev = WebEventSource::new(80, 24);
        assert_eq!(ev.read_event().unwrap(), None);
    }

    // --- WebPresenter ---

    #[test]
    fn presenter_default_is_new() {
        let a = WebPresenter::new();
        let b = WebPresenter::default();
        assert!(a.outputs().logs.is_empty());
        assert!(b.outputs().logs.is_empty());
    }

    #[test]
    fn presenter_outputs_accessor() {
        let mut p = WebPresenter::new();
        p.write_log("test").unwrap();
        assert_eq!(p.outputs().logs.len(), 1);
    }

    #[test]
    fn presenter_outputs_mut() {
        let mut p = WebPresenter::new();
        p.outputs_mut().logs.push("manual".to_string());
        assert_eq!(p.outputs().logs, vec!["manual"]);
    }

    #[test]
    fn presenter_take_outputs_clears() {
        let mut p = WebPresenter::new();
        p.write_log("a").unwrap();
        let taken = p.take_outputs();
        assert_eq!(taken.logs, vec!["a"]);
        assert!(p.outputs().logs.is_empty());
    }

    #[test]
    fn presenter_capabilities_are_modern() {
        let p = WebPresenter::new();
        let caps = p.capabilities();
        assert!(caps.supports_true_color());
    }

    #[test]
    fn presenter_present_ui_owned() {
        let mut p = WebPresenter::new();
        let buf = Buffer::new(3, 2);
        p.present_ui_owned(buf, None, true);

        let mut out = p.take_outputs();
        assert!(out.last_full_repaint_hint);
        assert_eq!(out.last_buffer.as_ref().unwrap().width(), 3);
        assert_eq!(out.last_patches.len(), 1);
        assert!(out.last_patch_stats.is_some());
        assert!(out.compute_patch_hash().is_some());
    }

    #[test]
    fn presenter_resize_and_screen_mode() {
        let mut p = WebPresenter::new();
        assert_eq!(p.screen_mode(), ScreenMode::default());
        p.set_screen_mode(ScreenMode::AltScreen);
        assert_eq!(p.screen_mode(), ScreenMode::AltScreen);

        p.resize(100, 50);
        assert_eq!(p.width(), 100);
        assert_eq!(p.height(), 50);
    }

    #[test]
    fn presenter_pool_and_links() {
        let mut p = WebPresenter::new();
        let (pool, links) = p.pool_and_links_mut();
        let id = pool.intern("hello", 1);
        let _link = links.register("https://example.com");
        assert_eq!(p.pool_mut().get(id), Some("hello"));
    }

    // --- WebBackend ---

    #[test]
    fn web_backend_construction() {
        let mut wb = WebBackend::new(80, 24);
        assert_eq!(wb.events_mut().size().unwrap(), (80, 24));
        assert_eq!(wb.clock_mut().now_mono(), Duration::ZERO);
    }

    #[test]
    fn web_backend_implements_backend_trait() {
        let mut wb = WebBackend::new(80, 24);
        // Verify Backend trait methods
        let _ = wb.clock();
        let _ = wb.events();
        let _ = wb.presenter();
    }

    // --- patch_batch_stats ---

    #[test]
    fn patch_batch_stats_empty() {
        let stats = patch_batch_stats(&[]);
        assert_eq!(stats.dirty_cells, 0);
        assert_eq!(stats.patch_count, 0);
        assert_eq!(stats.bytes_uploaded, 0);
    }

    #[test]
    fn patch_batch_stats_counts_cells() {
        let patches = vec![
            WebPatchRun {
                offset: 0,
                cells: vec![
                    WebPatchCell {
                        bg: 0,
                        fg: 0,
                        glyph: 0,
                        attrs: 0,
                    };
                    3
                ],
            },
            WebPatchRun {
                offset: 10,
                cells: vec![WebPatchCell {
                    bg: 0,
                    fg: 0,
                    glyph: 0,
                    attrs: 0,
                }],
            },
        ];
        let stats = patch_batch_stats(&patches);
        assert_eq!(stats.dirty_cells, 4);
        assert_eq!(stats.patch_count, 2);
        assert_eq!(stats.bytes_uploaded, 64); // 4 cells * 16 bytes
    }

    // --- patch_batch_hash ---

    #[test]
    fn patch_hash_empty_is_deterministic() {
        let a = patch_batch_hash(&[]);
        let b = patch_batch_hash(&[]);
        assert_eq!(a, b);
        assert!(a.starts_with("fnv1a64:"));
    }

    // --- build_patch_runs ---

    #[test]
    fn build_patch_runs_full_repaint_hint() {
        let buf = Buffer::new(2, 2);
        let patches = build_patch_runs(&buf, None, true);
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].offset, 0);
        assert_eq!(patches[0].cells.len(), 4);
    }

    #[test]
    fn build_patch_runs_no_diff_triggers_full() {
        let buf = Buffer::new(3, 1);
        let patches = build_patch_runs(&buf, None, false);
        // None diff → full buffer patch
        assert_eq!(patches.len(), 1);
        assert_eq!(patches[0].cells.len(), 3);
    }

    // --- WebOutputs default ---

    #[test]
    fn web_outputs_default_is_empty() {
        let out = WebOutputs::default();
        assert!(out.logs.is_empty());
        assert!(out.last_buffer.is_none());
        assert!(out.last_patches.is_empty());
        assert!(out.last_patch_stats.is_none());
        assert!(out.last_patch_hash.is_none());
        assert!(!out.last_full_repaint_hint);
    }

    // --- cell_to_patch ---

    #[test]
    fn cell_to_patch_empty_cell() {
        let cell = Cell::default();
        let patch = cell_to_patch(&cell);
        // Empty cell should have glyph=0
        assert_eq!(patch.glyph, 0);
    }

    #[test]
    fn cell_to_patch_ascii_char() {
        let cell = Cell::from_char('A');
        let patch = cell_to_patch(&cell);
        assert_eq!(patch.glyph, 'A' as u32);
    }

    #[test]
    fn cell_to_patch_preserves_max_link_id() {
        use ftui_render::cell::{CellAttrs, StyleFlags};

        let cell = Cell::from_char('L').with_attrs(CellAttrs::new(
            StyleFlags::UNDERLINE,
            CellAttrs::LINK_ID_MAX,
        ));
        let patch = cell_to_patch(&cell);

        assert_eq!(patch.attrs >> 8, CellAttrs::LINK_ID_MAX);
    }

    #[test]
    fn web_presenter_default_trait_methods_are_neutral() {
        let mut presenter = WebPresenter::default();
        BackendPresenter::resize(&mut presenter, 120, 40);
        assert_eq!(presenter.width, 120);
        assert_eq!(presenter.height, 40);

        let mode = ScreenMode::Inline { ui_height: 8 };
        BackendPresenter::set_screen_mode(&mut presenter, mode);
        assert_eq!(BackendPresenter::screen_mode(&presenter), mode);

        BackendPresenter::write_log(&mut presenter, "hello").unwrap();
        assert_eq!(presenter.outputs().logs, vec!["hello".to_string()]);
    }
}
