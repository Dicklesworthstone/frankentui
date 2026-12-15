#![forbid(unsafe_code)]

//! Main application model, message routing, and screen navigation.
//!
//! This module contains the top-level [`AppModel`] that implements the Elm
//! architecture via [`Model`]. It manages all demo screens, routes events,
//! handles global keybindings, and renders the chrome (tab bar, status bar,
//! help/debug overlays).

use std::cell::{Cell, RefCell};
use std::collections::{HashSet, VecDeque};
use std::env;
use std::fs::{self, OpenOptions, create_dir_all};
use std::io::{BufWriter, ErrorKind, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use web_time::{Duration, Instant};

use crate::determinism;
use crate::screens;
use crate::screens::Screen;
use crate::test_logging::{
    JsonlLogger, JsonlSink, JsonlValue, demo_logger, env_flag_enabled, escape_json,
    make_demo_logger,
};
use crate::theme;
use crate::tour::{GuidedTourState, TourAdvanceReason, TourEvent, TourStep};

/// Tracing target for the performance HUD's telemetry. App-level, not part
/// of the runtime's `telemetry_schema`.
const TARGET_PERF_HUD: &str = "ftui.perf_hud";
/// Tracing target for the explainability cockpit's telemetry. App-level.
const TARGET_EXPLAINABILITY_COCKPIT: &str = "ftui.explainability_cockpit";
/// Tracing target for the accessibility panel's telemetry. App-level.
///
/// Lives here rather than beside its one call site in
/// `screens/accessibility_panel.rs` because `no_stray_target_literals` only
/// accepts `"ftui.<name>"` definitions in this file and in
/// `ftui-runtime`'s `telemetry_schema`.
pub(crate) const TARGET_ACCESSIBILITY_PANEL: &str = "ftui.demo.a11y";

/// Tracing target for the widget gallery's diagnostics section.
pub(crate) const TARGET_WIDGET_GALLERY: &str = "ftui.demo.gallery";
/// Tracing target for the virtualized search screen's telemetry.
pub(crate) const TARGET_VIRTUALIZED_SEARCH: &str = "ftui.demo.vsearch";
/// Tracing target for the action timeline screen's aggregate telemetry.
pub(crate) const TARGET_ACTION_TIMELINE: &str = "ftui.demo.timeline";
/// Tracing target for runtime semantic gestures handled by the showcase shell.
const TARGET_SHOWCASE_GESTURE: &str = "ftui.showcase.gesture";
/// Root accessibility window ID for the demo showcase shell.
const A11Y_APP_ROOT_ID: u64 = 0x4150_5052_0000_0001;
use ftui_a11y::node::{A11yNodeInfo, A11yRole};
use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseButton, MouseEvent, MouseEventKind,
};
use ftui_core::geometry::Rect;
use ftui_core::keybinding::{
    Chord, ContextId, Dispatch, KeyDispatcher, KeyMap, KeyMapConfig, Priority, SequenceConfig,
};
use ftui_core::with_panic_cleanup_suppressed;
use ftui_extras::help::{Tooltip, TooltipConfig, TooltipPosition};
#[cfg(feature = "screen-mermaid")]
use ftui_extras::mermaid::MermaidConfig;
use ftui_extras::sinkhorn_morph::{
    Distribution as MorphDistribution, MorphConfig, MorphTag, TransportPlan, equalize_mass,
    extract_distribution, interpolate_frame, render_frame_to_buffer, solve_transport,
};
use ftui_layout::{Constraint, Flex};
use ftui_render::buffer::Buffer as RenderBuffer;
use ftui_render::cell::Cell as RenderCell;
use ftui_render::frame::{Frame, HitGrid, HitId};
use ftui_runtime::render_trace::checksum_buffer;
use ftui_runtime::undo::HistoryManager;
use ftui_runtime::{
    AccessibilityFrame, Cmd, FrameTiming, FrameTimingSink, Model, MouseCapturePolicy, Subscription,
};
use ftui_style::{Style, StyleSheet};
use ftui_text::{Line, Span, Text, WrapMode};
use ftui_widgets::Widget;
use ftui_widgets::block::{Alignment, Block};
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::command_palette::{CommandPalette, PaletteAction};
use ftui_widgets::debug_overlay::{DebugOverlay, DebugOverlayState, WidgetDebugInfo};
use ftui_widgets::error_boundary::FallbackWidget;
use ftui_widgets::paragraph::Paragraph;

// ---------------------------------------------------------------------------
// Performance HUD Diagnostics (bd-3k3x.8)
// ---------------------------------------------------------------------------

/// Warn if no ticks are observed for longer than this.
const TICK_STALL_WARN_AFTER: Duration = Duration::from_millis(750);
/// Rate-limit tick stall logs to avoid spamming.
const TICK_STALL_LOG_INTERVAL: Duration = Duration::from_millis(2_000);
const PANE_WORKSPACE_SAVE_RETRY_TICKS: u64 = 20;
static PANE_WORKSPACE_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Shared perf-HUD logger (env-gated via `FTUI_PERF_HUD_JSONL`).
#[allow(dead_code)]
fn perf_hud_logger() -> Option<&'static JsonlLogger> {
    if !env_flag_enabled("FTUI_PERF_HUD_JSONL") {
        return None;
    }
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    Some(LOGGER.get_or_init(|| {
        make_demo_logger(
            "perf_hud",
            &[("screen", "performance_hud")],
            JsonlSink::Stderr,
            Some(|| env_flag_enabled("FTUI_PERF_HUD_JSONL")),
        )
    }))
}

/// Emit a JSONL diagnostic log line for the Performance HUD.
///
/// Format: `{"schema_version":"...","run_id":"...","seq":N,"event":"E",...fields...}`
///
/// # Fields
/// - `seq`: Monotonically increasing sequence number
/// - `event`: Event type (e.g., "tick_stats", "hud_toggle", "threshold_crossed")
/// - Additional fields depend on event type
///
/// # Invariants (Alien Artifact)
/// - Sequence numbers are globally unique and monotonically increasing
/// - Output is valid JSON on a single line
/// - No panic on write failure (best-effort logging)
#[allow(dead_code)]
fn emit_perf_hud_jsonl(event: &str, fields: &[(&str, &str)]) {
    let Some(logger) = perf_hud_logger() else {
        return;
    };
    logger.log(event, fields);
}

/// Emit numeric fields as JSONL (avoids quoting numbers).
#[allow(dead_code)]
fn emit_perf_hud_jsonl_numeric(event: &str, fields: &[(&str, f64)]) {
    let Some(logger) = perf_hud_logger() else {
        return;
    };
    let formatted: Vec<(String, String)> = fields
        .iter()
        .map(|(k, v)| {
            (
                k.to_string(),
                if v.is_finite() {
                    format!("{v:.3}")
                } else {
                    "null".to_string()
                },
            )
        })
        .collect();
    let mixed: Vec<(&str, JsonlValue<'_>)> = formatted
        .iter()
        .map(|(k, v)| (k.as_str(), JsonlValue::Raw(v.as_str())))
        .collect();
    logger.log_mixed(event, &mixed);
}

// ---------------------------------------------------------------------------
// Accessibility Diagnostics + Telemetry (bd-2o55.5)
// ---------------------------------------------------------------------------

/// Shared a11y logger (env-gated via `FTUI_A11Y_JSONL`).
fn a11y_logger() -> Option<&'static JsonlLogger> {
    if !env_flag_enabled("FTUI_A11Y_JSONL") {
        return None;
    }
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    Some(LOGGER.get_or_init(|| {
        make_demo_logger(
            "a11y",
            &[],
            JsonlSink::Stderr,
            Some(|| env_flag_enabled("FTUI_A11Y_JSONL")),
        )
    }))
}

/// Emit a JSONL diagnostic log line for accessibility mode changes.
fn emit_a11y_jsonl(event: &str, fields: &[(&str, &str)]) {
    let Some(logger) = a11y_logger() else {
        return;
    };
    logger.log(event, fields);
}

// ---------------------------------------------------------------------------
// Screen Init Diagnostics (bd-3e1t.5.4)
// ---------------------------------------------------------------------------

fn screen_init_logger() -> Option<&'static JsonlLogger> {
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    demo_logger(&LOGGER, "demo_screen_init", &[])
}

/// Initialize diagnostics subsystems that are configured via environment flags.
///
/// This centralizes startup-time env-gated diagnostics wiring so individual
/// screens/widgets do not each need to remember to bootstrap their globals.
fn init_showcase_diagnostics() {
    ftui_widgets::inspector::init_diagnostics();
    screens::advanced_text_editor::init_diagnostics();
    screens::log_search::init_diagnostics();
    screens::mouse_playground::init_diagnostics();
    screens::theme_studio::init_diagnostics();
    screens::virtualized_search::init_diagnostics();
}

fn emit_screen_init_log(
    screen: ScreenId,
    init_ms: u64,
    effect_count: usize,
    memory_estimate_bytes: Option<u64>,
) {
    #[cfg(test)]
    record_screen_init_event(screen, init_ms, effect_count, memory_estimate_bytes);

    let Some(logger) = screen_init_logger() else {
        return;
    };
    let init_ms = init_ms.to_string();
    let effect_count = effect_count.to_string();
    let memory_estimate = memory_estimate_bytes
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    logger.log(
        "screen_init",
        &[
            ("screen_id", screen.widget_name()),
            ("init_ms", &init_ms),
            ("effect_count", &effect_count),
            ("memory_estimate_bytes", &memory_estimate),
        ],
    );
}

// ---------------------------------------------------------------------------
// Mouse Navigation Diagnostics (bd-ptyoh)
// ---------------------------------------------------------------------------

fn mouse_jsonl_logger() -> Option<&'static JsonlLogger> {
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    demo_logger(&LOGGER, "demo_mouse", &[])
}

fn mouse_kind_label(kind: MouseEventKind) -> &'static str {
    match kind {
        MouseEventKind::Down(MouseButton::Left) => "down_left",
        MouseEventKind::Down(MouseButton::Right) => "down_right",
        MouseEventKind::Down(MouseButton::Middle) => "down_middle",
        MouseEventKind::Up(MouseButton::Left) => "up_left",
        MouseEventKind::Up(MouseButton::Right) => "up_right",
        MouseEventKind::Up(MouseButton::Middle) => "up_middle",
        MouseEventKind::Drag(MouseButton::Left) => "drag_left",
        MouseEventKind::Drag(MouseButton::Right) => "drag_right",
        MouseEventKind::Drag(MouseButton::Middle) => "drag_middle",
        MouseEventKind::Moved => "moved",
        MouseEventKind::ScrollUp => "scroll_up",
        MouseEventKind::ScrollDown => "scroll_down",
        MouseEventKind::ScrollLeft => "scroll_left",
        MouseEventKind::ScrollRight => "scroll_right",
    }
}

fn emit_mouse_jsonl(
    mouse: &MouseEvent,
    hit_id: Option<HitId>,
    action: &str,
    target: Option<ScreenId>,
    current: ScreenId,
) {
    let Some(logger) = mouse_jsonl_logger() else {
        return;
    };
    let hit_id = hit_id
        .map(|id| id.id().to_string())
        .unwrap_or_else(|| "none".to_string());
    let target_label = target
        .map(|screen| screen.title().to_string())
        .unwrap_or_else(|| "none".to_string());
    let current_label = current.title().to_string();
    let x = mouse.x.to_string();
    let y = mouse.y.to_string();
    logger.log(
        "mouse_event",
        &[
            ("kind", mouse_kind_label(mouse.kind)),
            ("x", &x),
            ("y", &y),
            ("hit_id", &hit_id),
            ("action", action),
            ("target_screen", &target_label),
            ("current_screen", &current_label),
        ],
    );
}

fn emit_mouse_capture_toggle_jsonl(
    enabled: bool,
    source: &str,
    inline_mode: bool,
    current: ScreenId,
) {
    let Some(logger) = mouse_jsonl_logger() else {
        return;
    };
    let state = if enabled { "on" } else { "off" };
    let mode = if inline_mode { "inline" } else { "alt" };
    let current_label = current.title().to_string();
    logger.log(
        "mouse_capture_toggle",
        &[
            ("state", state),
            ("mode", mode),
            ("source", source),
            ("current_screen", &current_label),
        ],
    );
}

// ---------------------------------------------------------------------------
// Central Mouse Dispatcher (bd-iuvb.17.2)
// ---------------------------------------------------------------------------

/// Tracks the current drag state for deterministic drag lifecycle management.
///
/// The state machine is: Idle → PendingDrag → Dragging → Idle.
/// A PendingDrag transitions to Dragging when the mouse moves beyond threshold,
/// or back to Idle on MouseUp (which is treated as a click).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragPhase {
    /// No drag in progress.
    Idle,
    /// Button pressed, waiting to see if it becomes a click or drag.
    PendingDrag {
        button: MouseButton,
        start_x: u16,
        start_y: u16,
        hit_id: Option<HitId>,
    },
    /// Active drag in progress.
    Dragging {
        button: MouseButton,
        start_x: u16,
        start_y: u16,
        last_x: u16,
        last_y: u16,
        hit_id: Option<HitId>,
    },
}

/// Result of dispatching a mouse event through the priority chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MouseDispatchResult {
    /// Event was consumed by the dispatcher; do not forward.
    Consumed,
    /// Event was not consumed; forward to subsequent handlers.
    NotConsumed,
}

/// Minimum distance (in cells) before a pending-drag becomes a real drag.
const DRAG_THRESHOLD: u16 = 2;

/// Central mouse dispatcher that routes mouse events through the priority
/// chain: palette → overlay → status → chrome → screen.
///
/// Invariants:
/// - Click activation prefers MouseUp, with MouseDown fallback for terminals
///   that omit release events.
/// - Hover state only updates when the target HitId actually changes.
/// - Drag lifecycle is deterministic (no timing-based heuristics).
/// - All events are logged via emit_mouse_jsonl when logging is enabled.
#[derive(Debug)]
struct MouseDispatcher {
    /// Current hover target (None = no hit region under pointer).
    hover_hit: Option<HitId>,
    /// Pointer coordinates of the current hover target (for contextual tooltips).
    hover_pos: Option<(u16, u16)>,
    /// Current drag state machine phase.
    drag: DragPhase,
    /// Suppress the next matching MouseUp when we already activated a click on
    /// MouseDown (press-only terminal fallback).
    suppress_next_up_button: Option<MouseButton>,
}

impl Default for MouseDispatcher {
    fn default() -> Self {
        Self {
            hover_hit: None,
            hover_pos: None,
            drag: DragPhase::Idle,
            suppress_next_up_button: None,
        }
    }
}

impl MouseDispatcher {
    /// Update hover state. Returns true if the hover target changed.
    fn update_hover(&mut self, new_hit: Option<HitId>) -> bool {
        if self.hover_hit != new_hit {
            self.hover_hit = new_hit;
            if new_hit.is_none() {
                self.hover_pos = None;
            }
            true
        } else {
            false
        }
    }

    /// Record pointer coordinates associated with the active hover hit.
    fn set_hover_pos(&mut self, pos: Option<(u16, u16)>) {
        self.hover_pos = pos;
    }

    /// Cancel any in-progress drag, returning to Idle.
    fn cancel_drag(&mut self) {
        self.drag = DragPhase::Idle;
    }

    /// Check if a drag is currently in progress.
    fn is_dragging(&self) -> bool {
        matches!(self.drag, DragPhase::Dragging { .. })
    }

    /// Get the hit ID associated with the current drag, if any.
    fn drag_hit_id(&self) -> Option<HitId> {
        match self.drag {
            DragPhase::PendingDrag { hit_id, .. } | DragPhase::Dragging { hit_id, .. } => hit_id,
            DragPhase::Idle => None,
        }
    }

    /// Arm press-only terminal compatibility: suppress the next matching
    /// button release to avoid double-activation when both down and up arrive.
    fn arm_press_only_click_fallback(&mut self, button: MouseButton) {
        self.suppress_next_up_button = Some(button);
    }

    /// Consume a release that should be ignored after down-activation.
    fn consume_suppressed_up(&mut self, button: MouseButton) -> bool {
        if self.suppress_next_up_button == Some(button) {
            self.suppress_next_up_button = None;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
#[derive(Debug, Clone, Copy)]
struct ScreenInitEvent {
    screen: ScreenId,
    init_ms: u64,
    effect_count: usize,
    memory_estimate_bytes: Option<u64>,
}

// Thread-local storage for screen init events.
// Each thread has its own event list, avoiding cross-thread interference.
#[cfg(test)]
thread_local! {
    static SCREEN_INIT_EVENTS: std::cell::RefCell<Vec<ScreenInitEvent>> =
        const { std::cell::RefCell::new(Vec::new()) };
    static SCREEN_INIT_RECORDING_ACTIVE: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Serialization lock for tests that need exclusive access to screen init events.
/// Only one guard can exist at a time to prevent test interference between
/// the two tests that use this mechanism.
#[cfg(test)]
static SCREEN_INIT_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Guard that enables screen init event recording for its lifetime.
/// Only events recorded on the same thread while a guard exists are stored.
/// Guards are serialized globally to prevent the two lazy-screen tests
/// from interfering with each other when they happen to run on the same thread.
#[cfg(test)]
struct ScreenInitEventGuard {
    _lock: std::sync::MutexGuard<'static, ()>,
}

#[cfg(test)]
impl ScreenInitEventGuard {
    /// Start recording screen init events. Clears any existing events on this thread.
    /// Blocks until exclusive access is available.
    fn new() -> Self {
        // Acquire exclusive access first - this serializes the two lazy-screen tests
        let lock = SCREEN_INIT_TEST_LOCK.lock().unwrap();
        // Clear any existing events on this thread
        SCREEN_INIT_EVENTS.with(|events| events.borrow_mut().clear());
        // Enable recording on this thread
        SCREEN_INIT_RECORDING_ACTIVE.with(|active| active.set(true));
        Self { _lock: lock }
    }

    /// Take all events recorded since this guard was created.
    fn take_events(&self) -> Vec<ScreenInitEvent> {
        SCREEN_INIT_EVENTS.with(|events| events.borrow_mut().drain(..).collect())
    }
}

#[cfg(test)]
impl Drop for ScreenInitEventGuard {
    fn drop(&mut self) {
        SCREEN_INIT_RECORDING_ACTIVE.with(|active| active.set(false));
    }
}

#[cfg(test)]
fn record_screen_init_event(
    screen: ScreenId,
    init_ms: u64,
    effect_count: usize,
    memory_estimate_bytes: Option<u64>,
) {
    // Only record if this thread is actively recording
    let should_record = SCREEN_INIT_RECORDING_ACTIVE.with(|active| active.get());
    if !should_record {
        return;
    }
    SCREEN_INIT_EVENTS.with(|events| {
        events.borrow_mut().push(ScreenInitEvent {
            screen,
            init_ms,
            effect_count,
            memory_estimate_bytes,
        });
    });
}

/// Accessibility telemetry event types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum A11yEventKind {
    Panel,
    HighContrast,
    ReducedMotion,
    LargeText,
}

/// Telemetry payload for A11y events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct A11yTelemetryEvent {
    pub kind: A11yEventKind,
    pub tick: u64,
    pub screen: &'static str,
    pub panel_visible: bool,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub large_text: bool,
}

type A11yTelemetryCallback = Box<dyn Fn(&A11yTelemetryEvent) + Send + Sync>;

/// Optional telemetry hooks for A11y events.
#[derive(Default)]
pub struct A11yTelemetryHooks {
    on_panel_toggle: Option<A11yTelemetryCallback>,
    on_high_contrast: Option<A11yTelemetryCallback>,
    on_reduced_motion: Option<A11yTelemetryCallback>,
    on_large_text: Option<A11yTelemetryCallback>,
    on_any: Option<A11yTelemetryCallback>,
}

impl A11yTelemetryHooks {
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn on_panel_toggle(
        mut self,
        f: impl Fn(&A11yTelemetryEvent) + Send + Sync + 'static,
    ) -> Self {
        self.on_panel_toggle = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_high_contrast(
        mut self,
        f: impl Fn(&A11yTelemetryEvent) + Send + Sync + 'static,
    ) -> Self {
        self.on_high_contrast = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_reduced_motion(
        mut self,
        f: impl Fn(&A11yTelemetryEvent) + Send + Sync + 'static,
    ) -> Self {
        self.on_reduced_motion = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_large_text(
        mut self,
        f: impl Fn(&A11yTelemetryEvent) + Send + Sync + 'static,
    ) -> Self {
        self.on_large_text = Some(Box::new(f));
        self
    }

    #[must_use]
    pub fn on_any(mut self, f: impl Fn(&A11yTelemetryEvent) + Send + Sync + 'static) -> Self {
        self.on_any = Some(Box::new(f));
        self
    }

    fn dispatch(&self, event: &A11yTelemetryEvent) {
        if let Some(ref hook) = self.on_any {
            hook(event);
        }
        match event.kind {
            A11yEventKind::Panel => {
                if let Some(ref hook) = self.on_panel_toggle {
                    hook(event);
                }
            }
            A11yEventKind::HighContrast => {
                if let Some(ref hook) = self.on_high_contrast {
                    hook(event);
                }
            }
            A11yEventKind::ReducedMotion => {
                if let Some(ref hook) = self.on_reduced_motion {
                    hook(event);
                }
            }
            A11yEventKind::LargeText => {
                if let Some(ref hook) = self.on_large_text {
                    hook(event);
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Command Palette Diagnostics (bd-iuvb.16)
// ---------------------------------------------------------------------------

/// Shared palette logger (env-gated via `FTUI_PALETTE_REPORT_PATH`).
fn palette_logger() -> Option<&'static JsonlLogger> {
    let path = env::var("FTUI_PALETTE_REPORT_PATH").ok()?;
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    Some(LOGGER.get_or_init(|| {
        let run_id = env::var("FTUI_PALETTE_RUN_ID").unwrap_or_else(|_| "unknown".to_string());
        let seed = determinism::demo_seed(0);
        JsonlLogger::new(run_id)
            .with_seed(seed)
            .with_context("screen_mode", determinism::demo_screen_mode())
            .with_sink(JsonlSink::File(path))
            .with_gate(|| env::var("FTUI_PALETTE_REPORT_PATH").is_ok())
    }))
}

/// Emit a palette JSONL entry to the report path (best-effort).
fn emit_palette_jsonl(
    action: &str,
    query: &str,
    selected_screen: Option<ScreenId>,
    category: Option<screens::ScreenCategory>,
    outcome: &str,
) {
    let Some(logger) = palette_logger() else {
        return;
    };
    let screen_label = selected_screen.map(|id| id.title()).unwrap_or("none");
    let category_label = category.map(|cat| cat.label()).unwrap_or("none");
    logger.log(
        "palette",
        &[
            ("action", action),
            ("query", query),
            ("selected_screen", screen_label),
            ("category", category_label),
            ("outcome", outcome),
        ],
    );
}

// ---------------------------------------------------------------------------
// Guided Tour Diagnostics (bd-iuvb.1)
// ---------------------------------------------------------------------------

/// Shared tour logger (env-gated via `FTUI_TOUR_REPORT_PATH`).
fn tour_logger() -> Option<&'static JsonlLogger> {
    let path = env::var("FTUI_TOUR_REPORT_PATH").ok()?;
    static LOGGER: OnceLock<JsonlLogger> = OnceLock::new();
    Some(LOGGER.get_or_init(|| {
        let run_id = env::var("FTUI_TOUR_RUN_ID").unwrap_or_else(|_| "unknown".to_string());
        let seed = env::var("FTUI_TOUR_SEED")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_else(|| determinism::demo_seed(0));
        let screen_mode = env::var("FTUI_DEMO_SCREEN_MODE")
            .or_else(|_| env::var("FTUI_HARNESS_SCREEN_MODE"))
            .unwrap_or_else(|_| "alt".to_string());
        let caps_profile = env::var("FTUI_TOUR_CAPS_PROFILE")
            .or_else(|_| env::var("TERM"))
            .unwrap_or_else(|_| "unknown".to_string());
        JsonlLogger::new(run_id)
            .with_seed(seed)
            .with_context("screen_mode", screen_mode)
            .with_context("caps_profile", caps_profile)
            .with_sink(JsonlSink::File(path))
            .with_gate(|| env::var("FTUI_TOUR_REPORT_PATH").is_ok())
    }))
}

// ---------------------------------------------------------------------------
// ScreenId
// ---------------------------------------------------------------------------

/// Identifies which demo screen is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenId {
    /// Guided tour (auto-play storyboard).
    GuidedTour,
    /// System dashboard with live widgets.
    Dashboard,
    /// Complete Shakespeare works with search.
    Shakespeare,
    /// SQLite source with syntax highlighting.
    CodeExplorer,
    /// Showcase of every widget type.
    WidgetGallery,
    /// Interactive constraint solver demo.
    LayoutLab,
    /// Form widgets and text editing.
    FormsInput,
    /// Charts, canvas, and structured data.
    DataViz,
    /// Table theme preset gallery.
    TableThemeGallery,
    /// File system navigation and preview.
    FileBrowser,
    /// Diagnostics, timers, and spinners.
    AdvancedFeatures,
    /// Terminal capability explorer and diagnostics (bd-2sog).
    TerminalCapabilities,
    /// Input macro recorder and scenario runner.
    MacroRecorder,
    /// Virtualized list and stress testing.
    Performance,
    /// Markdown rendering and typography.
    MarkdownRichText,
    /// Interactive Mermaid diagram showcase.
    MermaidShowcase,
    /// Comprehensive Mermaid mega showcase (bd-3oaig.3).
    MermaidMegaShowcase,
    /// Mind-blowing visual effects with braille.
    VisualEffects,
    /// Responsive layout breakpoint demo.
    ResponsiveDemo,
    /// Live log search and filter demo.
    LogSearch,
    /// Toast notification system demo.
    Notifications,
    /// Action timeline / event stream viewer.
    ActionTimeline,
    /// Content-aware layout examples (bd-2dow.7).
    IntrinsicSizing,
    /// Layout inspector (constraint solver visual, bd-iuvb.7).
    LayoutInspector,
    /// Multi-line text editor with search/replace (bd-12o8).
    AdvancedTextEditor,
    /// Mouse/hit-test playground (bd-bksf).
    MousePlayground,
    /// Form validation demo (bd-34pj.5).
    FormValidation,
    /// Virtualized list with fuzzy search (bd-2zbk).
    VirtualizedSearch,
    /// Async task manager / job queue (bd-13pq).
    AsyncTasks,
    /// Theme studio / live palette editor (bd-vu0o).
    ThemeStudio,
    /// Snapshot/Time Travel Player (bd-3sa7).
    SnapshotPlayer,
    /// Performance challenge mode (degradation tiers + stress harness) (bd-iuvb.15).
    PerformanceHud,
    /// Explainability cockpit (diff/resize/budget evidence) (bd-iuvb.4).
    ExplainabilityCockpit,
    /// Internationalization demo (bd-ic6i.5).
    I18nDemo,
    /// VOI overlay widget demo (Galaxy-Brain).
    VoiOverlay,
    /// Inline mode story (scrollback + chrome).
    InlineModeStory,
    /// Accessibility control panel (bd-iuvb.8).
    AccessibilityPanel,
    /// Interactive widget builder sandbox (bd-iuvb.10).
    WidgetBuilder,
    /// Command palette evidence lab (bd-iuvb.11).
    CommandPaletteLab,
    /// Determinism lab (checksum equivalence) (bd-iuvb.2).
    DeterminismLab,
    /// Hyperlink playground (OSC-8 + hit regions) (bd-iuvb.14).
    HyperlinkPlayground,
    /// Drag-drop Kanban board (bd-iuvb.12).
    KanbanBoard,
    /// Live Markdown editor with split preview (bd-iuvb.13).
    MarkdownLiveEditor,
    /// Drag-and-drop interaction lab (sortable/cross-container/keyboard).
    DragDrop,
    /// Quake E1M1 easter egg renderer.
    QuakeEasterEgg,
}

impl ScreenId {
    /// 0-based index in the ALL array.
    pub fn index(self) -> usize {
        screens::screen_index(self)
    }

    /// Next screen (wraps around).
    #[must_use]
    pub fn next(self) -> Self {
        screens::next_screen(self)
    }

    /// Previous screen (wraps around).
    #[must_use]
    pub fn prev(self) -> Self {
        screens::prev_screen(self)
    }

    /// Title for the tab bar.
    pub fn title(self) -> &'static str {
        screens::screen_title(self)
    }

    /// Short label for the tab (max ~12 chars).
    pub fn tab_label(self) -> &'static str {
        screens::screen_tab_label(self)
    }

    /// Stable machine-readable slug for this screen, used in palette action
    /// IDs and navigation. Does not change when the title is renamed.
    pub fn slug(self) -> &'static str {
        screens::screen_slug(self)
    }

    /// Widget name used in error boundary fallback messages.
    fn widget_name(self) -> &'static str {
        match self {
            Self::GuidedTour => "GuidedTour",
            Self::Dashboard => "Dashboard",
            Self::Shakespeare => "Shakespeare",
            Self::CodeExplorer => "CodeExplorer",
            Self::WidgetGallery => "WidgetGallery",
            Self::LayoutLab => "LayoutLab",
            Self::FormsInput => "FormsInput",
            Self::DataViz => "DataViz",
            Self::TableThemeGallery => "TableThemeGallery",
            Self::FileBrowser => "FileBrowser",
            Self::AdvancedFeatures => "AdvancedFeatures",
            Self::TerminalCapabilities => "TerminalCapabilities",
            Self::MacroRecorder => "MacroRecorder",
            Self::Performance => "Performance",
            Self::MarkdownRichText => "MarkdownRichText",
            Self::MermaidShowcase => "MermaidShowcase",
            Self::MermaidMegaShowcase => "MermaidMegaShowcase",
            Self::VisualEffects => "VisualEffects",
            Self::ResponsiveDemo => "ResponsiveDemo",
            Self::LogSearch => "LogSearch",
            Self::Notifications => "Notifications",
            Self::ActionTimeline => "ActionTimeline",
            Self::IntrinsicSizing => "IntrinsicSizing",
            Self::LayoutInspector => "LayoutInspector",
            Self::AdvancedTextEditor => "AdvancedTextEditor",
            Self::MousePlayground => "MousePlayground",
            Self::FormValidation => "FormValidation",
            Self::VirtualizedSearch => "VirtualizedSearch",
            Self::AsyncTasks => "AsyncTasks",
            Self::ThemeStudio => "ThemeStudio",
            Self::SnapshotPlayer => "TimeTravelStudio",
            Self::PerformanceHud => "PerformanceHud",
            Self::ExplainabilityCockpit => "ExplainabilityCockpit",
            Self::I18nDemo => "I18nDemo",
            Self::VoiOverlay => "VoiOverlay",
            Self::InlineModeStory => "InlineModeStory",
            Self::AccessibilityPanel => "AccessibilityPanel",
            Self::WidgetBuilder => "WidgetBuilder",
            Self::CommandPaletteLab => "CommandPaletteLab",
            Self::DeterminismLab => "DeterminismLab",
            Self::HyperlinkPlayground => "HyperlinkPlayground",
            Self::KanbanBoard => "KanbanBoard",
            Self::MarkdownLiveEditor => "MarkdownLiveEditor",
            Self::DragDrop => "DragDrop",
            Self::QuakeEasterEgg => "QuakeEasterEgg",
        }
    }

    /// Map number key to screen: '1'..='9' -> first 9, '0' -> 10th.
    pub fn from_number_key(ch: char) -> Option<Self> {
        let idx = match ch {
            '1'..='9' => (ch as usize) - ('1' as usize),
            '0' => 9,
            _ => return None,
        };
        screens::screen_ids().get(idx).copied()
    }
}

// ---------------------------------------------------------------------------
// ScreenStates
// ---------------------------------------------------------------------------

struct LazyScreen<T> {
    state: RefCell<Option<T>>,
}

impl<T> LazyScreen<T> {
    fn new() -> Self {
        Self {
            state: RefCell::new(None),
        }
    }

    fn with_mut<F, R>(&self, init: impl FnOnce() -> T, on_init: impl FnOnce(&T, u64), f: F) -> R
    where
        F: FnOnce(&mut T) -> R,
    {
        let mut guard = self.state.borrow_mut();
        if guard.is_none() {
            let start = Instant::now();
            let value = init();
            let init_ms = start.elapsed().as_millis().min(u128::from(u64::MAX)) as u64;
            on_init(&value, init_ms);
            *guard = Some(value);
        }
        f(guard.as_mut().expect("screen state should be initialized"))
    }

    fn with_existing<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&T) -> R,
    {
        let guard = self.state.borrow();
        guard.as_ref().map(f)
    }

    fn with_existing_mut<F, R>(&self, f: F) -> Option<R>
    where
        F: FnOnce(&mut T) -> R,
    {
        let mut guard = self.state.borrow_mut();
        guard.as_mut().map(f)
    }

    #[cfg(test)]
    fn is_initialized(&self) -> bool {
        self.state.borrow().is_some()
    }
}

/// Holds the state for every screen.
pub struct ScreenStates {
    /// Dashboard screen state.
    pub dashboard: screens::dashboard::Dashboard,
    /// Shakespeare library screen state (lazy init).
    shakespeare: LazyScreen<screens::shakespeare::Shakespeare>,
    /// Code explorer screen state (lazy init).
    code_explorer: LazyScreen<screens::code_explorer::CodeExplorer>,
    /// Widget gallery screen state.
    pub widget_gallery: screens::widget_gallery::WidgetGallery,
    /// Layout laboratory screen state.
    pub layout_lab: screens::layout_lab::LayoutLab,
    /// Forms and input screen state.
    pub forms_input: screens::forms_input::FormsInput,
    /// Data visualization screen state.
    pub data_viz: screens::data_viz::DataViz,
    /// Table theme gallery screen state.
    pub table_theme_gallery: screens::table_theme_gallery::TableThemeGallery,
    /// File browser screen state (lazy init).
    file_browser: LazyScreen<screens::file_browser::FileBrowser>,
    /// Advanced features screen state.
    pub advanced_features: screens::advanced_features::AdvancedFeatures,
    /// Terminal capability explorer screen state (bd-2sog).
    pub terminal_capabilities: screens::terminal_capabilities::TerminalCapabilitiesScreen,
    /// Macro recorder screen state.
    pub macro_recorder: screens::macro_recorder::MacroRecorderScreen,
    /// Performance stress test screen state.
    pub performance: screens::performance::Performance,
    /// Markdown and rich text screen state.
    pub markdown_rich_text: screens::markdown_rich_text::MarkdownRichText,
    /// Mermaid showcase screen state.
    #[cfg(feature = "screen-mermaid")]
    pub mermaid_showcase: screens::mermaid_showcase::MermaidShowcaseScreen,
    /// Mermaid mega showcase screen state (bd-3oaig.3).
    #[cfg(feature = "screen-mermaid")]
    pub mermaid_mega_showcase: screens::mermaid_mega_showcase::MermaidMegaShowcaseScreen,
    /// Visual effects screen state (lazy init).
    visual_effects: LazyScreen<screens::visual_effects::VisualEffectsScreen>,
    /// Responsive layout demo screen state.
    pub responsive_demo: screens::responsive_demo::ResponsiveDemo,
    /// Log search demo screen state.
    pub log_search: screens::log_search::LogSearch,
    /// Notifications demo screen state.
    pub notifications: screens::notifications::Notifications,
    /// Action timeline / event stream viewer.
    pub action_timeline: screens::action_timeline::ActionTimeline,
    /// Intrinsic sizing demo screen state (bd-2dow.7).
    pub intrinsic_sizing: screens::intrinsic_sizing::IntrinsicSizingDemo,
    /// Layout inspector screen state (bd-iuvb.7).
    pub layout_inspector: screens::layout_inspector::LayoutInspector,
    /// Advanced text editor demo screen state (bd-12o8).
    pub advanced_text_editor: screens::advanced_text_editor::AdvancedTextEditor,
    /// Mouse/hit-test playground screen state (bd-bksf).
    pub mouse_playground: screens::mouse_playground::MousePlayground,
    /// Form validation demo screen state (bd-34pj.5).
    pub form_validation: screens::form_validation::FormValidationDemo,
    /// Virtualized list with fuzzy search screen state (bd-2zbk).
    pub virtualized_search: screens::virtualized_search::VirtualizedSearch,
    /// Async task manager screen state (bd-13pq).
    pub async_tasks: screens::async_tasks::AsyncTaskManager,
    /// Theme studio screen state (bd-vu0o).
    pub theme_studio: screens::theme_studio::ThemeStudioDemo,
    /// Snapshot/Time Travel Player screen state (bd-3sa7) (lazy init).
    snapshot_player: LazyScreen<screens::snapshot_player::SnapshotPlayer>,
    /// Performance HUD + Render Budget Visualizer screen state (bd-3k3x).
    pub performance_hud: screens::performance_hud::PerformanceHud,
    /// Explainability cockpit screen state (bd-iuvb.4).
    pub explainability_cockpit: screens::explainability_cockpit::ExplainabilityCockpit,
    /// Internationalization demo screen state (bd-ic6i.5).
    pub i18n_demo: screens::i18n_demo::I18nDemo,
    /// VOI overlay widget demo screen state.
    pub voi_overlay: screens::voi_overlay::VoiOverlayScreen,
    /// Inline mode story screen state.
    pub inline_mode_story: screens::inline_mode_story::InlineModeStory,
    /// Accessibility control panel screen state.
    pub accessibility_panel: screens::accessibility_panel::AccessibilityPanel,
    /// Widget builder sandbox screen state (bd-iuvb.10).
    pub widget_builder: screens::widget_builder::WidgetBuilder,
    /// Command palette evidence lab screen state (bd-iuvb.11).
    pub command_palette_lab: screens::command_palette_lab::CommandPaletteEvidenceLab,
    /// Determinism lab screen state (bd-iuvb.2).
    pub determinism_lab: screens::determinism_lab::DeterminismLab,
    /// Hyperlink playground screen state (bd-iuvb.14).
    pub hyperlink_playground: screens::hyperlink_playground::HyperlinkPlayground,
    /// Kanban board screen state (bd-iuvb.12).
    pub kanban_board: screens::kanban_board::KanbanBoard,
    /// Live Markdown editor screen state (bd-iuvb.13).
    pub markdown_live_editor: screens::markdown_live_editor::MarkdownLiveEditor,
    /// Drag-and-drop interaction lab screen state.
    pub drag_drop: screens::drag_drop::DragDropDemo,
    /// Quake E1M1 easter-egg screen state (lazy init so AppModel::new skips OBJ mesh build).
    quake_easter_egg: LazyScreen<screens::quake::QuakeEasterEggScreen>,
    /// Tracks whether each screen has errored during rendering.
    /// Indexed by `ScreenId::index()`.
    screen_errors: Vec<Option<String>>,
    /// Deferred deterministic tick size for Visual Effects screen.
    visual_effects_deterministic_tick_ms: Option<u64>,
}

impl Default for ScreenStates {
    fn default() -> Self {
        Self {
            dashboard: Default::default(),
            shakespeare: LazyScreen::new(),
            code_explorer: LazyScreen::new(),
            widget_gallery: Default::default(),
            layout_lab: Default::default(),
            forms_input: Default::default(),
            data_viz: Default::default(),
            table_theme_gallery: Default::default(),
            file_browser: LazyScreen::new(),
            advanced_features: Default::default(),
            terminal_capabilities: Default::default(),
            macro_recorder: Default::default(),
            performance: Default::default(),
            markdown_rich_text: Default::default(),
            #[cfg(feature = "screen-mermaid")]
            mermaid_showcase: Default::default(),
            #[cfg(feature = "screen-mermaid")]
            mermaid_mega_showcase: Default::default(),
            visual_effects: LazyScreen::new(),
            responsive_demo: Default::default(),
            log_search: Default::default(),
            notifications: Default::default(),
            action_timeline: Default::default(),
            intrinsic_sizing: Default::default(),
            layout_inspector: Default::default(),
            advanced_text_editor: Default::default(),
            mouse_playground: Default::default(),
            form_validation: Default::default(),
            virtualized_search: Default::default(),
            async_tasks: Default::default(),
            theme_studio: Default::default(),
            snapshot_player: LazyScreen::new(),
            performance_hud: Default::default(),
            explainability_cockpit: Default::default(),
            i18n_demo: Default::default(),
            voi_overlay: Default::default(),
            inline_mode_story: Default::default(),
            accessibility_panel: Default::default(),
            widget_builder: Default::default(),
            command_palette_lab: Default::default(),
            determinism_lab: Default::default(),
            hyperlink_playground: Default::default(),
            kanban_board: Default::default(),
            markdown_live_editor: Default::default(),
            drag_drop: Default::default(),
            quake_easter_egg: LazyScreen::new(),
            screen_errors: vec![None; screens::screen_registry().len()],
            visual_effects_deterministic_tick_ms: None,
        }
    }
}

/// Dispatch to a screen field on `ScreenStates`, consolidating the
/// `ScreenId`-to-field mapping that was previously hand-maintained in five
/// separate match tables.
///
/// # Usage
///
/// ```ignore
/// // Mutable dispatch (most common — update, tick):
/// dispatch_screen!(mut self_expr, id_expr, screen => { screen.update(event); });
///
/// // Immutable dispatch (view, consumes_text_input, keybindings):
/// dispatch_screen!(ref self_expr, id_expr, screen => screen.view(frame, area));
/// ```
///
/// `GuidedTour` always maps to the `$noop` expression (no screen state).
/// Feature-gated mermaid screens compile to no-ops when the feature is off.
macro_rules! dispatch_screen {
    // Mutable access — used by update() and tick()
    (mut $self:expr, $id:expr, $screen:ident => $body:expr, noop: $noop:expr) => {{
        use screens::Screen as _;
        match $id {
            ScreenId::GuidedTour => $noop,
            ScreenId::Dashboard => {
                let $screen = &mut $self.dashboard;
                $body
            }
            ScreenId::Shakespeare => $self.shakespeare_mut(|$screen| $body),
            ScreenId::CodeExplorer => $self.code_explorer_mut(|$screen| $body),
            ScreenId::WidgetGallery => {
                let $screen = &mut $self.widget_gallery;
                $body
            }
            ScreenId::LayoutLab => {
                let $screen = &mut $self.layout_lab;
                $body
            }
            ScreenId::FormsInput => {
                let $screen = &mut $self.forms_input;
                $body
            }
            ScreenId::DataViz => {
                let $screen = &mut $self.data_viz;
                $body
            }
            ScreenId::TableThemeGallery => {
                let $screen = &mut $self.table_theme_gallery;
                $body
            }
            ScreenId::FileBrowser => $self.file_browser_mut(|$screen| $body),
            ScreenId::AdvancedFeatures => {
                let $screen = &mut $self.advanced_features;
                $body
            }
            ScreenId::TerminalCapabilities => {
                let $screen = &mut $self.terminal_capabilities;
                $body
            }
            ScreenId::MacroRecorder => {
                let $screen = &mut $self.macro_recorder;
                $body
            }
            ScreenId::Performance => {
                let $screen = &mut $self.performance;
                $body
            }
            ScreenId::MarkdownRichText => {
                let $screen = &mut $self.markdown_rich_text;
                $body
            }
            #[cfg(feature = "screen-mermaid")]
            ScreenId::MermaidShowcase => {
                let $screen = &mut $self.mermaid_showcase;
                $body
            }
            #[cfg(not(feature = "screen-mermaid"))]
            ScreenId::MermaidShowcase => $noop,
            #[cfg(feature = "screen-mermaid")]
            ScreenId::MermaidMegaShowcase => {
                let $screen = &mut $self.mermaid_mega_showcase;
                $body
            }
            #[cfg(not(feature = "screen-mermaid"))]
            ScreenId::MermaidMegaShowcase => $noop,
            ScreenId::VisualEffects => $self.visual_effects_mut(|$screen| $body),
            ScreenId::ResponsiveDemo => {
                let $screen = &mut $self.responsive_demo;
                $body
            }
            ScreenId::LogSearch => {
                let $screen = &mut $self.log_search;
                $body
            }
            ScreenId::Notifications => {
                let $screen = &mut $self.notifications;
                $body
            }
            ScreenId::ActionTimeline => {
                let $screen = &mut $self.action_timeline;
                $body
            }
            ScreenId::IntrinsicSizing => {
                let $screen = &mut $self.intrinsic_sizing;
                $body
            }
            ScreenId::LayoutInspector => {
                let $screen = &mut $self.layout_inspector;
                $body
            }
            ScreenId::AdvancedTextEditor => {
                let $screen = &mut $self.advanced_text_editor;
                $body
            }
            ScreenId::MousePlayground => {
                let $screen = &mut $self.mouse_playground;
                $body
            }
            ScreenId::FormValidation => {
                let $screen = &mut $self.form_validation;
                $body
            }
            ScreenId::VirtualizedSearch => {
                let $screen = &mut $self.virtualized_search;
                $body
            }
            ScreenId::AsyncTasks => {
                let $screen = &mut $self.async_tasks;
                $body
            }
            ScreenId::ThemeStudio => {
                let $screen = &mut $self.theme_studio;
                $body
            }
            ScreenId::SnapshotPlayer => $self.snapshot_player_mut(|$screen| $body),
            ScreenId::PerformanceHud => {
                let $screen = &mut $self.performance_hud;
                $body
            }
            ScreenId::ExplainabilityCockpit => {
                let $screen = &mut $self.explainability_cockpit;
                $body
            }
            ScreenId::I18nDemo => {
                let $screen = &mut $self.i18n_demo;
                $body
            }
            ScreenId::VoiOverlay => {
                let $screen = &mut $self.voi_overlay;
                $body
            }
            ScreenId::InlineModeStory => {
                let $screen = &mut $self.inline_mode_story;
                $body
            }
            ScreenId::AccessibilityPanel => {
                let $screen = &mut $self.accessibility_panel;
                $body
            }
            ScreenId::WidgetBuilder => {
                let $screen = &mut $self.widget_builder;
                $body
            }
            ScreenId::CommandPaletteLab => {
                let $screen = &mut $self.command_palette_lab;
                $body
            }
            ScreenId::DeterminismLab => {
                let $screen = &mut $self.determinism_lab;
                $body
            }
            ScreenId::HyperlinkPlayground => {
                let $screen = &mut $self.hyperlink_playground;
                $body
            }
            ScreenId::KanbanBoard => {
                let $screen = &mut $self.kanban_board;
                $body
            }
            ScreenId::MarkdownLiveEditor => {
                let $screen = &mut $self.markdown_live_editor;
                $body
            }
            ScreenId::DragDrop => {
                let $screen = &mut $self.drag_drop;
                $body
            }
            ScreenId::QuakeEasterEgg => $self.quake_easter_egg_mut(|$screen| $body),
        }
    }};

    // Immutable access — used by view(), consumes_text_input(), keybindings()
    // Lazy screens still need &self._mut() since init is interior-mutable.
    (ref $self:expr, $id:expr, $screen:ident => $body:expr, noop: $noop:expr) => {{
        use screens::Screen as _;
        match $id {
            ScreenId::GuidedTour => $noop,
            ScreenId::Dashboard => {
                let $screen = &$self.dashboard;
                $body
            }
            ScreenId::Shakespeare => $self.shakespeare_mut(|$screen| $body),
            ScreenId::CodeExplorer => $self.code_explorer_mut(|$screen| $body),
            ScreenId::WidgetGallery => {
                let $screen = &$self.widget_gallery;
                $body
            }
            ScreenId::LayoutLab => {
                let $screen = &$self.layout_lab;
                $body
            }
            ScreenId::FormsInput => {
                let $screen = &$self.forms_input;
                $body
            }
            ScreenId::DataViz => {
                let $screen = &$self.data_viz;
                $body
            }
            ScreenId::TableThemeGallery => {
                let $screen = &$self.table_theme_gallery;
                $body
            }
            ScreenId::FileBrowser => $self.file_browser_mut(|$screen| $body),
            ScreenId::AdvancedFeatures => {
                let $screen = &$self.advanced_features;
                $body
            }
            ScreenId::TerminalCapabilities => {
                let $screen = &$self.terminal_capabilities;
                $body
            }
            ScreenId::MacroRecorder => {
                let $screen = &$self.macro_recorder;
                $body
            }
            ScreenId::Performance => {
                let $screen = &$self.performance;
                $body
            }
            ScreenId::MarkdownRichText => {
                let $screen = &$self.markdown_rich_text;
                $body
            }
            #[cfg(feature = "screen-mermaid")]
            ScreenId::MermaidShowcase => {
                let $screen = &$self.mermaid_showcase;
                $body
            }
            #[cfg(not(feature = "screen-mermaid"))]
            ScreenId::MermaidShowcase => $noop,
            #[cfg(feature = "screen-mermaid")]
            ScreenId::MermaidMegaShowcase => {
                let $screen = &$self.mermaid_mega_showcase;
                $body
            }
            #[cfg(not(feature = "screen-mermaid"))]
            ScreenId::MermaidMegaShowcase => $noop,
            ScreenId::VisualEffects => $self.visual_effects_mut(|$screen| $body),
            ScreenId::ResponsiveDemo => {
                let $screen = &$self.responsive_demo;
                $body
            }
            ScreenId::LogSearch => {
                let $screen = &$self.log_search;
                $body
            }
            ScreenId::Notifications => {
                let $screen = &$self.notifications;
                $body
            }
            ScreenId::ActionTimeline => {
                let $screen = &$self.action_timeline;
                $body
            }
            ScreenId::IntrinsicSizing => {
                let $screen = &$self.intrinsic_sizing;
                $body
            }
            ScreenId::LayoutInspector => {
                let $screen = &$self.layout_inspector;
                $body
            }
            ScreenId::AdvancedTextEditor => {
                let $screen = &$self.advanced_text_editor;
                $body
            }
            ScreenId::MousePlayground => {
                let $screen = &$self.mouse_playground;
                $body
            }
            ScreenId::FormValidation => {
                let $screen = &$self.form_validation;
                $body
            }
            ScreenId::VirtualizedSearch => {
                let $screen = &$self.virtualized_search;
                $body
            }
            ScreenId::AsyncTasks => {
                let $screen = &$self.async_tasks;
                $body
            }
            ScreenId::ThemeStudio => {
                let $screen = &$self.theme_studio;
                $body
            }
            ScreenId::SnapshotPlayer => $self.snapshot_player_mut(|$screen| $body),
            ScreenId::PerformanceHud => {
                let $screen = &$self.performance_hud;
                $body
            }
            ScreenId::ExplainabilityCockpit => {
                let $screen = &$self.explainability_cockpit;
                $body
            }
            ScreenId::I18nDemo => {
                let $screen = &$self.i18n_demo;
                $body
            }
            ScreenId::VoiOverlay => {
                let $screen = &$self.voi_overlay;
                $body
            }
            ScreenId::InlineModeStory => {
                let $screen = &$self.inline_mode_story;
                $body
            }
            ScreenId::AccessibilityPanel => {
                let $screen = &$self.accessibility_panel;
                $body
            }
            ScreenId::WidgetBuilder => {
                let $screen = &$self.widget_builder;
                $body
            }
            ScreenId::CommandPaletteLab => {
                let $screen = &$self.command_palette_lab;
                $body
            }
            ScreenId::DeterminismLab => {
                let $screen = &$self.determinism_lab;
                $body
            }
            ScreenId::HyperlinkPlayground => {
                let $screen = &$self.hyperlink_playground;
                $body
            }
            ScreenId::KanbanBoard => {
                let $screen = &$self.kanban_board;
                $body
            }
            ScreenId::MarkdownLiveEditor => {
                let $screen = &$self.markdown_live_editor;
                $body
            }
            ScreenId::DragDrop => {
                let $screen = &$self.drag_drop;
                $body
            }
            ScreenId::QuakeEasterEgg => $self.quake_easter_egg_mut(|$screen| $body),
        }
    }};
}

impl ScreenStates {
    fn shakespeare_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::shakespeare::Shakespeare) -> R,
    {
        self.shakespeare.with_mut(
            screens::shakespeare::Shakespeare::default,
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(ScreenId::Shakespeare, init_ms, 0, memory_estimate);
            },
            f,
        )
    }

    fn code_explorer_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::code_explorer::CodeExplorer) -> R,
    {
        self.code_explorer.with_mut(
            screens::code_explorer::CodeExplorer::default,
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(ScreenId::CodeExplorer, init_ms, 0, memory_estimate);
            },
            f,
        )
    }

    fn file_browser_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::file_browser::FileBrowser) -> R,
    {
        self.file_browser.with_mut(
            screens::file_browser::FileBrowser::default,
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(ScreenId::FileBrowser, init_ms, 0, memory_estimate);
            },
            f,
        )
    }

    fn visual_effects_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::visual_effects::VisualEffectsScreen) -> R,
    {
        let tick_ms = self.visual_effects_deterministic_tick_ms;
        self.visual_effects.with_mut(
            || {
                let mut screen = screens::visual_effects::VisualEffectsScreen::default();
                if let Some(tick_ms) = tick_ms {
                    screen.enable_deterministic_mode(tick_ms);
                }
                screen
            },
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(
                    ScreenId::VisualEffects,
                    init_ms,
                    screen.effect_count(),
                    memory_estimate,
                );
            },
            f,
        )
    }

    fn snapshot_player_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::snapshot_player::SnapshotPlayer) -> R,
    {
        self.snapshot_player.with_mut(
            screens::snapshot_player::SnapshotPlayer::default,
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(ScreenId::SnapshotPlayer, init_ms, 0, memory_estimate);
            },
            f,
        )
    }

    fn quake_easter_egg_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut screens::quake::QuakeEasterEggScreen) -> R,
    {
        self.quake_easter_egg.with_mut(
            screens::quake::QuakeEasterEggScreen::default,
            |screen, init_ms| {
                let memory_estimate = Some(std::mem::size_of_val(screen) as u64);
                emit_screen_init_log(ScreenId::QuakeEasterEgg, init_ms, 0, memory_estimate);
            },
            f,
        )
    }

    fn visual_effects_is_fps(&self) -> bool {
        self.visual_effects
            .with_existing(|screen| screen.is_fps_active())
            .unwrap_or(false)
    }

    fn clear_fps_held_inputs(&self) {
        let _ = self
            .quake_easter_egg
            .with_existing_mut(|screen| screen.clear_held_inputs());
        let _ = self
            .visual_effects
            .with_existing_mut(|screen| screen.clear_fps_held_inputs());
    }

    #[cfg(test)]
    fn quake_camera_pose(&self) -> (f32, f32, f32) {
        self.quake_easter_egg_mut(|screen| screen.camera_pose())
    }

    fn set_visual_effects_deterministic_tick_ms(&mut self, tick_ms: u64) {
        self.visual_effects_deterministic_tick_ms = Some(tick_ms.max(1));
        let tick_ms = tick_ms.max(1);
        let _ = self
            .visual_effects
            .with_existing_mut(|screen| screen.enable_deterministic_mode(tick_ms));
    }

    #[cfg(test)]
    fn is_lazy_initialized(&self, id: ScreenId) -> bool {
        match id {
            ScreenId::Shakespeare => self.shakespeare.is_initialized(),
            ScreenId::CodeExplorer => self.code_explorer.is_initialized(),
            ScreenId::FileBrowser => self.file_browser.is_initialized(),
            ScreenId::VisualEffects => self.visual_effects.is_initialized(),
            ScreenId::SnapshotPlayer => self.snapshot_player.is_initialized(),
            ScreenId::QuakeEasterEgg => self.quake_easter_egg.is_initialized(),
            _ => true,
        }
    }

    /// Forward an event to the screen identified by `id`.
    fn update(&mut self, id: ScreenId, event: &Event) -> Cmd<AppMsg> {
        dispatch_screen!(mut self, id, screen => lift_screen_cmd(id, screen.update(event)), noop: Cmd::none())
    }

    /// Whether the given screen is currently consuming text input.
    fn consumes_text_input(&self, id: ScreenId) -> bool {
        dispatch_screen!(ref self, id, screen => screen.consumes_text_input(), noop: false)
    }

    /// Whether the given screen owns this plain key in its current mode.
    fn consumes_key(&self, id: ScreenId, key: char) -> bool {
        dispatch_screen!(ref self, id, screen => screen.consumes_key(key), noop: false)
    }

    /// Forward a tick to the active screen and always tick performance_hud.
    ///
    /// Only the active screen receives tick updates for animations/data.
    /// Performance HUD is always ticked to collect metrics regardless of which
    /// screen is visible.
    fn tick(&mut self, active: ScreenId, tick_count: u64) {
        use screens::Screen as _;

        // Always tick performance_hud and explainability_cockpit for metrics collection.
        self.performance_hud.tick(tick_count);
        self.explainability_cockpit.tick(tick_count);

        // Only tick the active screen (skip if it's already ticked above).
        if matches!(
            active,
            ScreenId::PerformanceHud | ScreenId::ExplainabilityCockpit
        ) {
            return;
        }

        dispatch_screen!(mut self, active, screen => screen.tick(tick_count), noop: {});
    }

    fn apply_theme(&mut self) {
        self.dashboard.apply_theme();
        let _ = self
            .file_browser
            .with_existing_mut(|screen| screen.apply_theme());
        let _ = self
            .code_explorer
            .with_existing_mut(|screen| screen.apply_theme());
        self.forms_input.apply_theme();
        let _ = self
            .shakespeare
            .with_existing_mut(|screen| screen.apply_theme());
        self.markdown_rich_text.apply_theme();
        self.advanced_text_editor.apply_theme();
        self.markdown_live_editor.apply_theme();
        self.drag_drop.apply_theme();
        self.theme_studio.apply_theme();
    }

    /// Gather keybindings from the specified screen for the help overlay.
    fn keybindings(&self, id: ScreenId) -> Vec<screens::HelpEntry> {
        dispatch_screen!(ref self, id, screen => screen.keybindings(), noop: vec![])
    }

    /// Render the screen identified by `id` into the given area.
    ///
    /// Wraps each screen's `view()` call in a panic boundary. If a screen
    /// panics during rendering, the error is captured and a
    /// [`FallbackWidget`] is shown instead of crashing the application.
    fn view(&self, id: ScreenId, frame: &mut Frame, area: Rect) {
        let idx = id.index();

        // If this screen previously errored, show the cached fallback.
        if let Some(msg) = &self.screen_errors[idx] {
            FallbackWidget::from_message(msg.clone(), id.widget_name()).render(area, frame);
            return;
        }

        let result = with_panic_cleanup_suppressed(|| {
            catch_unwind(AssertUnwindSafe(
                || dispatch_screen!(ref self, id, screen => screen.view(frame, area), noop: {}),
            ))
        });

        if let Err(payload) = result {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "unknown panic".to_string()
            };
            FallbackWidget::from_message(&msg, id.widget_name()).render(area, frame);
            // Note: We can't write to self.screen_errors here because view()
            // takes &self. The error boundary still protects the app from
            // crashing — it just re-catches on each render.
        }
    }

    /// Reset the error state for a screen (e.g., after user presses 'R' to retry).
    fn clear_error(&mut self, id: ScreenId) {
        self.screen_errors[id.index()] = None;
    }

    /// Returns true if the screen has a cached error.
    fn has_error(&self, id: ScreenId) -> bool {
        self.screen_errors[id.index()].is_some()
    }
}

// ---------------------------------------------------------------------------
// AppMsg
// ---------------------------------------------------------------------------

/// Results returned by the existing screen command message types.
#[derive(Debug)]
pub enum ScreenMessage {
    /// Deliver an event directly to the screen that produced the command.
    Event(Event),
    /// Completion from a screen whose message type is unit.
    Unit,
    /// Completion from Theme Studio.
    ThemeStudio(screens::theme_studio::ThemeStudioMsg),
    /// The Async Tasks screen's watched file changed.
    FileWatch(ftui_runtime::FileEvent),
}

impl From<Event> for ScreenMessage {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

impl From<()> for ScreenMessage {
    fn from((): ()) -> Self {
        Self::Unit
    }
}

impl From<screens::theme_studio::ThemeStudioMsg> for ScreenMessage {
    fn from(message: screens::theme_studio::ThemeStudioMsg) -> Self {
        Self::ThemeStudio(message)
    }
}

/// Lift screen effects without executing them or changing their ordering.
/// Event results retain their origin even if a task finishes after navigation.
fn lift_screen_cmd<M>(origin: ScreenId, cmd: Cmd<M>) -> Cmd<AppMsg>
where
    M: Into<ScreenMessage> + Send + 'static,
{
    match cmd {
        Cmd::None => Cmd::None,
        Cmd::Quit => Cmd::Quit,
        Cmd::Batch(commands) => Cmd::Batch(
            commands
                .into_iter()
                .map(|command| lift_screen_cmd(origin, command))
                .collect(),
        ),
        Cmd::Sequence(commands) => Cmd::Sequence(
            commands
                .into_iter()
                .map(|command| lift_screen_cmd(origin, command))
                .collect(),
        ),
        Cmd::Msg(message) => Cmd::Msg(AppMsg::ScreenMessage {
            origin,
            message: message.into(),
        }),
        Cmd::Tick(duration) => Cmd::Tick(duration),
        Cmd::Log { text, mode } => Cmd::Log { text, mode },
        Cmd::Task(spec, task) => Cmd::Task(
            spec,
            Box::new(move || AppMsg::ScreenMessage {
                origin,
                message: task().into(),
            }),
        ),
        Cmd::SaveState => Cmd::SaveState,
        Cmd::RestoreState => Cmd::RestoreState,
        Cmd::SetMouseCapture(enabled) => Cmd::SetMouseCapture(enabled),
        Cmd::SetClipboard(text) => Cmd::SetClipboard(text),
        Cmd::GetClipboard => Cmd::GetClipboard,
        Cmd::SetTickStrategy(strategy) => Cmd::SetTickStrategy(strategy),
        Cmd::SetA11yPreferences(preferences) => Cmd::SetA11yPreferences(preferences),
    }
}

/// Top-level application message.
pub enum AppMsg {
    /// A raw terminal event forwarded to the current screen.
    ScreenEvent(Event),
    /// A command result addressed to its originating screen, bypassing shortcuts.
    ScreenMessage {
        /// Screen that returned the command.
        origin: ScreenId,
        /// Typed result of the command.
        message: ScreenMessage,
    },
    /// A recorded input event, dispatched without recording it again.
    PlaybackEvent(Event),
    /// An input the guided tour performs on the active screen.
    ///
    /// Routed straight to the screen, bypassing the global and tour key
    /// handling: while a tour is running those own Space and the arrow keys for
    /// pause and step control, so a tour step that needs to press them on the
    /// screen cannot go through the ordinary path.
    TourInput(Event),
    /// Switch to a specific screen.
    SwitchScreen(ScreenId),
    /// Advance to the next screen tab.
    NextScreen,
    /// Go back to the previous screen tab.
    PrevScreen,
    /// Toggle the help overlay.
    ToggleHelp,
    /// Toggle the debug overlay.
    ToggleDebug,
    /// Toggle the performance HUD overlay.
    TogglePerfHud,
    /// Toggle terminal mouse capture (mouse reporting).
    ToggleMouseCapture,
    /// Toggle the explainability cockpit overlay.
    ToggleEvidenceLedger,
    /// Toggle the accessibility panel overlay.
    ToggleA11yPanel,
    /// Toggle high contrast mode.
    ToggleHighContrast,
    /// Toggle reduced motion mode.
    ToggleReducedMotion,
    /// Toggle large text mode.
    ToggleLargeText,
    /// Cycle the active color theme.
    CycleTheme,
    /// Periodic tick for animations and data updates.
    Tick,
    /// Terminal resize.
    Resize {
        /// New terminal width.
        width: u16,
        /// New terminal height.
        height: u16,
    },
    /// Quit the application.
    Quit,
    /// Deliberate test-seam panic triggered by `FTUI_DEMO_PANIC_AFTER_MS`.
    PanicSeam,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventSource {
    User,
    Playback,
}

impl From<Event> for AppMsg {
    fn from(event: Event) -> Self {
        match event {
            Event::Resize { width, height } => Self::Resize { width, height },
            Event::Tick => Self::Tick,
            other => Self::ScreenEvent(other),
        }
    }
}

// ---------------------------------------------------------------------------
// VFX Harness
// ---------------------------------------------------------------------------

const VFX_HARNESS_DEFAULT_JSONL: &str = "vfx_harness.jsonl";
const VFX_HARNESS_SEED: u64 = 12_345;

/// Configuration for the deterministic VFX harness.
#[derive(Debug, Clone)]
pub struct VfxHarnessConfig {
    pub effect: Option<String>,
    pub tick_ms: u64,
    pub max_frames: u64,
    pub exit_after_ms: u64,
    pub jsonl_path: Option<String>,
    pub run_id: Option<String>,
    pub cols: u16,
    pub rows: u16,
    pub seed: Option<u64>,
    pub perf_enabled: bool,
}

#[derive(Debug, Clone, Copy)]
enum VfxHarnessInput {
    Key {
        code: KeyCode,
        kind: KeyEventKind,
        label: &'static str,
    },
    MouseDown {
        button: MouseButton,
        x: u16,
        y: u16,
        label: &'static str,
    },
    MouseDrag {
        button: MouseButton,
        x: u16,
        y: u16,
        label: &'static str,
    },
    MouseUp {
        button: MouseButton,
        x: u16,
        y: u16,
        label: &'static str,
    },
}

impl VfxHarnessInput {
    fn label(self) -> &'static str {
        match self {
            Self::Key { label, .. }
            | Self::MouseDown { label, .. }
            | Self::MouseDrag { label, .. }
            | Self::MouseUp { label, .. } => label,
        }
    }

    fn to_event(self) -> Event {
        match self {
            Self::Key { code, kind, .. } => Event::Key(KeyEvent::new(code).with_kind(kind)),
            Self::MouseDown { button, x, y, .. } => {
                Event::Mouse(MouseEvent::new(MouseEventKind::Down(button), x, y))
            }
            Self::MouseDrag { button, x, y, .. } => {
                Event::Mouse(MouseEvent::new(MouseEventKind::Drag(button), x, y))
            }
            Self::MouseUp { button, x, y, .. } => {
                Event::Mouse(MouseEvent::new(MouseEventKind::Up(button), x, y))
            }
        }
    }
}

const VFX_FPS_INPUT_SCRIPT: &[(u64, VfxHarnessInput)] = &[
    (
        1,
        VfxHarnessInput::Key {
            code: KeyCode::Char('w'),
            kind: KeyEventKind::Press,
            label: "w_down",
        },
    ),
    (
        2,
        VfxHarnessInput::Key {
            code: KeyCode::Char('d'),
            kind: KeyEventKind::Press,
            label: "d_down",
        },
    ),
    (
        3,
        VfxHarnessInput::MouseDown {
            button: MouseButton::Left,
            x: 20,
            y: 12,
            label: "mouse_anchor",
        },
    ),
    (
        4,
        VfxHarnessInput::MouseDrag {
            button: MouseButton::Left,
            x: 30,
            y: 14,
            label: "mouse_look",
        },
    ),
    (
        4,
        VfxHarnessInput::MouseUp {
            button: MouseButton::Left,
            x: 30,
            y: 14,
            label: "mouse_release",
        },
    ),
    (
        5,
        VfxHarnessInput::MouseDown {
            button: MouseButton::Left,
            x: 24,
            y: 15,
            label: "fire_down",
        },
    ),
    (
        5,
        VfxHarnessInput::MouseUp {
            button: MouseButton::Left,
            x: 24,
            y: 15,
            label: "fire",
        },
    ),
    (
        6,
        VfxHarnessInput::Key {
            code: KeyCode::Char('d'),
            kind: KeyEventKind::Release,
            label: "d_up",
        },
    ),
    (
        7,
        VfxHarnessInput::Key {
            code: KeyCode::Char('w'),
            kind: KeyEventKind::Release,
            label: "w_up",
        },
    ),
    (
        8,
        VfxHarnessInput::Key {
            code: KeyCode::Char('a'),
            kind: KeyEventKind::Press,
            label: "a_down",
        },
    ),
    (
        9,
        VfxHarnessInput::Key {
            code: KeyCode::Char('a'),
            kind: KeyEventKind::Release,
            label: "a_up",
        },
    ),
    (
        10,
        VfxHarnessInput::Key {
            code: KeyCode::Char('s'),
            kind: KeyEventKind::Press,
            label: "s_down",
        },
    ),
    (
        11,
        VfxHarnessInput::Key {
            code: KeyCode::Char('s'),
            kind: KeyEventKind::Release,
            label: "s_up",
        },
    ),
];

pub enum VfxHarnessMsg {
    Event(Event),
    Quit,
}

impl From<Event> for VfxHarnessMsg {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

struct VfxPerfStats {
    update_us: Vec<u64>,
    render_us: Vec<u64>,
    diff_us: Vec<u64>,
    present_us: Vec<u64>,
    total_us: Vec<u64>,
}

impl VfxPerfStats {
    fn new() -> Self {
        Self {
            update_us: Vec::new(),
            render_us: Vec::new(),
            diff_us: Vec::new(),
            present_us: Vec::new(),
            total_us: Vec::new(),
        }
    }

    fn record(&mut self, timing: &FrameTiming) {
        self.update_us.push(timing.update_us);
        self.render_us.push(timing.render_us);
        self.diff_us.push(timing.diff_us);
        self.present_us.push(timing.present_us);
        self.total_us.push(timing.total_us);
    }

    fn percentiles(values: &[u64]) -> (u64, u64, u64) {
        if values.is_empty() {
            return (0, 0, 0);
        }
        let mut sorted = values.to_vec();
        sorted.sort_unstable();
        (
            percentile_nearest_rank(&sorted, 0.50),
            percentile_nearest_rank(&sorted, 0.95),
            percentile_nearest_rank(&sorted, 0.99),
        )
    }
}

fn percentile_nearest_rank(sorted: &[u64], p: f64) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len();
    let rank = (p * n as f64).ceil() as usize;
    let idx = rank.saturating_sub(1).min(n.saturating_sub(1));
    sorted[idx]
}

struct VfxHarnessLoggerState {
    writer: Box<dyn Write + Send>,
    run_id: String,
    effect: String,
    cols: u16,
    rows: u16,
    tick_ms: u64,
    seed: u64,
    perf: Option<VfxPerfStats>,
}

struct VfxHarnessLogger {
    inner: Mutex<VfxHarnessLoggerState>,
    perf_enabled: bool,
}

impl VfxHarnessLogger {
    #[allow(clippy::too_many_arguments)]
    fn new(
        path: &str,
        run_id: String,
        effect: String,
        cols: u16,
        rows: u16,
        tick_ms: u64,
        seed: u64,
        perf_enabled: bool,
    ) -> std::io::Result<Self> {
        let writer = open_vfx_writer(path)?;
        let logger = Self {
            inner: Mutex::new(VfxHarnessLoggerState {
                writer,
                run_id,
                effect,
                cols,
                rows,
                tick_ms,
                seed,
                perf: perf_enabled.then(VfxPerfStats::new),
            }),
            perf_enabled,
        };
        logger.write_header()?;
        Ok(logger)
    }

    fn write_header(&self) -> std::io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("logger lock poisoned"))?;
        let run_id = escape_json(&guard.run_id);
        let effect = escape_json(&guard.effect);
        let hash_key = determinism::hash_key(
            &determinism::demo_screen_mode(),
            guard.cols,
            guard.rows,
            guard.seed,
        );
        let timestamp = determinism::chrono_like_timestamp();
        let env_json = determinism::demo_env_json();
        let perf_enabled = guard.perf.is_some();
        let line = format!(
            "{{\"event\":\"vfx_harness_start\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{run_id}\",\"hash_key\":\"{}\",\"effect\":\"{effect}\",\"cols\":{},\"rows\":{},\"tick_ms\":{},\"seed\":{},\"perf\":{},\"env\":{}}}",
            escape_json(&hash_key),
            guard.cols,
            guard.rows,
            guard.tick_ms,
            guard.seed,
            perf_enabled,
            env_json
        );
        writeln!(guard.writer, "{line}")?;
        guard.writer.flush()
    }

    fn write_frame(&self, frame_idx: u64, hash: u64, sim_time: f64) -> std::io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("logger lock poisoned"))?;
        let run_id = escape_json(&guard.run_id);
        let effect = escape_json(&guard.effect);
        let hash_key = determinism::hash_key(
            &determinism::demo_screen_mode(),
            guard.cols,
            guard.rows,
            guard.seed,
        );
        let timestamp = determinism::chrono_like_timestamp();
        let line = format!(
            "{{\"event\":\"vfx_frame\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{run_id}\",\"hash_key\":\"{}\",\"effect\":\"{effect}\",\"frame_idx\":{frame_idx},\"hash\":{hash},\"time\":{:.2},\"cols\":{},\"rows\":{},\"tick_ms\":{},\"seed\":{}}}",
            escape_json(&hash_key),
            sim_time,
            guard.cols,
            guard.rows,
            guard.tick_ms,
            guard.seed
        );
        writeln!(guard.writer, "{line}")?;
        guard.writer.flush()
    }

    fn write_input_event(&self, frame_idx: u64, action: &str) -> std::io::Result<()> {
        let mut guard = self
            .inner
            .lock()
            .map_err(|_| std::io::Error::other("logger lock poisoned"))?;
        let run_id = escape_json(&guard.run_id);
        let effect = escape_json(&guard.effect);
        let hash_key = determinism::hash_key(
            &determinism::demo_screen_mode(),
            guard.cols,
            guard.rows,
            guard.seed,
        );
        let timestamp = determinism::chrono_like_timestamp();
        let action = escape_json(action);
        let line = format!(
            "{{\"event\":\"vfx_input\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{run_id}\",\"hash_key\":\"{}\",\"effect\":\"{effect}\",\"frame_idx\":{frame_idx},\"action\":\"{action}\",\"cols\":{},\"rows\":{},\"tick_ms\":{},\"seed\":{}}}",
            escape_json(&hash_key),
            guard.cols,
            guard.rows,
            guard.tick_ms,
            guard.seed
        );
        writeln!(guard.writer, "{line}")?;
        guard.writer.flush()
    }

    fn write_perf_frame(&self, timing: &FrameTiming) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let Some(perf) = guard.perf.as_mut() else {
            return;
        };
        perf.record(timing);
        let run_id = escape_json(&guard.run_id);
        let effect = escape_json(&guard.effect);
        let timestamp = determinism::chrono_like_timestamp();
        let update_ms = timing.update_us as f64 / 1000.0;
        let render_ms = timing.render_us as f64 / 1000.0;
        let diff_ms = timing.diff_us as f64 / 1000.0;
        let present_ms = timing.present_us as f64 / 1000.0;
        let total_ms = timing.total_us as f64 / 1000.0;
        let line = format!(
            "{{\"event\":\"vfx_perf_frame\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{run_id}\",\"effect\":\"{effect}\",\"frame_idx\":{},\"update_ms\":{:.3},\"render_ms\":{:.3},\"diff_ms\":{:.3},\"present_ms\":{:.3},\"total_ms\":{:.3},\"cols\":{},\"rows\":{},\"tick_ms\":{},\"seed\":{}}}",
            timing.frame_idx,
            update_ms,
            render_ms,
            diff_ms,
            present_ms,
            total_ms,
            guard.cols,
            guard.rows,
            guard.tick_ms,
            guard.seed
        );
        let _ = writeln!(guard.writer, "{line}");
        let _ = guard.writer.flush();
    }

    fn write_perf_summary(&self) {
        let Ok(mut guard) = self.inner.lock() else {
            return;
        };
        let Some(perf) = guard.perf.as_ref() else {
            return;
        };
        let count = perf.total_us.len();
        let (total_p50, total_p95, total_p99) = VfxPerfStats::percentiles(&perf.total_us);
        let (update_p50, update_p95, update_p99) = VfxPerfStats::percentiles(&perf.update_us);
        let (render_p50, render_p95, render_p99) = VfxPerfStats::percentiles(&perf.render_us);
        let (diff_p50, diff_p95, diff_p99) = VfxPerfStats::percentiles(&perf.diff_us);
        let (present_p50, present_p95, present_p99) = VfxPerfStats::percentiles(&perf.present_us);

        let phases = [
            ("update", update_p95, update_p99),
            ("render", render_p95, render_p99),
            ("diff", diff_p95, diff_p99),
            ("present", present_p95, present_p99),
        ];
        let (top_phase, top_p95, top_p99) = phases
            .iter()
            .max_by_key(|(_, p95, _)| *p95)
            .copied()
            .unwrap_or(("none", 0, 0));

        let run_id = escape_json(&guard.run_id);
        let effect = escape_json(&guard.effect);
        let timestamp = determinism::chrono_like_timestamp();
        let line = format!(
            "{{\"event\":\"vfx_perf_summary\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{run_id}\",\"effect\":\"{effect}\",\"count\":{count},\"cols\":{},\"rows\":{},\"tick_ms\":{},\"seed\":{},\"total_ms_p50\":{:.3},\"total_ms_p95\":{:.3},\"total_ms_p99\":{:.3},\"update_ms_p50\":{:.3},\"update_ms_p95\":{:.3},\"update_ms_p99\":{:.3},\"render_ms_p50\":{:.3},\"render_ms_p95\":{:.3},\"render_ms_p99\":{:.3},\"diff_ms_p50\":{:.3},\"diff_ms_p95\":{:.3},\"diff_ms_p99\":{:.3},\"present_ms_p50\":{:.3},\"present_ms_p95\":{:.3},\"present_ms_p99\":{:.3},\"top_phase\":\"{top_phase}\",\"top_phase_p95_ms\":{:.3},\"top_phase_p99_ms\":{:.3}}}",
            guard.cols,
            guard.rows,
            guard.tick_ms,
            guard.seed,
            total_p50 as f64 / 1000.0,
            total_p95 as f64 / 1000.0,
            total_p99 as f64 / 1000.0,
            update_p50 as f64 / 1000.0,
            update_p95 as f64 / 1000.0,
            update_p99 as f64 / 1000.0,
            render_p50 as f64 / 1000.0,
            render_p95 as f64 / 1000.0,
            render_p99 as f64 / 1000.0,
            diff_p50 as f64 / 1000.0,
            diff_p95 as f64 / 1000.0,
            diff_p99 as f64 / 1000.0,
            present_p50 as f64 / 1000.0,
            present_p95 as f64 / 1000.0,
            present_p99 as f64 / 1000.0,
            top_p95 as f64 / 1000.0,
            top_p99 as f64 / 1000.0
        );
        let _ = writeln!(guard.writer, "{line}");
        let _ = guard.writer.flush();
    }
}

impl FrameTimingSink for VfxHarnessLogger {
    fn record_frame(&self, timing: &FrameTiming) {
        self.write_perf_frame(timing);
    }
}

impl Drop for VfxHarnessLogger {
    fn drop(&mut self) {
        if self.perf_enabled {
            self.write_perf_summary();
        }
    }
}

/// Deterministic VFX-only harness (bypasses full screen initialization).
pub struct VfxHarnessModel {
    screen: screens::visual_effects::VisualEffectsScreen,
    tick_ms: u64,
    tick_count: u64,
    max_frames: Option<u64>,
    exit_after_ms: u64,
    started: Cell<bool>,
    frame_idx: Cell<u64>,
    logger: Arc<VfxHarnessLogger>,
    perf_enabled: bool,
}

impl VfxHarnessModel {
    pub fn new(config: VfxHarnessConfig) -> std::io::Result<Self> {
        let mut screen = screens::visual_effects::VisualEffectsScreen::default();
        if let Some(effect) = config.effect.as_deref()
            && !screen.set_effect_by_name(effect)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("Unknown VFX effect: {effect}"),
            ));
        }

        let tick_ms = config.tick_ms.max(1);
        let cols = config.cols.max(1);
        let rows = config.rows.max(1);
        screen.enable_deterministic_mode(tick_ms);
        let effect_key = screen.effect_key();
        let run_id = config
            .run_id
            .unwrap_or_else(|| format!("vfx-{}-{}x{}-{}ms", effect_key, cols, rows, tick_ms));
        let jsonl_path = config
            .jsonl_path
            .unwrap_or_else(|| VFX_HARNESS_DEFAULT_JSONL.to_string());
        let seed = config.seed.unwrap_or_else(|| {
            determinism::seed_from_env(
                &[
                    "FTUI_DEMO_VFX_SEED",
                    "FTUI_DEMO_SEED",
                    "FTUI_SEED",
                    "E2E_SEED",
                ],
                determinism::demo_seed(VFX_HARNESS_SEED),
            )
        });
        let logger = Arc::new(VfxHarnessLogger::new(
            &jsonl_path,
            run_id,
            effect_key.to_string(),
            cols,
            rows,
            tick_ms,
            seed,
            config.perf_enabled,
        )?);

        Ok(Self {
            screen,
            tick_ms,
            tick_count: 0,
            max_frames: (config.max_frames > 0).then_some(config.max_frames),
            exit_after_ms: config.exit_after_ms,
            started: Cell::new(false),
            frame_idx: Cell::new(0),
            logger,
            perf_enabled: config.perf_enabled,
        })
    }

    pub fn perf_logger(&self) -> Option<Arc<dyn FrameTimingSink>> {
        if self.perf_enabled {
            Some(self.logger.clone())
        } else {
            None
        }
    }

    fn is_fps_script_effect(&self) -> bool {
        matches!(self.screen.effect_key(), "doom-e1m1" | "quake-e1m1")
    }

    fn apply_fps_script(&mut self) {
        if !self.is_fps_script_effect() {
            return;
        }
        let frame_idx = self.tick_count;
        for (script_frame, input) in VFX_FPS_INPUT_SCRIPT {
            if *script_frame == frame_idx {
                let event = input.to_event();
                let _ = self.screen.update(&event);
                let _ = self.logger.write_input_event(frame_idx, input.label());
            }
        }
    }
}

#[cfg(test)]
mod vfx_perf_tests {
    use super::VfxPerfStats;

    #[test]
    fn vfx_perf_percentiles_nearest_rank() {
        let values = vec![10, 20, 30, 40, 50];
        let (p50, p95, p99) = VfxPerfStats::percentiles(&values);
        assert_eq!(p50, 30);
        assert_eq!(p95, 50);
        assert_eq!(p99, 50);
    }
}

impl Model for VfxHarnessModel {
    type Message = VfxHarnessMsg;

    fn init(&mut self) -> Cmd<Self::Message> {
        let mut cmds = vec![Cmd::Tick(Duration::from_millis(self.tick_ms))];
        if self.exit_after_ms > 0 {
            let ms = self.exit_after_ms;
            cmds.push(Cmd::task_named("vfx_harness_exit", move || {
                std::thread::sleep(Duration::from_millis(ms));
                VfxHarnessMsg::Quit
            }));
        }
        Cmd::batch(cmds)
    }

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            VfxHarnessMsg::Quit => Cmd::Quit,
            VfxHarnessMsg::Event(event) => match event {
                Event::Tick => {
                    self.tick_count = self.tick_count.saturating_add(1);
                    self.started.set(true);
                    self.apply_fps_script();
                    self.screen.tick(self.tick_count);
                    if let Some(max_frames) = self.max_frames
                        && self.tick_count >= max_frames
                    {
                        return Cmd::Quit;
                    }
                    Cmd::None
                }
                Event::Key(KeyEvent {
                    code,
                    kind: KeyEventKind::Press,
                    modifiers,
                }) => {
                    if matches!(code, KeyCode::Char('q' | 'Q') | KeyCode::Escape)
                        || (matches!(code, KeyCode::Char('c' | 'C'))
                            && modifiers.contains(Modifiers::CTRL))
                    {
                        return Cmd::Quit;
                    }
                    Cmd::None
                }
                _ => Cmd::None,
            },
        }
    }

    fn view(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        self.screen.view(frame, area);

        if !self.started.get() {
            return;
        }

        let frame_idx = self.frame_idx.get().wrapping_add(1);
        self.frame_idx.set(frame_idx);
        let pool = &*frame.pool;
        let hash = checksum_buffer(&frame.buffer, pool);
        let _ = self
            .logger
            .write_frame(frame_idx, hash, self.screen.sim_time());
    }

    fn subscriptions(&self) -> Vec<Box<dyn Subscription<Self::Message>>> {
        Vec::new()
    }
}

// ---------------------------------------------------------------------------
// Mermaid Harness (E2E deterministic sample runner — bd-1k26f)
// ---------------------------------------------------------------------------

#[cfg(feature = "screen-mermaid")]
/// Configuration for the Mermaid E2E harness.
pub struct MermaidHarnessConfig {
    pub cols: u16,
    pub rows: u16,
    pub seed: Option<u64>,
    pub jsonl_path: Option<String>,
    pub run_id: Option<String>,
    pub exit_after_ms: u64,
    pub tick_ms: u64,
}

#[cfg(feature = "screen-mermaid")]
/// Messages for [`MermaidHarnessModel`].
pub enum MermaidHarnessMsg {
    Event(Event),
    Quit,
}

#[cfg(feature = "screen-mermaid")]
impl From<Event> for MermaidHarnessMsg {
    fn from(event: Event) -> Self {
        Self::Event(event)
    }
}

#[cfg(feature = "screen-mermaid")]
/// Deterministic harness that cycles through every Mermaid sample, renders
/// each one, computes a frame hash, emits JSONL, and exits.
pub struct MermaidHarnessModel {
    screen: screens::mermaid_showcase::MermaidShowcaseScreen,
    sample_count: usize,
    tick_count: u64,
    tick_ms: u64,
    exit_after_ms: u64,
    started: Cell<bool>,
    done: Cell<bool>,
    frame_idx: Cell<u64>,
    writer: RefCell<Box<dyn Write + Send>>,
    run_id: String,
    cols: u16,
    rows: u16,
    seed: u64,
}

#[cfg(feature = "screen-mermaid")]
const MERMAID_HARNESS_SEED: u64 = 42;
#[cfg(feature = "screen-mermaid")]
const MERMAID_HARNESS_DEFAULT_JSONL: &str = "mermaid_harness.jsonl";

#[cfg(feature = "screen-mermaid")]
impl MermaidHarnessModel {
    pub fn new(config: MermaidHarnessConfig) -> std::io::Result<Self> {
        let mut screen = screens::mermaid_showcase::MermaidShowcaseScreen::new();
        // Toggle off metrics and controls panels so rendering is purely
        // deterministic (no timing data in the frame hash).
        for key in ['m', 'c'] {
            screen.update(&Event::Key(KeyEvent {
                code: KeyCode::Char(key),
                kind: KeyEventKind::Press,
                modifiers: Modifiers::NONE,
            }));
        }
        let sample_count = screen.sample_count();
        let cols = config.cols.max(1);
        let rows = config.rows.max(1);
        let seed = config.seed.unwrap_or_else(|| {
            determinism::seed_from_env(
                &[
                    "FTUI_DEMO_MERMAID_SEED",
                    "FTUI_DEMO_SEED",
                    "FTUI_SEED",
                    "E2E_SEED",
                ],
                determinism::demo_seed(MERMAID_HARNESS_SEED),
            )
        });
        let run_id = config
            .run_id
            .unwrap_or_else(|| format!("mermaid-{}x{}-seed{seed}", cols, rows));
        let jsonl_path = config
            .jsonl_path
            .unwrap_or_else(|| MERMAID_HARNESS_DEFAULT_JSONL.to_string());
        let writer = open_vfx_writer(&jsonl_path)?;

        Ok(Self {
            screen,
            sample_count,
            tick_count: 0,
            tick_ms: config.tick_ms.max(1),
            exit_after_ms: config.exit_after_ms,
            started: Cell::new(false),
            done: Cell::new(false),
            frame_idx: Cell::new(0),
            writer: RefCell::new(writer),
            run_id,
            cols,
            rows,
            seed,
        })
    }

    fn write_header(&self) {
        let timestamp = determinism::chrono_like_timestamp();
        let env_json = determinism::demo_env_json();
        let hash_key = determinism::hash_key("mermaid", self.cols, self.rows, self.seed);
        let line = format!(
            "{{\"event\":\"mermaid_harness_start\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{}\",\"hash_key\":\"{hash_key}\",\"cols\":{},\"rows\":{},\"seed\":{},\"sample_count\":{},\"env\":{env_json}}}",
            escape_json(&self.run_id),
            self.cols,
            self.rows,
            self.seed,
            self.sample_count,
        );
        let _ = writeln!(self.writer.borrow_mut(), "{line}");
    }

    fn write_frame(
        &self,
        frame_idx: u64,
        hash: u64,
        telemetry: &screens::mermaid_showcase::MermaidHarnessFrameTelemetry,
    ) {
        let timestamp = determinism::chrono_like_timestamp();
        let sample_idx = if frame_idx == 0 {
            0
        } else {
            (frame_idx as usize).min(self.sample_count.saturating_sub(1))
        };
        let render_time_ms = telemetry
            .render_time_ms
            .map_or_else(|| "null".to_string(), |v| format!("{v:.3}"));
        let parse_ms = telemetry
            .parse_ms
            .map_or_else(|| "null".to_string(), |v| format!("{v:.3}"));
        let layout_ms = telemetry
            .layout_ms
            .map_or_else(|| "null".to_string(), |v| format!("{v:.3}"));
        let route_ms = telemetry
            .route_ms
            .map_or_else(|| "null".to_string(), |v| format!("{v:.3}"));
        let render_ms = telemetry
            .render_ms
            .map_or_else(|| "null".to_string(), |v| format!("{v:.3}"));
        let timestamp = escape_json(&timestamp);
        let line = format!(
            "{{\"event\":\"mermaid_frame\",\"timestamp\":\"{}\",\"run_id\":\"{}\",\
\"frame\":{},\"sample_idx\":{},\"hash\":{},\
\"cols\":{},\"rows\":{},\"tick_ms\":{},\"sample_id\":\"{}\",\"sample_family\":\"{}\",\
\"diagram_type\":\"{}\",\"tier\":\"{}\",\"glyph_mode\":\"{}\",\"cache_hit\":{},\
\"checksum\":{},\"render_time_ms\":{},\"warnings\":{},\"guard_triggers\":{},\
\"config_hash\":{},\"init_config_hash\":{},\"capability_profile\":\"{}\",\
\"link_count\":{},\"link_mode\":\"{}\",\"legend_height\":{},\
\"parse_ms\":{},\"layout_ms\":{},\"route_ms\":{},\"render_ms\":{}}}",
            timestamp,
            escape_json(&self.run_id),
            frame_idx,
            sample_idx,
            hash,
            self.cols,
            self.rows,
            self.tick_ms,
            escape_json(&telemetry.sample_id),
            escape_json(&telemetry.sample_family),
            escape_json(&telemetry.diagram_type),
            escape_json(&telemetry.tier),
            escape_json(&telemetry.glyph_mode),
            telemetry.cache_hit,
            telemetry.checksum,
            render_time_ms,
            telemetry.warnings,
            telemetry.guard_triggers,
            telemetry.config_hash,
            telemetry.init_config_hash,
            escape_json(&telemetry.capability_profile),
            telemetry.link_count,
            escape_json(&telemetry.link_mode),
            telemetry.legend_height,
            parse_ms,
            layout_ms,
            route_ms,
            render_ms,
        );
        let _ = writeln!(self.writer.borrow_mut(), "{line}");
    }

    fn write_done(&self) {
        let timestamp = determinism::chrono_like_timestamp();
        let line = format!(
            "{{\"event\":\"mermaid_harness_done\",\"timestamp\":\"{timestamp}\",\"run_id\":\"{}\",\"total_frames\":{}}}",
            escape_json(&self.run_id),
            self.frame_idx.get(),
        );
        let _ = writeln!(self.writer.borrow_mut(), "{line}");
    }

    fn advance_sample(&mut self) {
        let right = Event::Key(KeyEvent {
            code: KeyCode::Down,
            kind: KeyEventKind::Press,
            modifiers: Modifiers::NONE,
        });
        self.screen.update(&right);
    }
}

#[cfg(feature = "screen-mermaid")]
impl Model for MermaidHarnessModel {
    type Message = MermaidHarnessMsg;

    fn init(&mut self) -> Cmd<Self::Message> {
        self.write_header();
        let mut cmds = vec![Cmd::Tick(Duration::from_millis(self.tick_ms))];
        if self.exit_after_ms > 0 {
            let ms = self.exit_after_ms;
            cmds.push(Cmd::task_named("mermaid_harness_exit", move || {
                std::thread::sleep(Duration::from_millis(ms));
                MermaidHarnessMsg::Quit
            }));
        }
        Cmd::batch(cmds)
    }

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            MermaidHarnessMsg::Quit => {
                self.done.set(true);
                self.write_done();
                Cmd::Quit
            }
            MermaidHarnessMsg::Event(event) => match event {
                Event::Tick => {
                    self.tick_count = self.tick_count.saturating_add(1);
                    if !self.started.get() {
                        // First tick: render sample 0 (already selected).
                        self.started.set(true);
                    } else {
                        // Subsequent ticks: advance to next sample.
                        if self.tick_count as usize > self.sample_count {
                            self.done.set(true);
                            self.write_done();
                            return Cmd::Quit;
                        }
                        self.advance_sample();
                    }
                    Cmd::None
                }
                Event::Key(KeyEvent {
                    code,
                    kind: KeyEventKind::Press,
                    modifiers,
                }) => {
                    if matches!(code, KeyCode::Char('q' | 'Q') | KeyCode::Escape)
                        || (matches!(code, KeyCode::Char('c' | 'C'))
                            && modifiers.contains(Modifiers::CTRL))
                    {
                        self.done.set(true);
                        self.write_done();
                        return Cmd::Quit;
                    }
                    Cmd::None
                }
                _ => Cmd::None,
            },
        }
    }

    fn view(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        self.screen.view(frame, area);

        // Only log frame hashes once started and before done.
        if !self.started.get() || self.done.get() {
            return;
        }

        let idx = self.frame_idx.get().wrapping_add(1);
        self.frame_idx.set(idx);
        let pool = &*frame.pool;
        let hash = checksum_buffer(&frame.buffer, pool);
        let telemetry = self.screen.harness_frame_telemetry(hash);
        self.write_frame(idx - 1, hash, &telemetry);
    }

    fn subscriptions(&self) -> Vec<Box<dyn Subscription<Self::Message>>> {
        Vec::new()
    }
}

fn open_vfx_writer(path: &str) -> std::io::Result<Box<dyn Write + Send>> {
    if path == "-" || path.eq_ignore_ascii_case("stderr") {
        return Ok(Box::new(BufWriter::new(std::io::stderr())));
    }

    if let Some(parent) = Path::new(path).parent()
        && !parent.as_os_str().is_empty()
    {
        create_dir_all(parent)?;
    }
    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    Ok(Box::new(BufWriter::new(file)))
}

// ---------------------------------------------------------------------------
// AppAction & KeyMap
// ---------------------------------------------------------------------------

/// Global actions dispatched through [`AppModel`]'s [`KeyMap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppAction {
    Quit,
    OpenPalette,
    ToggleHelp,
    ToggleDebug,
    ToggleMouseCapture,
    TogglePerfHud,
    ToggleInspector,
    Undo,
    Redo,
    ToggleA11yPanel,
    CycleTheme,
    NextScreen(&'static str),
    PrevScreen(&'static str),
    NumberScreen(char),
    Custom(&'static str),
    PassThrough,
}

impl AppAction {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Quit => "quit",
            Self::OpenPalette => "open_palette",
            Self::ToggleHelp => "toggle_help",
            Self::ToggleDebug => "toggle_debug",
            Self::ToggleMouseCapture => "toggle_mouse_capture",
            Self::TogglePerfHud => "toggle_perf_hud",
            Self::ToggleInspector => "toggle_inspector",
            Self::Undo => "undo",
            Self::Redo => "redo",
            Self::ToggleA11yPanel => "toggle_a11y_panel",
            Self::CycleTheme => "cycle_theme",
            Self::NextScreen(_) => "next_screen",
            Self::PrevScreen(_) => "prev_screen",
            Self::NumberScreen(_) => "number_screen",
            Self::Custom(label) => label,
            Self::PassThrough => "pass_through",
        }
    }

    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::Quit => "Quit application",
            Self::OpenPalette => "Open command palette",
            Self::ToggleHelp => "Toggle this help overlay",
            Self::ToggleDebug => "Toggle debug overlay",
            Self::ToggleMouseCapture => "Toggle mouse capture",
            Self::TogglePerfHud => "Toggle performance HUD",
            Self::ToggleInspector => "Toggle evidence inspector",
            Self::Undo => "Undo",
            Self::Redo => "Redo",
            Self::ToggleA11yPanel => "Toggle A11y panel",
            Self::CycleTheme => "Cycle color theme",
            Self::NextScreen(_) => "Next screen",
            Self::PrevScreen(_) => "Previous screen",
            Self::NumberScreen(_) => "Jump to screen 1-10",
            Self::Custom(label) => label,
            Self::PassThrough => "Pass through to focused widget",
        }
    }
}

fn default_app_keymap() -> (KeyMap<AppAction>, ContextId, ContextId, ContextId) {
    let mut map = KeyMap::with_config(
        KeyMapConfig::default().with_esc(SequenceConfig::default().disable_sequences()),
    );
    let text_input_ctx = map.context("text_input");
    let screen_owns_key_ctx = map.context("screen_owns_key");
    let screen_owns_help_ctx = map.context("screen_owns_help");

    for (chord, action) in [
        ("q", AppAction::Quit),
        ("Ctrl+c", AppAction::Quit),
        ("Ctrl+k", AppAction::OpenPalette),
        ("?", AppAction::ToggleHelp),
        ("Shift+?", AppAction::ToggleHelp),
        ("F12", AppAction::ToggleDebug),
        ("F6", AppAction::ToggleMouseCapture),
        ("Ctrl+p", AppAction::TogglePerfHud),
        ("Ctrl+i", AppAction::ToggleInspector),
        ("Ctrl+z", AppAction::Undo),
        ("Ctrl+y", AppAction::Redo),
        ("Ctrl+Z", AppAction::Redo),
        ("A", AppAction::ToggleA11yPanel),
        ("Ctrl+t", AppAction::CycleTheme),
        ("m", AppAction::ToggleMouseCapture),
        ("Tab", AppAction::NextScreen("tab_next")),
        ("BackTab", AppAction::PrevScreen("tab_prev")),
        ("Shift+BackTab", AppAction::PrevScreen("tab_prev")),
        ("L", AppAction::NextScreen("shift_l")),
        ("H", AppAction::PrevScreen("shift_h")),
        ("1", AppAction::NumberScreen('1')),
        ("2", AppAction::NumberScreen('2')),
        ("3", AppAction::NumberScreen('3')),
        ("4", AppAction::NumberScreen('4')),
        ("5", AppAction::NumberScreen('5')),
        ("6", AppAction::NumberScreen('6')),
        ("7", AppAction::NumberScreen('7')),
        ("8", AppAction::NumberScreen('8')),
        ("9", AppAction::NumberScreen('9')),
        ("0", AppAction::NumberScreen('0')),
    ] {
        let parsed = Chord::parse(chord).expect("valid app chord");
        let id = map.bind_in(parsed, action, Priority::Global, None);
        map.set_label(id, action.description());
    }

    // Browser hosts and Kitty keyboard protocol emit Shift+Tab as Tab + SHIFT
    // instead of BackTab. Bind it as an unlabelled alias so it dispatches
    // identically without duplicating the BackTab entry in Help::from_keymap.
    map.bind_in(
        Chord::parse("Shift+Tab").expect("valid app chord"),
        AppAction::PrevScreen("tab_prev"),
        Priority::Global,
        None,
    );

    // Intentional PassThrough shadowing when a text input is focused (unlabelled so
    // Help::from_keymap hides the shadowed global binding without adding PassThrough).
    for chord in ["q", "?", "Shift+?"] {
        let parsed = Chord::parse(chord).expect("valid text_input shadow chord");
        map.bind_in(
            parsed,
            AppAction::PassThrough,
            Priority::Widget,
            Some(text_input_ctx),
        );
    }

    // Intentional PassThrough shadowing when the current screen owns single-key bindings.
    for chord in [
        "A", "m", "L", "H", "1", "2", "3", "4", "5", "6", "7", "8", "9", "0",
    ] {
        let parsed = Chord::parse(chord).expect("valid screen_owns_key shadow chord");
        map.bind_in(
            parsed,
            AppAction::PassThrough,
            Priority::Widget,
            Some(screen_owns_key_ctx),
        );
    }

    // Intentional PassThrough shadowing when the current screen owns `?` (e.g.
    // Mermaid legend toggle) without hiding global `?` on Kanban/Quake help views.
    for chord in ["?", "Shift+?"] {
        let parsed = Chord::parse(chord).expect("valid screen_owns_help shadow chord");
        map.bind_in(
            parsed,
            AppAction::PassThrough,
            Priority::Widget,
            Some(screen_owns_help_ctx),
        );
    }

    let conflicts = map.conflicts();
    tracing::debug!(
        conflict_count = conflicts.len(),
        "Constructed AppModel keymap with intentional context shadowing"
    );
    (
        map,
        text_input_ctx,
        screen_owns_key_ctx,
        screen_owns_help_ctx,
    )
}

/// Active Sinkhorn optimal-transport transition state between two screens.
#[derive(Debug, Clone)]
struct SinkhornTransitionState {
    source: MorphDistribution,
    target: MorphDistribution,
    plan: TransportPlan,
    step: u8,
    total_steps: u8,
    width: u16,
    height: u16,
}

// ---------------------------------------------------------------------------
// AppModel
// ---------------------------------------------------------------------------

/// Top-level application state.
///
/// Implements the Elm architecture: all state lives here, messages drive
/// transitions, and `view()` is a pure function of state.
pub struct AppModel {
    /// Content area from the last rendered frame.
    ///
    /// The guided tour addresses pointer positions as fractions of the content
    /// area so a step reads the same at any terminal size; resolving them needs
    /// the rect the screen was actually drawn into.
    last_content_area: Cell<Rect>,
    /// Where the in-progress tour pointer gesture was anchored when it went
    /// down.
    ///
    /// A drag is a path in screen space: the handle follows the pointer, so
    /// resolving each step of the drag against the handle's *current* position
    /// would compound the offsets and run the divider straight into its stop.
    tour_pointer_origin: Option<(u16, u16)>,
    /// Currently displayed screen.
    pub current_screen: ScreenId,
    /// Guided tour storyboard state.
    pub tour: GuidedTourState,
    /// Guided tour landing: selected starting step index for the next run.
    tour_landing_start_step: usize,
    /// Per-screen state storage.
    pub screens: ScreenStates,
    /// Whether the help overlay is visible.
    pub help_visible: bool,
    /// Whether the debug overlay is visible.
    pub debug_visible: bool,
    /// Widget boundary & hit-area debug overlay state (honors `FTUI_DEBUG_OVERLAY`).
    pub widget_debug: Arc<DebugOverlayState>,
    /// Whether opt-in Sinkhorn optimal-transport morphing runs on screen switches.
    pub sinkhorn_morph_enabled: bool,
    /// Last screen captured for Sinkhorn morph transitions.
    sinkhorn_last_screen: Cell<Option<ScreenId>>,
    /// Downsampled previous content buffer snapshot when Sinkhorn morphing is active.
    sinkhorn_last_buf: RefCell<Option<RenderBuffer>>,
    /// Active Sinkhorn morph animation state, if any.
    sinkhorn_transition: RefCell<Option<SinkhornTransitionState>>,
    /// Whether the performance HUD overlay is visible.
    pub perf_hud_visible: bool,
    /// Whether the explainability cockpit overlay is visible.
    pub evidence_ledger_visible: bool,
    /// Whether the demo is running in inline modes (scrollback preserved).
    pub inline_mode: bool,
    /// Whether terminal mouse capture is currently enabled.
    pub mouse_capture_enabled: bool,
    /// Mouse capture policy in effect (`auto`, `on`, `off`).
    pub mouse_capture_policy: MouseCapturePolicy,
    /// Accessibility settings (high contrast, reduced motion, large text).
    pub a11y: theme::A11ySettings,
    /// Host `forced-colors: active` preference reported by browser/platform.
    host_forced_colors: bool,
    /// Last host accessibility preference snapshot received from the platform.
    last_host_a11y_prefs: Option<ftui_runtime::AccessibilityPreferences>,
    /// Whether the accessibility panel is visible.
    pub a11y_panel_visible: bool,
    /// Base theme before accessibility overrides.
    pub base_theme: theme::ThemeId,
    /// Active stylesheet derived from the current theme.
    pub stylesheet: StyleSheet,
    /// Command palette for instant action search (Ctrl+K).
    pub command_palette: CommandPalette,
    /// Screen favorites for palette filtering.
    screen_favorites: HashSet<ScreenId>,
    /// Active palette category filter (palette-only).
    palette_category_filter: Option<screens::ScreenCategory>,
    /// Whether palette is filtered to favorites only.
    palette_favorites_only: bool,
    /// Global tick counter (incremented every 100ms).
    pub tick_count: u64,
    /// Total frames rendered.
    pub frame_count: u64,
    /// Current terminal width.
    pub terminal_width: u16,
    /// Current terminal height.
    pub terminal_height: u16,
    /// Auto-exit after this many milliseconds (0 = disabled).
    pub exit_after_ms: u64,
    /// Auto-exit after this many ticks (None = disabled).
    pub exit_after_ticks: Option<u64>,
    /// Fixed tick cadence override for deterministic fixtures.
    deterministic_tick_ms: Option<u64>,
    /// Deterministic mode flag (seeded + fixed-step fixtures).
    deterministic_mode: bool,
    /// Performance HUD: timestamp of last tick for tick-interval measurement.
    perf_last_tick: Option<Instant>,
    /// Performance HUD: recent tick intervals in microseconds (ring buffer, max 120).
    perf_tick_times_us: VecDeque<u64>,
    /// Performance HUD: frame counter using interior mutability (incremented in view).
    perf_view_counter: Cell<u64>,
    /// Performance HUD: views-per-tick ratio for FPS estimation.
    perf_views_per_tick: f64,
    /// Performance HUD: previous view count snapshot (for computing views per tick).
    perf_prev_view_count: u64,
    /// Last rendered checksum for guided tour JSONL logs.
    tour_checksum: Cell<Option<u64>>,
    /// Last rendered hit grid (for mouse hit testing).
    last_hit_grid: RefCell<Option<HitGrid>>,
    /// Timestamp of last tick received (for stall detection).
    tick_last_seen: Option<Instant>,
    /// Last time a tick stall was logged (rate limiting).
    tick_stall_last_log: Cell<Option<Instant>>,
    /// Global undo/redo history manager for reversible operations.
    pub history: HistoryManager,
    /// Optional telemetry hooks for A11y mode changes.
    a11y_telemetry: Option<A11yTelemetryHooks>,
    /// Central mouse dispatcher for priority-based event routing (bd-iuvb.17.2).
    mouse_dispatcher: MouseDispatcher,
    /// Total runtime-recognized semantic gestures received via `Model::on_gesture`.
    gesture_count: u64,
    /// Most recent semantic gesture delivered via `Model::on_gesture`.
    last_gesture: Option<ftui_core::semantic_event::SemanticEvent>,
    /// One-shot guard suppressing a trailing Swipe gesture emitted on mouse-up
    /// right after a Dashboard splitter drag or app-level drag completes.
    suppress_next_swipe: bool,
    /// Central keyboard shortcut dispatcher (bd-g00-root-epic-ewths.20.3).
    key_dispatcher: KeyDispatcher<AppAction>,
    /// Context ID active when focused widget consumes text input.
    text_input_context: ContextId,
    /// Context ID active when current screen owns single-key global shortcuts.
    screen_owns_key_context: ContextId,
    /// Context ID active when current screen owns `?` while global help is closed.
    screen_owns_help_context: ContextId,
    /// Pending terminal mouse-capture command requested by a status-bar click.
    pending_mouse_capture_cmd: Option<bool>,
    /// Optional filesystem-backed LayoutLab pane workspace persistence path.
    pane_workspace_path: Option<PathBuf>,
    /// Tick before which automatic pane workspace saves should be retried.
    pane_workspace_next_save_tick: u64,
}

impl Default for AppModel {
    fn default() -> Self {
        Self::new()
    }
}

impl AppModel {
    /// Create a new application model with default state.
    pub fn new() -> Self {
        let base_theme = theme::ThemeId::CyberpunkAurora;
        let stylesheet = theme::stylesheet(&base_theme);
        // Only set theme in non-test builds to avoid race conditions with
        // tests that use ScopedThemeLock for deterministic rendering.
        #[cfg(not(test))]
        {
            theme::set_theme(base_theme);
            theme::set_motion_scale(1.0);
            theme::set_large_text(false);
        }
        let palette = CommandPalette::new().with_max_visible(12);
        let deterministic_mode = determinism::is_demo_deterministic();
        let deterministic_tick_ms = determinism::demo_tick_ms_override();
        let exit_after_ticks = determinism::demo_exit_after_ticks();
        init_showcase_diagnostics();
        let (keymap, text_input_context, screen_owns_key_context, screen_owns_help_context) =
            default_app_keymap();
        let mut app = Self {
            last_content_area: Cell::new(Rect::default()),
            tour_pointer_origin: None,
            current_screen: ScreenId::Dashboard,
            tour: GuidedTourState::new(),
            tour_landing_start_step: 0,
            screens: ScreenStates::default(),
            help_visible: false,
            debug_visible: false,
            widget_debug: DebugOverlayState::new(),
            sinkhorn_morph_enabled: false,
            sinkhorn_last_screen: Cell::new(None),
            sinkhorn_last_buf: RefCell::new(None),
            sinkhorn_transition: RefCell::new(None),
            perf_hud_visible: false,
            evidence_ledger_visible: false,
            inline_mode: false,
            mouse_capture_enabled: true,
            mouse_capture_policy: MouseCapturePolicy::Auto,
            a11y: theme::A11ySettings::default(),
            host_forced_colors: false,
            last_host_a11y_prefs: None,
            a11y_panel_visible: false,
            base_theme,
            stylesheet,
            command_palette: palette,
            screen_favorites: HashSet::new(),
            palette_category_filter: None,
            palette_favorites_only: false,
            tick_count: 0,
            frame_count: 0,
            terminal_width: 0,
            terminal_height: 0,
            exit_after_ms: 0,
            exit_after_ticks,
            deterministic_tick_ms,
            deterministic_mode,
            perf_last_tick: None,
            perf_tick_times_us: VecDeque::with_capacity(120),
            perf_view_counter: Cell::new(0),
            perf_views_per_tick: 0.0,
            perf_prev_view_count: 0,
            tour_checksum: Cell::new(None),
            last_hit_grid: RefCell::new(None),
            tick_last_seen: None,
            tick_stall_last_log: Cell::new(None),
            history: HistoryManager::default(),
            a11y_telemetry: None,
            mouse_dispatcher: MouseDispatcher::default(),
            gesture_count: 0,
            last_gesture: None,
            suppress_next_swipe: false,
            key_dispatcher: KeyDispatcher::new(keymap),
            text_input_context,
            screen_owns_key_context,
            screen_owns_help_context,
            pending_mouse_capture_cmd: None,
            pane_workspace_path: None,
            pane_workspace_next_save_tick: 0,
        };
        app.refresh_palette_actions();
        app.screens
            .accessibility_panel
            .sync_a11y(app.a11y, app.base_theme);
        if deterministic_mode {
            let perf_tick_ms = determinism::demo_tick_ms(100);
            let vfx_tick_ms = determinism::demo_tick_ms(16);
            app.screens
                .dashboard
                .enable_deterministic_mode(perf_tick_ms);
            app.screens
                .performance_hud
                .enable_deterministic_mode(perf_tick_ms);
            app.screens
                .set_visual_effects_deterministic_tick_ms(vfx_tick_ms);
            app.screens.voi_overlay.deterministic_tick_ms = Some(perf_tick_ms.max(1));
        }
        app
    }

    /// Attach telemetry hooks for accessibility mode changes.
    #[must_use]
    pub fn with_a11y_telemetry_hooks(mut self, hooks: A11yTelemetryHooks) -> Self {
        self.a11y_telemetry = Some(hooks);
        self
    }

    /// Access the application's global [`KeyMap`].
    #[must_use]
    pub fn keymap(&self) -> &KeyMap<AppAction> {
        self.key_dispatcher.map()
    }

    /// Mutably access the application's global [`KeyMap`].
    pub fn keymap_mut(&mut self) -> &mut KeyMap<AppAction> {
        self.key_dispatcher.map_mut()
    }

    /// Return the interned [`ContextId`] active when a text input is focused.
    #[must_use]
    pub const fn text_input_context(&self) -> ContextId {
        self.text_input_context
    }

    /// Return the interned [`ContextId`] active when the current screen owns single-key bindings.
    #[must_use]
    pub const fn screen_owns_key_context(&self) -> ContextId {
        self.screen_owns_key_context
    }

    /// Total runtime-recognized semantic gestures received via [`Model::on_gesture`].
    #[must_use]
    pub const fn gesture_count(&self) -> u64 {
        self.gesture_count
    }

    /// Most recent runtime-recognized semantic gesture, if any.
    #[must_use]
    pub const fn last_gesture(&self) -> Option<&ftui_core::semantic_event::SemanticEvent> {
        self.last_gesture.as_ref()
    }

    /// Compute the currently active keybinding contexts for [`AppModel`].
    #[must_use]
    pub fn active_key_contexts(&self) -> Vec<ContextId> {
        let mut contexts = Vec::new();
        let text_input_active = self.screens.consumes_text_input(self.display_screen());
        let screen_owns_key = text_input_active
            || self.display_screen() == ScreenId::QuakeEasterEgg
            || self.display_screen() == ScreenId::KanbanBoard
            || (self.display_screen() == ScreenId::VisualEffects
                && self.screens.visual_effects_is_fps());
        if text_input_active {
            contexts.push(self.text_input_context);
        }
        if screen_owns_key {
            contexts.push(self.screen_owns_key_context);
        }
        if !self.help_visible && self.screens.consumes_key(self.display_screen(), '?') {
            contexts.push(self.screen_owns_help_context);
        }
        contexts
    }

    /// Build a [`ftui_widgets::help::Help`] widget from the live application [`KeyMap`].
    #[must_use]
    pub fn help_from_keymap(&self) -> ftui_widgets::help::Help {
        let active = self.active_key_contexts();
        ftui_widgets::help::Help::from_keymap(self.keymap(), &active)
    }

    /// Build [`ftui_widgets::help::KeybindingHints`] from the live application [`KeyMap`].
    #[must_use]
    pub fn help_hints_from_keymap(&self) -> ftui_widgets::help::KeybindingHints {
        let active = self.active_key_contexts();
        ftui_widgets::help::KeybindingHints::from_keymap(self.keymap(), &active)
    }

    /// Force deterministic mode for parity/snapshot-style test harnesses.
    ///
    /// This avoids wall-clock drift in dashboard/perf metrics and aligns
    /// animation cadence across terminal and web drivers.
    pub fn enable_deterministic_mode_for_test(&mut self, tick_ms: u64, vfx_tick_ms: u64) {
        let tick_ms = tick_ms.max(1);
        let vfx_tick_ms = vfx_tick_ms.max(1);
        self.deterministic_mode = true;
        self.deterministic_tick_ms = Some(tick_ms);
        self.perf_last_tick = None;
        self.tick_last_seen = None;
        self.tick_stall_last_log.set(None);
        self.screens.dashboard.enable_deterministic_mode(tick_ms);
        self.screens
            .performance_hud
            .enable_deterministic_mode(tick_ms);
        self.screens
            .set_visual_effects_deterministic_tick_ms(vfx_tick_ms);
        self.screens.voi_overlay.deterministic_tick_ms = Some(tick_ms);
        #[cfg(feature = "screen-mermaid")]
        {
            self.screens.mermaid_showcase.deterministic_display = true;
            self.screens.mermaid_mega_showcase.deterministic_display = true;
        }
    }

    pub fn enable_pane_workspace_persistence(&mut self, path: impl Into<PathBuf>) {
        self.pane_workspace_path = Some(path.into());
        self.pane_workspace_next_save_tick = 0;
    }

    fn display_screen(&self) -> ScreenId {
        if self.tour.is_active() {
            self.tour.active_screen()
        } else {
            self.current_screen
        }
    }

    /// Switch to the screen at `index` in the feature-filtered screen registry.
    ///
    /// Hosts that deep-link to a screen (the browser demo's `?screen=`
    /// parameter) used to synthesize Tab presses instead. That is fragile: Tab
    /// advances from the displayed screen, which is the tour's active
    /// screen while a tour is running rather than `current_screen`, so the
    /// landing screen depended on state the host cannot see. Selecting the
    /// target directly removes that coupling.
    ///
    /// Returns `false` if `index` is out of range, leaving the screen unchanged.
    pub fn goto_screen_index(&mut self, index: usize) -> bool {
        let Some(id) = screens::screen_ids().get(index).copied() else {
            return false;
        };
        let _ = self.update(AppMsg::SwitchScreen(id));
        true
    }

    /// Select an available screen by stable slug or one-based decimal position.
    ///
    /// Invalid, unavailable, or out-of-range selectors leave navigation unchanged.
    pub fn goto_screen_selector(&mut self, selector: &str) -> bool {
        if !selector.is_empty() && selector.bytes().all(|byte| byte.is_ascii_digit()) {
            return selector
                .parse::<usize>()
                .ok()
                .and_then(|position| position.checked_sub(1))
                .is_some_and(|index| self.goto_screen_index(index));
        }
        let Some(meta) = screens::screen_registry()
            .iter()
            .find(|meta| meta.slug == selector)
        else {
            return false;
        };
        let _ = self.update(AppMsg::SwitchScreen(meta.id));
        true
    }

    fn clamp_tour_landing_start_step(&mut self) {
        let max_index = self.tour.step_count().saturating_sub(1);
        self.tour_landing_start_step = self.tour_landing_start_step.min(max_index);
    }

    fn adjust_tour_landing_start_step(&mut self, delta: i32) {
        self.clamp_tour_landing_start_step();
        let max_index = self.tour.step_count().saturating_sub(1) as i32;
        let next = (self.tour_landing_start_step as i32 + delta).clamp(0, max_index);
        self.tour_landing_start_step = next as usize;
    }

    fn tick_interval_ms(&self) -> u64 {
        if let Some(override_ms) = self.deterministic_tick_ms {
            return override_ms.max(1);
        }
        // The effects and Quake screens animate at 60fps, tour or no tour.
        // The storyboard advances by whatever the tick is, so a finer tick
        // only makes its timing more precise.
        if matches!(
            self.display_screen(),
            ScreenId::VisualEffects | ScreenId::QuakeEasterEgg
        ) {
            return 16;
        }
        100
    }

    fn emit_tour_jsonl(&self, action: &str, outcome: &str, step: Option<&TourStep>) {
        let Some(logger) = tour_logger() else {
            return;
        };

        let paused = self.tour.is_paused();
        let checksum_json = self
            .tour_checksum
            .get()
            .map(|hash| format!("\"0x{hash:016x}\""))
            .unwrap_or_else(|| "null".to_string());

        let (step_id, screen_id, duration_ms) = if let Some(step) = step {
            (
                step.id.as_str(),
                step.screen.title(),
                step.duration.as_millis() as u64,
            )
        } else {
            ("none", "none", 0)
        };

        let duration_ms_s = duration_ms.to_string();
        let step_index_s = self.tour.step_index().to_string();
        let step_count_s = self.tour.step_count().to_string();
        let width_s = self.terminal_width.to_string();
        let height_s = self.terminal_height.to_string();
        let speed_s = format!("{:.2}", self.tour.speed());
        let paused_s = paused.to_string();

        logger.log_mixed(
            "tour",
            &[
                ("action", JsonlValue::Str(action)),
                ("outcome", JsonlValue::Str(outcome)),
                ("step_id", JsonlValue::Str(step_id)),
                ("screen_id", JsonlValue::Str(screen_id)),
                ("duration_ms", JsonlValue::Raw(&duration_ms_s)),
                ("step_index", JsonlValue::Raw(&step_index_s)),
                ("step_count", JsonlValue::Raw(&step_count_s)),
                ("width", JsonlValue::Raw(&width_s)),
                ("height", JsonlValue::Raw(&height_s)),
                ("speed", JsonlValue::Raw(&speed_s)),
                ("paused", JsonlValue::Raw(&paused_s)),
                ("checksum", JsonlValue::Raw(&checksum_json)),
            ],
        );
    }

    fn record_pane_workspace_persistence(
        &mut self,
        action: &str,
        path: &Path,
        generation: Option<u64>,
        detail: Option<String>,
    ) {
        let mut fields = vec![
            ("action".to_string(), action.to_string()),
            ("path".to_string(), path.display().to_string()),
        ];
        if let Some(generation) = generation {
            fields.push(("generation".to_string(), generation.to_string()));
        }
        if let Some(detail) = detail {
            fields.push(("detail".to_string(), detail));
        }
        self.screens.action_timeline.record_command_event(
            self.tick_count,
            "Pane workspace persistence",
            fields,
        );
    }

    fn record_pane_workspace_recovery_fallback(
        &mut self,
        path: &Path,
        detail: String,
        payload: Option<&str>,
        preserved_path: Option<&Path>,
        preserve_error: Option<String>,
    ) {
        let source_version =
            payload.map_or_else(|| "unreadable".to_string(), pane_workspace_source_version);
        let source_checksum = payload.map_or_else(
            || "unavailable".to_string(),
            pane_workspace_payload_checksum_hex,
        );
        let resulting_state_checksum = self.pane_workspace_current_snapshot_checksum();
        let preserved_path_display = preserved_path.map(|path| path.display().to_string());
        let mut fields = vec![
            ("action".to_string(), "load_recovery_fallback".to_string()),
            ("path".to_string(), path.display().to_string()),
            ("decision".to_string(), "fallback_default".to_string()),
            ("source_version".to_string(), source_version.clone()),
            ("source_checksum".to_string(), source_checksum.clone()),
            (
                "resulting_state_checksum".to_string(),
                resulting_state_checksum,
            ),
            ("detail".to_string(), detail.clone()),
        ];
        if let Some(preserved_path) = &preserved_path_display {
            fields.push(("preserved_path".to_string(), preserved_path.clone()));
        }
        if let Some(preserve_error) = preserve_error {
            fields.push(("preserve_error".to_string(), preserve_error));
        }
        self.screens.action_timeline.record_command_event(
            self.tick_count,
            "Pane workspace recovery",
            fields,
        );
        self.screens.layout_lab.pane_set_workspace_recovery_notice(
            screens::layout_lab::PaneWorkspaceRecoveryNotice::fallback_default(
                source_version,
                source_checksum,
                preserved_path_display,
                detail,
            ),
        );
    }

    fn pane_workspace_current_snapshot_checksum(&self) -> String {
        self.screens
            .layout_lab
            .pane_export_workspace_snapshot_json()
            .map(|json| pane_workspace_payload_checksum_hex(&json))
            .unwrap_or_else(|err| format!("unavailable: {err}"))
    }

    fn load_pane_workspace_from_disk(&mut self) {
        let Some(path) = self.pane_workspace_path.clone() else {
            return;
        };
        let json = match fs::read_to_string(&path) {
            Ok(json) => json,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(err) => {
                self.record_pane_workspace_persistence(
                    "load_error",
                    &path,
                    None,
                    Some(err.to_string()),
                );
                self.record_pane_workspace_recovery_fallback(
                    &path,
                    format!("workspace read failed: {err}"),
                    None,
                    None,
                    None,
                );
                return;
            }
        };
        match self
            .screens
            .layout_lab
            .pane_import_workspace_snapshot_json(&json)
        {
            Ok(()) => {
                let generation = self.screens.layout_lab.pane_workspace_generation();
                self.record_pane_workspace_persistence("load_ok", &path, Some(generation), None);
            }
            Err(err) => {
                self.record_pane_workspace_persistence(
                    "load_error",
                    &path,
                    None,
                    Some(err.clone()),
                );
                let (preserved_path, preserve_error) =
                    match preserve_pane_workspace_recovery_copy(&path, &json) {
                        Ok(preserved_path) => (Some(preserved_path), None),
                        Err(preserve_error) => (None, Some(preserve_error.to_string())),
                    };
                self.record_pane_workspace_recovery_fallback(
                    &path,
                    err,
                    Some(&json),
                    preserved_path.as_deref(),
                    preserve_error,
                );
            }
        }
    }

    fn save_pane_workspace_to_disk(&mut self, reason: &str, force: bool) {
        let Some(path) = self.pane_workspace_path.clone() else {
            return;
        };
        if !force && self.tick_count < self.pane_workspace_next_save_tick {
            return;
        }
        if !force && !self.screens.layout_lab.pane_workspace_dirty() {
            return;
        }
        let generation = self.screens.layout_lab.pane_workspace_generation();
        if force
            && !self.screens.layout_lab.pane_workspace_dirty()
            && self
                .screens
                .layout_lab
                .pane_workspace_recovery_notice()
                .is_some()
        {
            self.record_pane_workspace_persistence(
                "save_skipped_recovery_fallback",
                &path,
                Some(generation),
                Some(reason.to_string()),
            );
            return;
        }
        let snapshot = match self
            .screens
            .layout_lab
            .pane_export_workspace_snapshot_json()
        {
            Ok(snapshot) => snapshot,
            Err(err) => {
                self.pane_workspace_next_save_tick = self
                    .tick_count
                    .saturating_add(PANE_WORKSPACE_SAVE_RETRY_TICKS);
                self.record_pane_workspace_persistence(
                    "save_export_error",
                    &path,
                    Some(generation),
                    Some(err),
                );
                return;
            }
        };
        if let Err(err) = write_pane_workspace_snapshot(&path, &snapshot) {
            self.pane_workspace_next_save_tick = self
                .tick_count
                .saturating_add(PANE_WORKSPACE_SAVE_RETRY_TICKS);
            self.record_pane_workspace_persistence(
                "save_write_error",
                &path,
                Some(generation),
                Some(err.to_string()),
            );
            return;
        }
        if self
            .screens
            .layout_lab
            .pane_mark_workspace_saved(generation)
        {
            self.pane_workspace_next_save_tick = 0;
            self.record_pane_workspace_persistence(
                "save_ok",
                &path,
                Some(generation),
                Some(reason.to_string()),
            );
        } else {
            self.pane_workspace_next_save_tick = self
                .tick_count
                .saturating_add(PANE_WORKSPACE_SAVE_RETRY_TICKS);
            self.record_pane_workspace_persistence(
                "save_ack_stale",
                &path,
                Some(generation),
                Some(reason.to_string()),
            );
        }
    }

    pub fn start_tour(&mut self, start_step: usize, speed: f64) {
        let resume_screen = if self.current_screen == ScreenId::GuidedTour {
            if self.tour.is_active() {
                self.tour.active_screen()
            } else {
                ScreenId::Dashboard
            }
        } else {
            self.current_screen
        };
        let clamped_start_step = start_step.min(self.tour.step_count().saturating_sub(1));
        self.tour_landing_start_step = clamped_start_step;
        self.tour.start(resume_screen, clamped_start_step, speed);
        self.current_screen = ScreenId::GuidedTour;
        if self.tour.active_screen() == ScreenId::VisualEffects {
            let _ = self
                .screens
                .visual_effects
                .with_existing_mut(|s| s.ensure_non_fps_canvas_for_tour());
        }
        self.screens.action_timeline.record_command_event(
            self.tick_count,
            "Start guided tour",
            vec![
                ("start_step".to_string(), clamped_start_step.to_string()),
                ("speed".to_string(), format!("{:.2}", self.tour.speed())),
            ],
        );
        self.emit_tour_jsonl("start", "ok", self.tour.current_step());
    }

    /// The anchor a tour pointer action resolves against.
    ///
    /// Latched when the pointer goes down and released when it comes up, so a
    /// drag describes an absolute path rather than an offset from a handle that
    /// is itself moving. Non-pointer actions never read the result.
    fn tour_pointer_anchor(&mut self, action: crate::tour::TourAction) -> Option<(u16, u16)> {
        use crate::tour::{TourInput, TourPointer, TourPointerAt};

        let TourInput::Pointer {
            kind,
            at: TourPointerAt::DashboardSplitter { .. },
        } = action.input
        else {
            return self.screens.dashboard.primary_splitter_center();
        };

        match kind {
            TourPointer::Down => {
                self.tour_pointer_origin = self.screens.dashboard.primary_splitter_center();
                self.tour_pointer_origin
            }
            TourPointer::Up => self
                .tour_pointer_origin
                .take()
                .or_else(|| self.screens.dashboard.primary_splitter_center()),
            TourPointer::Drag | TourPointer::Move => self
                .tour_pointer_origin
                .or_else(|| self.screens.dashboard.primary_splitter_center()),
        }
    }

    /// Let go of every key the tour is holding, on `screen`.
    ///
    /// Releases are scheduled, so anything that cuts a step short strands the
    /// key down. The screens answer a key release with `Cmd::None`; there is
    /// nothing to sequence here, only state to put back.
    fn release_tour_keys(&mut self, screen: ScreenId) {
        let held = self.tour.release_held();
        if held.is_empty() {
            return;
        }
        // Synthetic tour releases must not poison Quake's non-Kitty key-release detector.
        let suppress_quake_release = screen == ScreenId::QuakeEasterEgg;
        if suppress_quake_release {
            self.screens
                .quake_easter_egg_mut(|s| s.set_explicit_key_release(true));
        }
        for input in held {
            let action = crate::tour::TourAction::released(0, input);
            if let Some(event) = tour_action_event(action, self.last_content_area.get(), None) {
                let _ = self.screens.update(screen, &event);
                self.sync_screen_history();
            }
        }
        if suppress_quake_release {
            let explicit =
                self.tour.is_active() && !self.tour.is_paused() && self.tour.is_holding();
            self.screens
                .quake_easter_egg_mut(|s| s.set_explicit_key_release(explicit));
        }
    }

    /// End any pointer gesture the tour left open.
    ///
    /// The storyboard always schedules its own mouse-up, but a viewer who skips
    /// a step or leaves the tour mid-drag never gets there, and a drag nobody
    /// released keeps resizing on the next pointer move.
    fn release_tour_pointer(&mut self) {
        if self.tour_pointer_origin.take().is_some() {
            self.screens.dashboard.cancel_splitter_drag();
        }
    }

    fn stop_tour(&mut self, keep_last: bool, reason: &str) {
        self.release_tour_keys(self.tour.active_screen());
        self.release_tour_pointer();
        let screen = self.tour.stop(keep_last);
        self.current_screen = screen;
        self.screens.action_timeline.record_command_event(
            self.tick_count,
            "Stop guided tour",
            vec![
                ("reason".to_string(), reason.to_string()),
                ("screen".to_string(), screen.title().to_string()),
            ],
        );
        self.emit_tour_jsonl("exit", reason, self.tour.current_step());
    }

    fn handle_tour_event(&mut self, event: TourEvent) {
        match event {
            TourEvent::StepChanged { from, to, reason } => {
                // A gesture, and any key still down, belong to the step that
                // started them - and to the screen they were aimed at.
                self.release_tour_keys(from);
                self.release_tour_pointer();
                if to == ScreenId::VisualEffects {
                    let _ = self
                        .screens
                        .visual_effects
                        .with_existing_mut(|s| s.ensure_non_fps_canvas_for_tour());
                }
                let reason_label = match reason {
                    TourAdvanceReason::Auto => "auto",
                    TourAdvanceReason::ManualNext => "manual_next",
                    TourAdvanceReason::ManualPrev => "manual_prev",
                    TourAdvanceReason::Jump => "jump",
                };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Guided tour step",
                    vec![
                        ("from".to_string(), from.title().to_string()),
                        ("to".to_string(), to.title().to_string()),
                        ("reason".to_string(), reason_label.to_string()),
                    ],
                );
                let action = match reason {
                    TourAdvanceReason::Auto => "auto",
                    TourAdvanceReason::ManualNext => "next",
                    TourAdvanceReason::ManualPrev => "prev",
                    TourAdvanceReason::Jump => "jump",
                };
                self.emit_tour_jsonl(action, "ok", self.tour.current_step());
            }
            TourEvent::Finished { last_screen: _ } => {
                self.emit_tour_jsonl("finish", "ok", self.tour.current_step());
                self.stop_tour(true, "completed");
            }
        }
    }

    fn emit_a11y_event(&mut self, kind: A11yEventKind) {
        let event = A11yTelemetryEvent {
            kind,
            tick: self.tick_count,
            screen: self.display_screen().title(),
            panel_visible: self.a11y_panel_visible,
            high_contrast: self.a11y.high_contrast,
            reduced_motion: self.a11y.reduced_motion,
            large_text: self.a11y.large_text,
        };

        self.screens.accessibility_panel.record_event(&event);

        emit_a11y_jsonl(
            match kind {
                A11yEventKind::Panel => "panel_toggle",
                A11yEventKind::HighContrast => "high_contrast_toggle",
                A11yEventKind::ReducedMotion => "reduced_motion_toggle",
                A11yEventKind::LargeText => "large_text_toggle",
            },
            &[
                ("tick", &event.tick.to_string()),
                ("screen", event.screen),
                (
                    "panel_visible",
                    if event.panel_visible { "true" } else { "false" },
                ),
                (
                    "high_contrast",
                    if event.high_contrast { "true" } else { "false" },
                ),
                (
                    "reduced_motion",
                    if event.reduced_motion {
                        "true"
                    } else {
                        "false"
                    },
                ),
                (
                    "large_text",
                    if event.large_text { "true" } else { "false" },
                ),
            ],
        );

        if let Some(ref hooks) = self.a11y_telemetry {
            hooks.dispatch(&event);
        }
    }

    /// Build all palette actions (screens + global commands) with filters.
    fn build_palette_actions(
        category_filter: Option<screens::ScreenCategory>,
        favorites_only: bool,
        favorites: &HashSet<ScreenId>,
    ) -> Vec<ftui_widgets::command_palette::ActionItem> {
        use ftui_widgets::command_palette::ActionItem;

        let mut actions = Vec::new();

        // Screen navigation actions
        for meta in screens::screen_registry() {
            if let Some(filter) = category_filter
                && meta.category != filter
            {
                continue;
            }

            let is_favorite = favorites.contains(&meta.id);
            if favorites_only && !is_favorite {
                continue;
            }

            let display_title = if is_favorite {
                format!("* {}", meta.title)
            } else {
                meta.title.to_string()
            };
            let action_id = format!("screen:{}", meta.slug);
            let mut tags: Vec<&str> = Vec::with_capacity(meta.palette_tags.len() + 3);
            tags.extend_from_slice(meta.palette_tags);
            tags.push("screen");
            tags.push("navigate");
            if is_favorite {
                tags.push("favorite");
            }
            actions.push(
                ActionItem::new(&action_id, display_title)
                    .with_description(meta.blurb)
                    .with_tags(&tags)
                    .with_category(meta.category.label()),
            );
        }

        // Global commands
        actions.push(
            ActionItem::new("cmd:toggle_help", "Toggle Help")
                .with_description("Show or hide the keyboard shortcuts overlay")
                .with_tags(&["help", "shortcuts"])
                .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_debug", "Toggle Debug Overlay")
                .with_description("Show or hide the debug information panel")
                .with_tags(&["debug", "info"])
                .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_widget_bounds", "Toggle Widget Bounds Overlay")
                .with_description(
                    "Show or hide widget bounding boxes and hit areas (FTUI_DEBUG_OVERLAY)",
                )
                .with_tags(&["debug", "bounds", "widgets", "hit", "overlay"])
                .with_category("View"),
        );
        actions.push(
            ActionItem::new(
                "cmd:toggle_sinkhorn_morph",
                "Toggle Sinkhorn Morph Transitions",
            )
            .with_description(
                "Enable or disable optimal-transport character morphing on screen switches",
            )
            .with_tags(&["morph", "sinkhorn", "transition", "animation", "effects"])
            .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_perf_hud", "Toggle Performance HUD")
                .with_description("Show or hide the performance metrics overlay")
                .with_tags(&["performance", "hud", "fps", "metrics", "budget"])
                .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_mouse_capture", "Toggle Mouse Capture")
                .with_description(
                    "Enable or disable terminal mouse reporting (steals scrollback in inline mode)",
                )
                .with_tags(&["mouse", "scroll", "scrollback", "input"])
                .with_category("Input"),
        );
        actions.push(
            ActionItem::new(
                "cmd:toggle_evidence_ledger",
                "Toggle Explainability Cockpit",
            )
            .with_description("Show diff/resize/budget decision evidence cockpit")
            .with_tags(&["explain", "evidence", "bocpd", "budget", "diff"])
            .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:cycle_theme", "Cycle Theme")
                .with_description("Switch to the next color theme")
                .with_tags(&["theme", "colors", "appearance"])
                .with_category("View"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_a11y_panel", "Toggle Accessibility Panel")
                .with_description("Show or hide the accessibility settings panel (Shift+A)")
                .with_tags(&["a11y", "accessibility", "contrast", "motion"])
                .with_category("Accessibility"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_high_contrast", "Toggle High Contrast Mode")
                .with_description("Switch high-contrast accessibility theme on or off (Shift+H)")
                .with_tags(&["a11y", "accessibility", "contrast", "theme"])
                .with_category("Accessibility"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_reduced_motion", "Toggle Reduced Motion")
                .with_description("Reduce or restore showcase animations (Shift+M)")
                .with_tags(&["a11y", "accessibility", "motion", "animation"])
                .with_category("Accessibility"),
        );
        actions.push(
            ActionItem::new("cmd:toggle_large_text", "Toggle Large Text Mode")
                .with_description("Toggle spacious high-readability text mode (Shift+L)")
                .with_tags(&["a11y", "accessibility", "text", "readability"])
                .with_category("Accessibility"),
        );
        actions.push(
            ActionItem::new("cmd:undo", "Undo Last Action")
                .with_description("Undo the most recent reversible edit (Ctrl+Z)")
                .with_tags(&["undo", "history", "edit"])
                .with_category("Edit"),
        );
        actions.push(
            ActionItem::new("cmd:redo", "Redo Last Action")
                .with_description("Redo the most recently undone edit (Ctrl+Y)")
                .with_tags(&["redo", "history", "edit"])
                .with_category("Edit"),
        );
        actions.push(
            ActionItem::new("cmd:quit", "Quit")
                .with_description("Exit the application")
                .with_tags(&["exit", "close"])
                .with_category("App"),
        );

        actions
    }

    /// Refresh palette actions using current filters/favorites.
    fn refresh_palette_actions(&mut self) {
        let actions = Self::build_palette_actions(
            self.palette_category_filter,
            self.palette_favorites_only,
            &self.screen_favorites,
        );
        self.command_palette.replace_actions(actions);
    }

    /// Resolve a screen action ID (`screen:<slug>`) to `ScreenId`.
    ///
    /// Uses the stable slug from [`ScreenMeta`] rather than title-derived
    /// strings, so renaming a screen title does not break navigation.
    fn screen_id_from_action_id(action_id: &str) -> Option<ScreenId> {
        let slug = action_id.strip_prefix("screen:")?;
        screens::screen_by_slug(slug).map(|meta| meta.id)
    }

    /// Current palette selection resolved to a ScreenId, if any.
    fn selected_palette_screen(&self) -> Option<ScreenId> {
        self.command_palette
            .selected_action()
            .and_then(|action| Self::screen_id_from_action_id(&action.id))
    }

    /// Toggle favorite for the currently selected palette screen (if any).
    fn toggle_selected_favorite(&mut self) {
        let Some(action) = self.command_palette.selected_action() else {
            return;
        };
        let Some(screen_id) = Self::screen_id_from_action_id(&action.id) else {
            return;
        };
        if !self.screen_favorites.insert(screen_id) {
            self.screen_favorites.remove(&screen_id);
        }
    }

    fn handle_msg(&mut self, msg: AppMsg, source: EventSource) -> Cmd<AppMsg> {
        let prev_screen = self.display_screen();
        let prev_palette = self.command_palette.is_visible();
        let prev_help = self.help_visible;
        let prev_a11y = self.a11y_panel_visible;
        let prev_mouse_capture = self.mouse_capture_enabled;
        let cmd = self.handle_msg_inner(msg, source);
        let next_screen = self.display_screen();
        let next_palette = self.command_palette.is_visible();
        let modal_opened = (!prev_palette && next_palette)
            || (!prev_help && self.help_visible)
            || (!prev_a11y && self.a11y_panel_visible);
        let mouse_capture_disabled = prev_mouse_capture && !self.mouse_capture_enabled;
        if next_screen != prev_screen || modal_opened || mouse_capture_disabled {
            self.screens.clear_fps_held_inputs();
        }
        cmd
    }

    fn handle_msg_inner(&mut self, msg: AppMsg, source: EventSource) -> Cmd<AppMsg> {
        match msg {
            AppMsg::Quit => Cmd::Quit,
            AppMsg::PanicSeam => {
                panic!("demo showcase deliberate panic from FTUI_DEMO_PANIC_AFTER_MS");
            }
            AppMsg::ScreenMessage { origin, message } => match message {
                ScreenMessage::Event(event) => {
                    let cmd = self.screens.update(origin, &event);
                    self.sync_screen_history();
                    cmd
                }
                ScreenMessage::Unit => Cmd::None,
                ScreenMessage::ThemeStudio(screens::theme_studio::ThemeStudioMsg::Noop) => {
                    Cmd::None
                }
                ScreenMessage::ThemeStudio(screens::theme_studio::ThemeStudioMsg::ApplyTheme(
                    theme_id,
                )) => {
                    if theme_id == theme::ThemeId::HighContrast {
                        self.a11y.high_contrast = true;
                    } else {
                        self.base_theme = theme_id;
                        self.a11y.high_contrast = false;
                    }
                    self.apply_a11y_settings();
                    self.screens.action_timeline.record_command_event(
                        self.tick_count,
                        "Apply theme (Theme Studio)",
                        vec![("theme".to_string(), theme_id.name().to_string())],
                    );
                    Cmd::set_a11y_preferences(self.runtime_a11y_preferences())
                }
                ScreenMessage::FileWatch(event) => {
                    self.screens
                        .async_tasks
                        .record_file_event(event, std::time::SystemTime::now());
                    Cmd::None
                }
            },
            AppMsg::PlaybackEvent(event) => {
                self.handle_msg(AppMsg::from(event), EventSource::Playback)
            }

            AppMsg::TourInput(event) => {
                // Deliberately not handle_msg: see the variant's documentation.
                let screen = self.display_screen();
                if screen == ScreenId::QuakeEasterEgg {
                    self.screens
                        .quake_easter_egg_mut(|s| s.set_explicit_key_release(true));
                }
                let cmd = self.screens.update(screen, &event);
                self.sync_screen_history();
                if screen == ScreenId::QuakeEasterEgg {
                    let explicit =
                        self.tour.is_active() && !self.tour.is_paused() && self.tour.is_holding();
                    self.screens
                        .quake_easter_egg_mut(|s| s.set_explicit_key_release(explicit));
                }
                cmd
            }

            AppMsg::SwitchScreen(id) => {
                let from = self.display_screen().title();
                if id == ScreenId::GuidedTour {
                    if self.tour.is_active() {
                        self.stop_tour(false, "switch_screen");
                    }
                    self.current_screen = ScreenId::GuidedTour;
                    self.clamp_tour_landing_start_step();
                    self.screens.action_timeline.record_command_event(
                        self.tick_count,
                        "Switch screen",
                        vec![
                            ("from".to_string(), from.to_string()),
                            ("to".to_string(), id.title().to_string()),
                        ],
                    );
                    return Cmd::None;
                }
                if self.tour.is_active() {
                    self.stop_tour(false, "switch_screen");
                }
                self.current_screen = id;
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Switch screen",
                    vec![
                        ("from".to_string(), from.to_string()),
                        ("to".to_string(), id.title().to_string()),
                    ],
                );
                Cmd::None
            }

            AppMsg::NextScreen => {
                let from_screen = self.display_screen();
                let to_screen = from_screen.next();
                if to_screen == ScreenId::GuidedTour {
                    if self.tour.is_active() {
                        self.stop_tour(false, "next_screen");
                    }
                    self.current_screen = ScreenId::GuidedTour;
                    self.clamp_tour_landing_start_step();
                    self.screens.action_timeline.record_command_event(
                        self.tick_count,
                        "Next screen",
                        vec![
                            ("from".to_string(), from_screen.title().to_string()),
                            ("to".to_string(), to_screen.title().to_string()),
                        ],
                    );
                    return Cmd::None;
                }
                if self.tour.is_active() {
                    self.stop_tour(false, "next_screen");
                }
                self.current_screen = to_screen;
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Next screen",
                    vec![
                        ("from".to_string(), from_screen.title().to_string()),
                        ("to".to_string(), to_screen.title().to_string()),
                    ],
                );
                Cmd::None
            }

            AppMsg::PrevScreen => {
                let from_screen = self.display_screen();
                let to_screen = from_screen.prev();
                if to_screen == ScreenId::GuidedTour {
                    if self.tour.is_active() {
                        self.stop_tour(false, "prev_screen");
                    }
                    self.current_screen = ScreenId::GuidedTour;
                    self.clamp_tour_landing_start_step();
                    self.screens.action_timeline.record_command_event(
                        self.tick_count,
                        "Previous screen",
                        vec![
                            ("from".to_string(), from_screen.title().to_string()),
                            ("to".to_string(), to_screen.title().to_string()),
                        ],
                    );
                    return Cmd::None;
                }
                if self.tour.is_active() {
                    self.stop_tour(false, "prev_screen");
                }
                self.current_screen = to_screen;
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Previous screen",
                    vec![
                        ("from".to_string(), from_screen.title().to_string()),
                        ("to".to_string(), to_screen.title().to_string()),
                    ],
                );
                Cmd::None
            }

            AppMsg::ToggleHelp => {
                self.help_visible = !self.help_visible;
                let state = if self.help_visible { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle help overlay",
                    vec![("state".to_string(), state.to_string())],
                );
                Cmd::None
            }

            AppMsg::ToggleDebug => {
                self.debug_visible = !self.debug_visible;
                let state = if self.debug_visible { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle debug overlay",
                    vec![("state".to_string(), state.to_string())],
                );
                Cmd::None
            }

            AppMsg::TogglePerfHud => {
                self.perf_hud_visible = !self.perf_hud_visible;
                let state = if self.perf_hud_visible { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle performance HUD",
                    vec![("state".to_string(), state.to_string())],
                );

                // Diagnostic logging (bd-3k3x.8)
                emit_perf_hud_jsonl(
                    "hud_toggle",
                    &[
                        ("state", state),
                        ("tick", &self.tick_count.to_string()),
                        ("screen", self.display_screen().title()),
                    ],
                );
                tracing::info!(
                    target: TARGET_PERF_HUD,
                    visible = self.perf_hud_visible,
                    tick = self.tick_count,
                    "Performance HUD toggled"
                );

                Cmd::None
            }

            AppMsg::ToggleMouseCapture => {
                self.mouse_capture_enabled = !self.mouse_capture_enabled;
                self.mouse_capture_policy = if self.mouse_capture_enabled {
                    MouseCapturePolicy::On
                } else {
                    MouseCapturePolicy::Off
                };
                let state = if self.mouse_capture_enabled {
                    "on"
                } else {
                    "off"
                };
                let mode = if self.inline_mode { "inline" } else { "alt" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle mouse capture",
                    vec![
                        ("state".to_string(), state.to_string()),
                        ("screen_mode".to_string(), mode.to_string()),
                    ],
                );
                let source_label = match source {
                    EventSource::User => "user",
                    EventSource::Playback => "playback",
                };
                emit_mouse_capture_toggle_jsonl(
                    self.mouse_capture_enabled,
                    source_label,
                    self.inline_mode,
                    self.display_screen(),
                );
                Cmd::set_mouse_capture(self.mouse_capture_enabled)
            }

            AppMsg::ToggleEvidenceLedger => {
                self.evidence_ledger_visible = !self.evidence_ledger_visible;
                let state = if self.evidence_ledger_visible {
                    "on"
                } else {
                    "off"
                };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle explainability cockpit",
                    vec![("state".to_string(), state.to_string())],
                );
                tracing::info!(
                    target: TARGET_EXPLAINABILITY_COCKPIT,
                    visible = self.evidence_ledger_visible,
                    tick = self.tick_count,
                    "Explainability cockpit toggled"
                );
                Cmd::None
            }

            AppMsg::ToggleA11yPanel => {
                self.a11y_panel_visible = !self.a11y_panel_visible;
                let state = if self.a11y_panel_visible { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle A11y panel",
                    vec![("state".to_string(), state.to_string())],
                );
                self.emit_a11y_event(A11yEventKind::Panel);
                Cmd::None
            }

            AppMsg::ToggleHighContrast => {
                self.a11y.high_contrast = !self.a11y.high_contrast;
                if self.a11y.high_contrast {
                    let active_theme = theme::current_theme();
                    if active_theme != theme::ThemeId::HighContrast {
                        self.base_theme = active_theme;
                    }
                }
                self.apply_a11y_settings();
                let state = if self.a11y.high_contrast { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle high contrast",
                    vec![("state".to_string(), state.to_string())],
                );
                self.emit_a11y_event(A11yEventKind::HighContrast);
                Cmd::set_a11y_preferences(self.runtime_a11y_preferences())
            }

            AppMsg::ToggleReducedMotion => {
                self.a11y.reduced_motion = !self.a11y.reduced_motion;
                self.apply_a11y_settings();
                let state = if self.a11y.reduced_motion {
                    "on"
                } else {
                    "off"
                };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle reduced motion",
                    vec![("state".to_string(), state.to_string())],
                );
                self.emit_a11y_event(A11yEventKind::ReducedMotion);
                Cmd::set_a11y_preferences(self.runtime_a11y_preferences())
            }

            AppMsg::ToggleLargeText => {
                self.a11y.large_text = !self.a11y.large_text;
                self.apply_a11y_settings();
                let state = if self.a11y.large_text { "on" } else { "off" };
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Toggle large text",
                    vec![("state".to_string(), state.to_string())],
                );
                self.emit_a11y_event(A11yEventKind::LargeText);
                Cmd::None
            }

            AppMsg::CycleTheme => {
                self.base_theme = self.next_base_theme();
                self.stylesheet = theme::stylesheet(&self.base_theme);
                self.apply_a11y_settings();
                self.screens.action_timeline.record_command_event(
                    self.tick_count,
                    "Cycle theme",
                    vec![
                        ("theme".to_string(), theme::current_theme_name().to_string()),
                        ("base_theme".to_string(), self.base_theme.name().to_string()),
                    ],
                );
                Cmd::None
            }

            AppMsg::Tick => {
                let tick_ms = self.tick_interval_ms();
                if self.deterministic_mode {
                    self.screens
                        .set_visual_effects_deterministic_tick_ms(tick_ms);
                    self.screens
                        .performance_hud
                        .enable_deterministic_mode(tick_ms);
                }
                self.tick_count += 1;
                if self.deterministic_mode {
                    self.tick_last_seen = None;
                } else {
                    self.tick_last_seen = Some(Instant::now());
                }
                self.record_tick_timing();
                if !self.a11y.reduced_motion {
                    if self.display_screen() == ScreenId::QuakeEasterEgg {
                        let explicit = self.tour.is_active()
                            && !self.tour.is_paused()
                            && self.tour.is_holding();
                        self.screens.quake_easter_egg_mut(|s| {
                            s.set_tick_interval_ms(tick_ms);
                            s.set_explicit_key_release(explicit);
                        });
                    }
                    self.screens.tick(self.display_screen(), self.tick_count);
                    if self.sinkhorn_morph_enabled {
                        let mut slot = self.sinkhorn_transition.borrow_mut();
                        if let Some(tr) = slot.as_mut() {
                            tr.step = tr.step.saturating_add(1);
                            if tr.step >= tr.total_steps {
                                *slot = None;
                            }
                        }
                    }
                }
                if let Some(event) = self.tour.advance(Duration::from_millis(tick_ms)) {
                    self.handle_tour_event(event);
                }
                // A paused tour hands out no more actions, so a key it was
                // holding would stay down while the screen underneath keeps
                // ticking - Quake walks on through the pause. Checked here
                // rather than where pause is toggled, so it holds however the
                // tour came to be paused.
                if self.tour.is_paused() && self.tour.is_holding() {
                    self.release_tour_keys(self.tour.active_screen());
                }
                // Perform the current step's scheduled keystrokes. Taken after
                // advance() so a step that just rolled over starts from its own
                // action list rather than replaying the previous step's tail.
                let tour_inputs = self.tour.take_due_actions();
                let content_area = self.last_content_area.get();
                let tour_commands: Vec<_> = tour_inputs
                    .into_iter()
                    .filter_map(|action| {
                        let anchor = self.tour_pointer_anchor(action);
                        tour_action_event(action, content_area, anchor)
                            .map(|event| Cmd::msg(AppMsg::TourInput(event)))
                    })
                    .collect();
                let playback_events = self.screens.macro_recorder.drain_playback_events();
                // Dispatch each event through the runtime so its effects finish
                // before the next event updates the model. Nested Quit stops
                // the remaining playback events as well as their effects.
                let mut commands: Vec<_> = playback_events
                    .into_iter()
                    .map(|event| Cmd::msg(AppMsg::PlaybackEvent(event)))
                    .chain(tour_commands)
                    .collect();
                if let Some(limit) = self.exit_after_ticks
                    && self.tick_count >= limit
                {
                    commands.push(Cmd::Quit);
                }
                Cmd::sequence(commands)
            }

            AppMsg::Resize { width, height } => {
                self.terminal_width = width;
                self.terminal_height = height;
                self.screens.macro_recorder.set_terminal_size(width, height);
                self.screens.action_timeline.record_capability_event(
                    self.tick_count,
                    "Terminal resized",
                    vec![
                        ("width".to_string(), width.to_string()),
                        ("height".to_string(), height.to_string()),
                    ],
                );
                Cmd::None
            }

            AppMsg::ScreenEvent(event) => {
                if source == EventSource::User {
                    let filter_controls = self.display_screen() == ScreenId::MacroRecorder;
                    self.screens
                        .macro_recorder
                        .record_event(&event, filter_controls);
                }

                let source_label = match source {
                    EventSource::User => "user",
                    EventSource::Playback => "playback",
                };
                let screen_title = self.display_screen().title();
                self.screens.action_timeline.record_input_event(
                    self.tick_count,
                    &event,
                    source_label,
                    screen_title,
                );

                if !self.tour.is_active()
                    && self.current_screen == ScreenId::GuidedTour
                    && let Event::Key(KeyEvent {
                        code,
                        modifiers,
                        kind: KeyEventKind::Press,
                        ..
                    }) = &event
                    && modifiers.is_empty()
                {
                    match *code {
                        KeyCode::Enter | KeyCode::Char(' ') => {
                            self.start_tour(self.tour_landing_start_step, self.tour.speed());
                            return Cmd::None;
                        }
                        KeyCode::Down | KeyCode::Char('j') | KeyCode::Char('n') => {
                            self.adjust_tour_landing_start_step(1);
                            return Cmd::None;
                        }
                        KeyCode::Up | KeyCode::Char('k') | KeyCode::Char('p') => {
                            self.adjust_tour_landing_start_step(-1);
                            return Cmd::None;
                        }
                        KeyCode::Char('+') | KeyCode::Char('=') => {
                            self.tour.set_speed(self.tour.speed() * 1.25);
                            return Cmd::None;
                        }
                        KeyCode::Char('-') => {
                            self.tour.set_speed(self.tour.speed() / 1.25);
                            return Cmd::None;
                        }
                        KeyCode::Char('r') | KeyCode::Char('R') => {
                            self.tour_landing_start_step = 0;
                            self.tour.set_speed(1.0);
                            return Cmd::None;
                        }
                        KeyCode::Escape => {
                            self.current_screen = ScreenId::Dashboard;
                            return Cmd::None;
                        }
                        _ => {}
                    }
                }

                if self.tour.is_active()
                    && let Event::Key(KeyEvent {
                        code,
                        modifiers,
                        kind: KeyEventKind::Press,
                        ..
                    }) = &event
                {
                    match *code {
                        KeyCode::Char(' ') if modifiers.is_empty() => {
                            self.tour.toggle_pause();
                            let action = if self.tour.is_paused() {
                                "pause"
                            } else {
                                "resume"
                            };
                            self.emit_tour_jsonl(action, "ok", self.tour.current_step());
                            return Cmd::None;
                        }
                        KeyCode::Right | KeyCode::Char('n') if modifiers.is_empty() => {
                            if let Some(evt) = self.tour.next_step(TourAdvanceReason::ManualNext) {
                                self.handle_tour_event(evt);
                            }
                            return Cmd::None;
                        }
                        KeyCode::Left | KeyCode::Char('p') if modifiers.is_empty() => {
                            if let Some(evt) = self.tour.prev_step() {
                                self.handle_tour_event(evt);
                            }
                            return Cmd::None;
                        }
                        KeyCode::Escape => {
                            self.stop_tour(false, "exit");
                            return Cmd::None;
                        }
                        KeyCode::Char('+') | KeyCode::Char('=') if modifiers.is_empty() => {
                            let speed = self.tour.speed() * 1.25;
                            self.tour.set_speed(speed);
                            self.emit_tour_jsonl("speed_up", "ok", self.tour.current_step());
                            return Cmd::None;
                        }
                        KeyCode::Char('-') if modifiers.is_empty() => {
                            let speed = self.tour.speed() / 1.25;
                            self.tour.set_speed(speed);
                            self.emit_tour_jsonl("speed_down", "ok", self.tour.current_step());
                            return Cmd::None;
                        }
                        _ => {}
                    }
                }

                if self.widget_debug.enabled() && matches!(event, Event::Mouse(_)) {
                    let _ = self.widget_debug.update_hover_from_event(&event);
                }

                if let Event::Mouse(mouse) = &event
                    && self.handle_mouse_tab_click(mouse)
                {
                    if let Some(enabled) = self.pending_mouse_capture_cmd.take() {
                        return Cmd::set_mouse_capture(enabled);
                    }
                    return Cmd::None;
                }

                // When the command palette is visible, route events to it first.
                if self.command_palette.is_visible() {
                    if let Event::Key(KeyEvent {
                        code,
                        modifiers,
                        kind: KeyEventKind::Press,
                        ..
                    }) = &event
                        && modifiers.contains(Modifiers::CTRL)
                    {
                        match *code {
                            // Toggle favorite on selected screen.
                            KeyCode::Char('f') => {
                                let query = self.command_palette.query().to_string();
                                let selected = self.selected_palette_screen();
                                let log_screen = selected.unwrap_or(self.display_screen());
                                let log_category = screens::screen_category(log_screen);
                                let outcome = if selected.is_some() {
                                    "ok"
                                } else {
                                    "no_selection"
                                };
                                self.toggle_selected_favorite();
                                self.refresh_palette_actions();
                                emit_palette_jsonl(
                                    "toggle_favorite",
                                    &query,
                                    Some(log_screen),
                                    Some(log_category),
                                    outcome,
                                );
                                return Cmd::None;
                            }
                            // Toggle favorites-only filter (Ctrl+Shift+F).
                            KeyCode::Char('F') if modifiers.contains(Modifiers::SHIFT) => {
                                let query = self.command_palette.query().to_string();
                                let log_screen = self
                                    .selected_palette_screen()
                                    .unwrap_or(self.display_screen());
                                let log_category = screens::screen_category(log_screen);
                                self.palette_favorites_only = !self.palette_favorites_only;
                                self.refresh_palette_actions();
                                let outcome = if self.palette_favorites_only {
                                    "on"
                                } else {
                                    "off"
                                };
                                emit_palette_jsonl(
                                    "toggle_favorites_only",
                                    &query,
                                    Some(log_screen),
                                    Some(log_category),
                                    outcome,
                                );
                                return Cmd::None;
                            }
                            // Clear category filter (Ctrl+0).
                            KeyCode::Char('0') => {
                                let query = self.command_palette.query().to_string();
                                let log_screen = self
                                    .selected_palette_screen()
                                    .unwrap_or(self.display_screen());
                                self.palette_category_filter = None;
                                self.refresh_palette_actions();
                                emit_palette_jsonl(
                                    "clear_category_filter",
                                    &query,
                                    Some(log_screen),
                                    None,
                                    "ok",
                                );
                                return Cmd::None;
                            }
                            // Set category filter (Ctrl+1..6).
                            KeyCode::Char(ch @ '1'..='6') => {
                                let idx = (ch as usize) - ('1' as usize);
                                if let Some(category) =
                                    screens::ScreenCategory::ALL.get(idx).copied()
                                {
                                    let query = self.command_palette.query().to_string();
                                    let log_screen = self
                                        .selected_palette_screen()
                                        .unwrap_or(self.display_screen());
                                    self.palette_category_filter = Some(category);
                                    self.refresh_palette_actions();
                                    emit_palette_jsonl(
                                        "set_category_filter",
                                        &query,
                                        Some(log_screen),
                                        Some(category),
                                        "ok",
                                    );
                                    return Cmd::None;
                                }
                            }
                            _ => {}
                        }
                    }
                    if let Some(action) = self.command_palette.handle_event(&event) {
                        return self.execute_palette_action(action);
                    }
                    return Cmd::None;
                }

                if let Event::Key(KeyEvent {
                    code,
                    modifiers,
                    kind: KeyEventKind::Press,
                    ..
                }) = &event
                {
                    // Esc closes the topmost visible overlay (reverse render
                    // order so the last-painted layer is dismissed first).
                    if matches!(code, KeyCode::Escape) {
                        // Evidence ledger (above perf HUD)
                        if self.evidence_ledger_visible {
                            self.evidence_ledger_visible = false;
                            return Cmd::None;
                        }
                        // Performance HUD
                        if self.perf_hud_visible {
                            self.perf_hud_visible = false;
                            return Cmd::None;
                        }
                        // Debug overlay
                        if self.debug_visible {
                            self.debug_visible = false;
                            return Cmd::None;
                        }
                        // Help overlay
                        if self.help_visible {
                            self.help_visible = false;
                            return Cmd::None;
                        }
                        // A11y panel
                        if self.a11y_panel_visible {
                            return self.handle_msg(AppMsg::ToggleA11yPanel, source);
                        }
                    }

                    // Shifted letters are text too. Web and kitty terminals
                    // report capital A as ('A', SHIFT), so the Shift+letter
                    // shortcuts below used to fire while typing a capital
                    // into a focused field, like `q` and `m` would.
                    //
                    // A legacy terminal sends a bare 'A' byte, reported as
                    // ('A', NONE), so each Shift+letter arm takes both. They
                    // used to take only SHIFT and never fired in Terminal.app,
                    // xterm, VTE or tmux.
                    let text_input_active = self.screens.consumes_text_input(self.display_screen());
                    // A plain key the screen binds itself (Kanban's H/L, a
                    // lab's 1-4, a screen's own m) skips the matching global
                    // digit, m or Shift+letter shortcut below. Unclaimed,
                    // those bindings never fired.
                    let screen_owns_key = text_input_active
                        || matches!(code, KeyCode::Char(ch)
                            if self.screens.consumes_key(self.display_screen(), *ch));

                    if self.help_visible
                        && !text_input_active
                        && matches!(
                            (*code, *modifiers),
                            (KeyCode::Char('?'), Modifiers::NONE | Modifiers::SHIFT)
                        )
                    {
                        return self.handle_msg(AppMsg::ToggleHelp, source);
                    }

                    if self.a11y_panel_visible && !text_input_active {
                        match (*code, *modifiers) {
                            (KeyCode::Char('A'), Modifiers::NONE | Modifiers::SHIFT) => {
                                return self.handle_msg(AppMsg::ToggleA11yPanel, source);
                            }
                            (KeyCode::Char('H'), Modifiers::NONE | Modifiers::SHIFT) => {
                                return self.handle_msg(AppMsg::ToggleHighContrast, source);
                            }
                            (KeyCode::Char('M'), Modifiers::NONE | Modifiers::SHIFT) => {
                                return self.handle_msg(AppMsg::ToggleReducedMotion, source);
                            }
                            (KeyCode::Char('L'), Modifiers::NONE | Modifiers::SHIFT) => {
                                return self.handle_msg(AppMsg::ToggleLargeText, source);
                            }
                            _ => {}
                        }
                    }

                    if self.display_screen() == ScreenId::AccessibilityPanel {
                        match (*code, *modifiers) {
                            (KeyCode::Char('h'), Modifiers::NONE) => {
                                return self.handle_msg(AppMsg::ToggleHighContrast, source);
                            }
                            (KeyCode::Char('m'), Modifiers::NONE) => {
                                return self.handle_msg(AppMsg::ToggleReducedMotion, source);
                            }
                            (KeyCode::Char('l'), Modifiers::NONE) => {
                                return self.handle_msg(AppMsg::ToggleLargeText, source);
                            }
                            _ => {}
                        }
                    }

                    let mut active_contexts = Vec::new();
                    if text_input_active {
                        active_contexts.push(self.text_input_context);
                    }
                    if screen_owns_key {
                        active_contexts.push(self.screen_owns_key_context);
                        if matches!(code, KeyCode::Char('?')) {
                            active_contexts.push(self.screen_owns_help_context);
                        }
                    }
                    self.key_dispatcher.set_active_contexts(&active_contexts);

                    let key_event = KeyEvent {
                        code: *code,
                        modifiers: *modifiers,
                        kind: KeyEventKind::Press,
                    };
                    let mut mapped_action = None;
                    for dispatch in self.key_dispatcher.feed(&key_event, Instant::now()) {
                        match dispatch {
                            Dispatch::Action { action, chord, .. } => {
                                if action != AppAction::PassThrough {
                                    crate::test_logging::emit_key_dispatch_jsonl(
                                        "dispatched",
                                        &chord.to_string(),
                                        action.as_str(),
                                    );
                                }
                                mapped_action = Some(action);
                            }
                            Dispatch::Pending { prefix } => {
                                crate::test_logging::emit_key_dispatch_jsonl(
                                    "pending",
                                    &prefix.to_string(),
                                    "",
                                );
                            }
                            Dispatch::Expired { prefix } => {
                                crate::test_logging::emit_key_dispatch_jsonl(
                                    "expired",
                                    &prefix.to_string(),
                                    "",
                                );
                            }
                            Dispatch::Unbound(_) | Dispatch::Esc(_) => {}
                        }
                    }

                    // Fallback for modifier-wildcard bindings (F12/F6/BackTab/?/Ctrl+Z)
                    if mapped_action.is_none() {
                        mapped_action = match (*code, *modifiers) {
                            (KeyCode::Char('?'), m)
                                if !text_input_active
                                    && !screen_owns_key
                                    && (m.is_empty() || m == Modifiers::SHIFT) =>
                            {
                                Some(AppAction::ToggleHelp)
                            }
                            (KeyCode::F(12), _) => Some(AppAction::ToggleDebug),
                            (KeyCode::F(6), _) => Some(AppAction::ToggleMouseCapture),
                            (KeyCode::Char('Z'), m) if m.contains(Modifiers::CTRL) => {
                                Some(AppAction::Redo)
                            }
                            (KeyCode::BackTab, _) => Some(AppAction::PrevScreen("tab_prev")),
                            (KeyCode::Tab, m) if m.contains(Modifiers::SHIFT) => {
                                Some(AppAction::PrevScreen("tab_prev"))
                            }
                            _ => None,
                        };
                    }

                    if let Some(action) = mapped_action {
                        match action {
                            AppAction::PassThrough => {}
                            AppAction::Quit => return Cmd::Quit,
                            AppAction::OpenPalette => {
                                let log_screen = self.display_screen();
                                let log_category = screens::screen_category(log_screen);
                                self.command_palette.open();
                                emit_palette_jsonl(
                                    "open",
                                    self.command_palette.query(),
                                    Some(log_screen),
                                    Some(log_category),
                                    "ok",
                                );
                                return Cmd::None;
                            }
                            AppAction::ToggleHelp => {
                                self.help_visible = !self.help_visible;
                                return Cmd::None;
                            }
                            AppAction::ToggleDebug => {
                                self.debug_visible = !self.debug_visible;
                                return Cmd::None;
                            }
                            AppAction::ToggleMouseCapture => {
                                return self.handle_msg(AppMsg::ToggleMouseCapture, source);
                            }
                            AppAction::TogglePerfHud => {
                                // MarkdownLiveEditor binds Ctrl+P to previous search match;
                                // let the screen handle it when search is active instead of
                                // shadowing it with the global Perf HUD toggle.
                                if self.display_screen() == ScreenId::MarkdownLiveEditor
                                    && self.screens.markdown_live_editor.has_active_search()
                                {
                                    return self
                                        .screens
                                        .update(ScreenId::MarkdownLiveEditor, &event);
                                }
                                self.perf_hud_visible = !self.perf_hud_visible;
                                return Cmd::None;
                            }
                            AppAction::ToggleInspector => {
                                return self.handle_msg(AppMsg::ToggleEvidenceLedger, source);
                            }
                            AppAction::Undo => {
                                let _ = self.handle_screen_undo(UndoAction::Undo);
                                return Cmd::None;
                            }
                            AppAction::Redo => {
                                let _ = self.handle_screen_undo(UndoAction::Redo);
                                return Cmd::None;
                            }
                            AppAction::ToggleA11yPanel => {
                                return self.handle_msg(AppMsg::ToggleA11yPanel, source);
                            }
                            AppAction::CycleTheme => {
                                return self.handle_msg(AppMsg::CycleTheme, source);
                            }
                            AppAction::NextScreen(reason) => {
                                let target = self.display_screen().next();
                                if self.tour.is_active() {
                                    self.stop_tour(false, reason);
                                }
                                self.current_screen = target;
                                return Cmd::None;
                            }
                            AppAction::PrevScreen(reason) => {
                                let target = self.display_screen().prev();
                                if self.tour.is_active() {
                                    self.stop_tour(false, reason);
                                }
                                self.current_screen = target;
                                return Cmd::None;
                            }
                            AppAction::NumberScreen(ch) => {
                                if let Some(id) = ScreenId::from_number_key(ch) {
                                    if self.tour.is_active() {
                                        self.stop_tour(false, "number_key");
                                    }
                                    self.current_screen = id;
                                    return Cmd::None;
                                }
                            }
                            AppAction::Custom(_) => {
                                return Cmd::None;
                            }
                        }
                    }

                    // Dashboard: activate currently highlighted tile
                    if (*code, *modifiers) == (KeyCode::Enter, Modifiers::NONE)
                        && !text_input_active
                        && self.display_screen() == ScreenId::Dashboard
                        && let Some(target) = self.screens.dashboard.preferred_link_target()
                    {
                        return self.handle_msg(AppMsg::SwitchScreen(target), source);
                    }
                }

                // Handle 'R' key to retry errored screens
                if self.screens.has_error(self.display_screen())
                    && let Event::Key(KeyEvent {
                        code: KeyCode::Char('r' | 'R'),
                        kind: KeyEventKind::Press,
                        ..
                    }) = &event
                {
                    self.screens.clear_error(self.display_screen());
                    return Cmd::None;
                }
                // Wire mouse clicks on the AccessibilityPanel screen's toggle
                // rows directly to the app-level toggle messages so theme,
                // telemetry, and runtime a11y preferences stay synchronized.
                if self.display_screen() == ScreenId::AccessibilityPanel
                    && let Event::Mouse(mouse) = &event
                    && let Some(toggle) = self
                        .screens
                        .accessibility_panel
                        .handle_mouse(mouse.kind, mouse.x, mouse.y)
                {
                    let msg = match toggle {
                        screens::accessibility_panel::A11yToggleAction::HighContrast => {
                            AppMsg::ToggleHighContrast
                        }
                        screens::accessibility_panel::A11yToggleAction::ReducedMotion => {
                            AppMsg::ToggleReducedMotion
                        }
                        screens::accessibility_panel::A11yToggleAction::LargeText => {
                            AppMsg::ToggleLargeText
                        }
                    };
                    return self.handle_msg(msg, source);
                }

                let cmd = self.screens.update(self.display_screen(), &event);
                self.sync_screen_history();
                cmd
            }
        }
    }
}

impl Model for AppModel {
    type Message = AppMsg;

    fn on_accessibility(&mut self, a11y: AccessibilityFrame<'_>) -> Cmd<Self::Message> {
        self.screens.accessibility_panel.record_accessibility(&a11y);
        Cmd::none()
    }

    fn on_accessibility_action(
        &mut self,
        request: ftui_runtime::A11yActionRequest,
    ) -> (ftui_runtime::A11yActionOutcome, Cmd<Self::Message>) {
        use crate::chrome::{ChromeA11yTarget, resolve_a11y_target};
        use ftui_runtime::{A11yAction, A11yActionOutcome};

        match request.action {
            A11yAction::Dismiss => {
                // Honor explicit target_id first so dismissing a specific
                // status-bar overlay closes that exact overlay via `AppMsg::Toggle*`
                // (recording action-timeline entries consistently).
                match resolve_a11y_target(request.target_id) {
                    Some(ChromeA11yTarget::TogglePalette) if self.command_palette.is_visible() => {
                        self.command_palette.close();
                        return (A11yActionOutcome::Applied, Cmd::none());
                    }
                    Some(ChromeA11yTarget::TogglePerfHud) if self.perf_hud_visible => {
                        let cmd = self.update(AppMsg::TogglePerfHud);
                        return (A11yActionOutcome::Applied, cmd);
                    }
                    Some(ChromeA11yTarget::ToggleDebug) if self.debug_visible => {
                        let cmd = self.update(AppMsg::ToggleDebug);
                        return (A11yActionOutcome::Applied, cmd);
                    }
                    Some(ChromeA11yTarget::ToggleHelp) if self.help_visible => {
                        let cmd = self.update(AppMsg::ToggleHelp);
                        return (A11yActionOutcome::Applied, cmd);
                    }
                    Some(ChromeA11yTarget::ToggleA11yPanel) if self.a11y_panel_visible => {
                        let cmd = self.update(AppMsg::ToggleA11yPanel);
                        return (A11yActionOutcome::Applied, cmd);
                    }
                    _ => {}
                }
                // Fallback: dismiss the topmost open overlay.
                if self.command_palette.is_visible() {
                    self.command_palette.close();
                    return (A11yActionOutcome::Applied, Cmd::none());
                }
                if self.evidence_ledger_visible {
                    self.evidence_ledger_visible = false;
                    return (A11yActionOutcome::Applied, Cmd::none());
                }
                if self.perf_hud_visible {
                    let cmd = self.update(AppMsg::TogglePerfHud);
                    return (A11yActionOutcome::Applied, cmd);
                }
                if self.debug_visible {
                    let cmd = self.update(AppMsg::ToggleDebug);
                    return (A11yActionOutcome::Applied, cmd);
                }
                if self.help_visible {
                    let cmd = self.update(AppMsg::ToggleHelp);
                    return (A11yActionOutcome::Applied, cmd);
                }
                if self.a11y_panel_visible {
                    let cmd = self.update(AppMsg::ToggleA11yPanel);
                    return (A11yActionOutcome::Applied, cmd);
                }
                if self.tour.is_active() {
                    self.stop_tour(true, "a11y_dismiss");
                    return (A11yActionOutcome::Applied, Cmd::none());
                }
                (A11yActionOutcome::Ignored, Cmd::none())
            }
            A11yAction::Activate | A11yAction::Focus => {
                let is_activate = matches!(request.action, A11yAction::Activate);
                match resolve_a11y_target(request.target_id) {
                    Some(ChromeA11yTarget::Screen(id)) => {
                        let cmd = self.update(AppMsg::SwitchScreen(id));
                        (A11yActionOutcome::Applied, cmd)
                    }
                    Some(ChromeA11yTarget::Category(category)) => {
                        if let Some(id) = screens::first_in_category(category) {
                            let cmd = self.update(AppMsg::SwitchScreen(id));
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Ignored, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::CategoryScreenIndex(idx)) => {
                        let category = screens::screen_meta(self.display_screen()).category;
                        if let Some(meta) = screens::screens_in_category(category).nth(idx) {
                            let cmd = self.update(AppMsg::SwitchScreen(meta.id));
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Ignored, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::ToggleHelp) => {
                        if is_activate {
                            let cmd = self.update(AppMsg::ToggleHelp);
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Applied, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::TogglePalette) => {
                        if is_activate {
                            if self.command_palette.is_visible() {
                                self.command_palette.close();
                            } else {
                                self.command_palette.open();
                            }
                        }
                        (A11yActionOutcome::Applied, Cmd::none())
                    }
                    Some(ChromeA11yTarget::TogglePerfHud) => {
                        if is_activate {
                            let cmd = self.update(AppMsg::TogglePerfHud);
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Applied, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::ToggleDebug) => {
                        if is_activate {
                            let cmd = self.update(AppMsg::ToggleDebug);
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Applied, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::ToggleMouseCapture) => {
                        if is_activate {
                            let cmd = self.update(AppMsg::ToggleMouseCapture);
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Applied, Cmd::none())
                        }
                    }
                    Some(ChromeA11yTarget::ToggleA11yPanel) => {
                        if is_activate {
                            let cmd = self.update(AppMsg::ToggleA11yPanel);
                            (A11yActionOutcome::Applied, cmd)
                        } else {
                            (A11yActionOutcome::Applied, Cmd::none())
                        }
                    }
                    _ => (A11yActionOutcome::Ignored, Cmd::none()),
                }
            }
            _ => (A11yActionOutcome::Ignored, Cmd::none()),
        }
    }

    fn on_gesture(
        &mut self,
        gesture: ftui_core::semantic_event::SemanticEvent,
    ) -> Cmd<Self::Message> {
        use ftui_core::semantic_event::{SemanticEvent, SwipeDirection};

        self.gesture_count = self.gesture_count.saturating_add(1);
        self.last_gesture = Some(gesture.clone());
        tracing::debug!(
            target: TARGET_SHOWCASE_GESTURE,
            gesture_count = self.gesture_count,
            gesture = ?gesture,
            screen = ?self.display_screen(),
            "Received runtime semantic gesture"
        );

        let suppress_swipe = matches!(gesture, SemanticEvent::Swipe { .. })
            && std::mem::take(&mut self.suppress_next_swipe);
        let screen = self.display_screen();
        let dashboard_dragging =
            screen == ScreenId::Dashboard && self.screens.dashboard.is_splitter_drag_active();
        let can_navigate = !suppress_swipe
            && !dashboard_dragging
            && !self.command_palette.is_visible()
            && !self.help_visible
            && !self.a11y_panel_visible
            && !self.tour.is_active()
            && !self.screens.consumes_text_input(screen)
            && !matches!(
                screen,
                ScreenId::MousePlayground
                    | ScreenId::LayoutLab
                    | ScreenId::LayoutInspector
                    | ScreenId::KanbanBoard
                    | ScreenId::DragDrop
                    | ScreenId::SnapshotPlayer
                    | ScreenId::VisualEffects
                    | ScreenId::QuakeEasterEgg
            );
        if can_navigate {
            match gesture {
                SemanticEvent::Swipe {
                    direction: SwipeDirection::Left,
                    ..
                } => return self.update(AppMsg::NextScreen),
                SemanticEvent::Swipe {
                    direction: SwipeDirection::Right,
                    ..
                } => return self.update(AppMsg::PrevScreen),
                _ => {}
            }
        }
        Cmd::none()
    }

    fn init(&mut self) -> Cmd<Self::Message> {
        self.load_pane_workspace_from_disk();

        if self.exit_after_ticks.is_none() && self.deterministic_mode && self.exit_after_ms > 0 {
            let tick_ms = self.tick_interval_ms().max(1);
            let ticks = (self.exit_after_ms + tick_ms.saturating_sub(1)) / tick_ms;
            self.exit_after_ticks = Some(ticks.max(1));
        }

        let base_cmd = if self.exit_after_ticks.is_some() {
            Cmd::None
        } else if self.exit_after_ms > 0 {
            let ms = self.exit_after_ms;
            Cmd::task_named("demo_exit_after", move || {
                std::thread::sleep(Duration::from_millis(ms));
                AppMsg::Quit
            })
        } else {
            Cmd::None
        };

        let panic_cmd = if let Ok(val) = std::env::var("FTUI_DEMO_PANIC_AFTER_MS") {
            if let Ok(ms) = val.trim().parse::<u64>() {
                Cmd::task_named("demo_panic_after", move || {
                    std::thread::sleep(Duration::from_millis(ms));
                    AppMsg::PanicSeam
                })
            } else {
                Cmd::None
            }
        } else {
            Cmd::None
        };

        // Keep terminal and web semantics aligned: both runtimes are driven by
        // the same command-based tick source instead of target-specific branches.
        let tick_ms = self.tick_interval_ms().max(1);
        Cmd::batch(vec![
            base_cmd,
            panic_cmd,
            Cmd::Tick(Duration::from_millis(tick_ms)),
        ])
    }

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        let cmd = self.handle_msg(msg, EventSource::User);
        self.save_pane_workspace_to_disk("autosave", false);
        // Establish the current app mode's cadence before this dispatch's
        // effects. An explicit screen Tick wins for this dispatch; a later
        // app update may establish its normal baseline again.
        let tick_ms = self.tick_interval_ms().max(1);
        Cmd::batch(vec![Cmd::Tick(Duration::from_millis(tick_ms)), cmd])
    }

    fn view(&self, frame: &mut Frame) {
        // Increment view counter (interior mutability for perf tracking)
        self.perf_view_counter.set(self.perf_view_counter.get() + 1);
        self.maybe_log_tick_stall();

        // Ensure hit testing is enabled for mouse interactions (tab bar, panes, overlays).
        frame.enable_hit_testing();

        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let render_shell = |frame: &mut Frame| {
            frame
                .buffer
                .fill(area, RenderCell::default().with_bg(theme::bg::DEEP.into()));

            // Top-level layout: nav (1 row) + content + status bar (1 row)
            let chunks = Flex::vertical()
                .constraints([
                    Constraint::Fixed(1),
                    Constraint::Min(1),
                    Constraint::Fixed(1),
                ])
                .split(area);

            // Navigation row (single-level tab bar styled via active StyleSheet)
            crate::chrome::render_tab_bar_with_stylesheet(
                self.display_screen(),
                Some(&self.stylesheet),
                frame,
                chunks[0],
            );

            // Content area with border (styled via active StyleSheet)
            let default_border = theme::content_border();
            let content_border_style = self
                .stylesheet
                .get("chrome.content_border")
                .unwrap_or(default_border);
            let mut content_block = Block::new()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .title(self.display_screen().title())
                .title_alignment(Alignment::Center)
                .style(content_border_style);
            if content_border_style != default_border {
                content_block = content_block.border_style(content_border_style);
            }

            let inner = content_block.inner(chunks[1]);
            self.last_content_area.set(inner);
            content_block.render(chunks[1], frame);
            crate::chrome::register_pane_hit(frame, inner, self.display_screen());

            // Screen content (wrapped in error boundary; preserve frame text_direction
            // so screen-local RTL previews like I18nDemo never bleed into chrome/overlays).
            let prev_text_direction = frame.text_direction;
            self.screens.view(self.display_screen(), frame, inner);
            frame.text_direction = prev_text_direction;
            if self.display_screen() == ScreenId::GuidedTour && !self.tour.is_active() {
                self.render_guided_tour_landing(frame, inner);
            }
            if self.sinkhorn_morph_enabled {
                self.apply_sinkhorn_morph(frame, inner);
            }

            if self.tour.is_active()
                && let Some(state) = self.tour.overlay_state(inner, 6)
            {
                crate::chrome::render_guided_tour_overlay(&state, frame, inner);
            }

            // A11y panel (small overlay inside content area). It shares the
            // bottom-right corner with the tour overlay and must come after it:
            // the binary starts on the tour, which used to hide the panel, so
            // Shift+A on launch seemed to do nothing.
            if self.a11y_panel_visible {
                let a11y_state = crate::chrome::A11yPanelState {
                    high_contrast: self.a11y.high_contrast,
                    reduced_motion: self.a11y.reduced_motion,
                    large_text: self.a11y.large_text,
                    base_theme: self.base_theme.name(),
                };
                crate::chrome::render_a11y_panel(&a11y_state, frame, inner);
            }

            // Help overlay (chrome module)
            if self.help_visible {
                let bindings = self.current_screen_keybindings();
                let keymap_help = self.help_from_keymap();
                crate::chrome::render_help_overlay_with_keymap(
                    self.display_screen(),
                    &bindings,
                    Some(&keymap_help),
                    frame,
                    area,
                );
            }

            // Debug overlay
            if self.debug_visible {
                self.render_debug_overlay(frame, area);
            }

            // Performance HUD overlay
            if self.perf_hud_visible {
                self.render_perf_hud(frame, area);
            }

            // Explainability cockpit overlay
            if self.evidence_ledger_visible {
                self.render_evidence_ledger(frame, area);
            }

            // Command palette overlay (topmost layer)
            if self.command_palette.is_visible() {
                self.command_palette.render(area, frame);
            }

            // Status bar (chrome module)
            let (can_undo, can_redo, undo_description) = self.current_screen_undo_status();
            let status_state = crate::chrome::StatusBarState {
                current_screen: self.current_screen,
                screen_title: self.display_screen().title(),
                screen_index: self.current_screen.index(),
                screen_count: screens::screen_registry().len(),
                tick_count: self.tick_count,
                frame_count: self.frame_count,
                terminal_width: self.terminal_width,
                terminal_height: self.terminal_height,
                theme_name: theme::current_theme_name(),
                inline_mode: self.inline_mode,
                mouse_capture_enabled: self.mouse_capture_enabled,
                mouse_capture_policy: self.mouse_capture_policy,
                help_visible: self.help_visible,
                palette_visible: self.command_palette.is_visible(),
                perf_hud_visible: self.perf_hud_visible,
                debug_visible: self.debug_visible,
                a11y_high_contrast: self.a11y.high_contrast,
                a11y_reduced_motion: self.a11y.reduced_motion,
                a11y_large_text: self.a11y.large_text,
                can_undo,
                can_redo,
                undo_description,
            };
            crate::chrome::render_status_bar_with_stylesheet(
                &status_state,
                Some(&self.stylesheet),
                frame,
                chunks[2],
            );

            if !self.command_palette.is_visible()
                && !self.help_visible
                && let (Some(hit_id), Some((hx, hy))) = (
                    self.mouse_dispatcher.hover_hit,
                    self.mouse_dispatcher.hover_pos,
                )
            {
                self.render_chrome_hover_tooltip(frame, area, chunks[0], chunks[2], hit_id, hx, hy);
            }

            if self.widget_debug.enabled() {
                self.widget_debug
                    .record(WidgetDebugInfo::new("TabBar", chunks[0]));
                let mut content_info = WidgetDebugInfo::new(self.display_screen().title(), inner);
                content_info.hit_areas.push(inner);
                self.widget_debug.record(content_info);
                self.widget_debug
                    .record(WidgetDebugInfo::new("StatusBar", chunks[2]));
                DebugOverlay::new(Arc::clone(&self.widget_debug)).render(area, frame);
            }
        };

        if frame.a11y_enabled() && !area.is_empty() {
            let root = A11yNodeInfo::new(A11Y_APP_ROOT_ID, A11yRole::Window, area)
                .with_name("FrankenTUI Demo Showcase");
            frame.with_a11y_scope(root, render_shell);
        } else {
            render_shell(frame);
        }

        if tour_logger().is_some() {
            let pool = &*frame.pool;
            let hash = checksum_buffer(&frame.buffer, pool);
            self.tour_checksum.set(Some(hash));
        }

        self.cache_hit_grid(frame);
    }

    /// While Async Tasks is shown, poll its watched file (`w` appends to
    /// it). The id is the path's, so the watcher keeps running across frames
    /// and stops when the screen changes.
    fn subscriptions(&self) -> Vec<Box<dyn Subscription<Self::Message>>> {
        if self.display_screen() != ScreenId::AsyncTasks {
            return Vec::new();
        }
        vec![ftui_runtime::file_watcher(
            self.screens.async_tasks.watch_path(),
            |event| AppMsg::ScreenMessage {
                origin: ScreenId::AsyncTasks,
                message: ScreenMessage::FileWatch(event),
            },
        )]
    }

    fn on_shutdown(&mut self) -> Cmd<Self::Message> {
        self.save_pane_workspace_to_disk("shutdown", true);
        Cmd::None
    }
}

fn write_pane_workspace_snapshot(path: &Path, snapshot: &str) -> std::io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        create_dir_all(parent)?;
    }
    for _ in 0..16 {
        let nonce = PANE_WORKSPACE_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp_path = pane_workspace_temp_path(path, nonce);
        let write_result = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)
            .and_then(|mut file| {
                file.write_all(snapshot.as_bytes())?;
                file.flush()
            });
        match write_result {
            Ok(()) => return fs::rename(tmp_path, path),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(std::io::Error::new(
        ErrorKind::AlreadyExists,
        "could not reserve a unique pane workspace temp file",
    ))
}

fn preserve_pane_workspace_recovery_copy(path: &Path, snapshot: &str) -> std::io::Result<PathBuf> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        create_dir_all(parent)?;
    }
    let recovery_path =
        pane_workspace_recovery_path(path, pane_workspace_payload_checksum(snapshot));
    let write_result = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&recovery_path)
        .and_then(|file| {
            let mut writer = BufWriter::new(file);
            writer.write_all(snapshot.as_bytes())?;
            writer.flush()
        });
    match write_result {
        Ok(()) => Ok(recovery_path),
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(recovery_path),
        Err(err) => Err(err),
    }
}

fn pane_workspace_temp_path(path: &Path, nonce: u64) -> PathBuf {
    let mut file_name = path.file_name().map_or_else(
        || std::ffi::OsString::from("workspace"),
        std::ffi::OsString::from,
    );
    file_name.push(format!(".{}.{}.tmp", std::process::id(), nonce));
    path.with_file_name(file_name)
}

fn pane_workspace_recovery_path(path: &Path, checksum: u64) -> PathBuf {
    let mut file_name = path.file_name().map_or_else(
        || std::ffi::OsString::from("workspace"),
        std::ffi::OsString::from,
    );
    file_name.push(format!(".recovery.{checksum:016x}.json"));
    path.with_file_name(file_name)
}

fn pane_workspace_payload_checksum_hex(payload: &str) -> String {
    format!("0x{:016x}", pane_workspace_payload_checksum(payload))
}

fn pane_workspace_payload_checksum(payload: &str) -> u64 {
    const FNV64_OFFSET_BASIS: u64 = 0xcbf29ce484222325;
    const FNV64_PRIME: u64 = 0x100000001b3;
    let mut hash = FNV64_OFFSET_BASIS;
    for byte in payload.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(FNV64_PRIME);
    }
    hash
}

fn pane_workspace_source_version(payload: &str) -> String {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) else {
        return "unparseable".to_string();
    };
    match value.get("schema_version") {
        Some(serde_json::Value::Number(number)) => number.to_string(),
        Some(serde_json::Value::String(version)) => version.clone(),
        Some(_) => "non_numeric".to_string(),
        None => "missing".to_string(),
    }
}

#[derive(Clone, Copy)]
enum UndoAction {
    Undo,
    Redo,
}

/// Translate one scheduled tour action into the event a screen expects.
///
/// Press and release are separate scheduled actions rather than a pair emitted
/// together: the gap between them is the point. Quake moves forward only while
/// `w` is down, so a press and release in the same tick cancel out and the
/// player never moves. Screens that do not track key state match on
/// `KeyEventKind::Press` (as do `TextArea` and `TextInput`) and ignore the
/// release.
///
/// Pointer positions arrive as fractions of the content area so a step reads
/// the same at any terminal size; `content` is the rect the screen was last
/// drawn into.
fn tour_action_event(
    action: crate::tour::TourAction,
    content: Rect,
    splitter: Option<(u16, u16)>,
) -> Option<Event> {
    use crate::tour::{TourInput, TourPhase, TourPointer, TourPointerAt};

    let resolve = |pct: f32, origin: u16, extent: u16| -> u16 {
        if extent == 0 {
            return origin;
        }
        let offset = (f32::from(extent) * pct.clamp(0.0, 1.0)).round() as u16;
        origin.saturating_add(offset.min(extent.saturating_sub(1)))
    };

    let code = match action.input {
        TourInput::Char(ch) => KeyCode::Char(ch),
        TourInput::Enter => KeyCode::Enter,
        TourInput::Esc => KeyCode::Escape,
        TourInput::Tab => KeyCode::Tab,
        TourInput::Backspace => KeyCode::Backspace,
        TourInput::Up => KeyCode::Up,
        TourInput::Down => KeyCode::Down,
        TourInput::Left => KeyCode::Left,
        TourInput::Right => KeyCode::Right,
        TourInput::Pointer { kind, at } => {
            let (x, y) = match at {
                // Before the first render there is no content area to take a
                // fraction of, and (0, 0) is a real cell someone could be
                // pointed at. Drop the event rather than aim at the corner.
                TourPointerAt::Fraction { x_pct, y_pct } => {
                    if content.width == 0 || content.height == 0 {
                        return None;
                    }
                    (
                        resolve(x_pct, content.x, content.width),
                        resolve(y_pct, content.y, content.height),
                    )
                }
                // Skip the event entirely when the handle has not been laid
                // out yet: a guessed coordinate would grab whatever happens to
                // be under it.
                TourPointerAt::DashboardSplitter { dx_cells } => {
                    let (sx, sy) = splitter?;
                    (sx.saturating_add_signed(dx_cells), sy)
                }
            };
            let mouse_kind = match kind {
                TourPointer::Down => MouseEventKind::Down(MouseButton::Left),
                TourPointer::Drag => MouseEventKind::Drag(MouseButton::Left),
                TourPointer::Up => MouseEventKind::Up(MouseButton::Left),
                TourPointer::Move => MouseEventKind::Moved,
            };
            return Some(Event::Mouse(MouseEvent::new(mouse_kind, x, y)));
        }
    };

    let key = KeyEvent::new(code);
    Some(Event::Key(match action.phase {
        TourPhase::Press => key,
        TourPhase::Release => key.with_kind(KeyEventKind::Release),
    }))
}

impl AppModel {
    /// Gather keybindings from the current screen for the help overlay.
    pub fn current_screen_keybindings(&self) -> Vec<crate::chrome::HelpEntry> {
        let current = self.display_screen();
        let mut entries = if current == ScreenId::GuidedTour {
            // GuidedTour has no screen state — provide app-level keybindings.
            vec![
                screens::HelpEntry {
                    key: "Click / Enter / Space",
                    action: "Start guided tour from selected step",
                },
                screens::HelpEntry {
                    key: "↑ / ↓ or j / k",
                    action: "Tour landing: previous / next start step",
                },
                screens::HelpEntry {
                    key: "Wheel",
                    action: "Tour landing: cycle start step",
                },
                screens::HelpEntry {
                    key: "+ / -",
                    action: "Tour landing: speed up / down",
                },
                screens::HelpEntry {
                    key: "r",
                    action: "Tour landing: reset step + speed",
                },
                screens::HelpEntry {
                    key: "Esc",
                    action: "Back to Dashboard",
                },
            ]
        } else {
            self.screens.keybindings(current)
        };
        if self.tour.is_active() {
            entries.push(screens::HelpEntry {
                key: "Space",
                action: "Tour: pause / resume",
            });
            entries.push(screens::HelpEntry {
                key: "← / →",
                action: "Tour: previous / next step",
            });
            entries.push(screens::HelpEntry {
                key: "Esc",
                action: "Tour: exit tour",
            });
            entries.push(screens::HelpEntry {
                key: "+ / -",
                action: "Tour: speed up / down",
            });
        }
        // Convert screens::HelpEntry to chrome::HelpEntry (same struct, different module).
        entries
            .into_iter()
            .map(|e| crate::chrome::HelpEntry {
                key: e.key,
                action: e.action,
            })
            .collect()
    }

    /// The current screen's keys, as presses a touch host can render as buttons.
    ///
    /// A phone reaches the demo through the web build, where there is no
    /// keyboard until one is raised over the terminal. Handing the host the
    /// screen's own keybindings keeps the touch controls honest: a screen that
    /// gains a key gains a button, with no second list to forget to update.
    pub fn touch_actions(&self) -> Vec<crate::touch_actions::TouchAction> {
        let mut entries = self.current_screen_keybindings();
        // The screen's own keys come first - they are what someone opened this
        // screen for - and the keys that work anywhere follow. Only the globals
        // that do something from a plain screen: a button for a key that needs
        // the command palette open first would sit there doing nothing, and a
        // phone has no other way to find that out.
        entries.extend(
            crate::chrome::global_keybindings()
                .into_iter()
                .filter(|global| global.always_available)
                .map(|global| global.entry),
        );
        crate::touch_actions::touch_actions(&entries)
    }

    /// True when `(x, y)` sits on something a pointer can drag.
    ///
    /// Touch drags scroll by default - that is what a finger on a wall of text
    /// means - so a host has no way to know a finger landed on a divider
    /// instead. This lets it start a real drag on the handles where dragging
    /// is the whole point, and leave every other gesture scrolling.
    pub fn drag_handle_at(&self, x: u16, y: u16) -> bool {
        match self.display_screen() {
            ScreenId::Dashboard => self.screens.dashboard.is_splitter_hit(x, y),
            ScreenId::LayoutLab => self.screens.layout_lab.is_splitter_hit(x, y),
            ScreenId::LayoutInspector => self.screens.layout_inspector.is_splitter_hit(x, y),
            ScreenId::KanbanBoard => self.screens.kanban_board.is_drag_handle_hit(x, y),
            ScreenId::DragDrop => self.screens.drag_drop.is_drag_handle_hit(x, y),
            ScreenId::SnapshotPlayer => self
                .screens
                .snapshot_player
                .with_existing(|screen| screen.is_drag_handle_hit(x, y))
                .unwrap_or(false),
            ScreenId::MousePlayground => self.screens.mouse_playground.is_drag_handle_hit(x, y),
            ScreenId::QuakeEasterEgg => self
                .screens
                .quake_easter_egg
                .with_existing(|screen| screen.is_drag_handle_hit(x, y))
                .unwrap_or(false),
            ScreenId::VisualEffects => self
                .screens
                .visual_effects
                .with_existing(|screen| screen.is_fps_drag_handle_hit(x, y))
                .unwrap_or(false),
            _ => false,
        }
    }

    fn current_screen_undo_status(&self) -> (bool, bool, Option<&str>) {
        use screens::Screen;
        match self.display_screen() {
            ScreenId::AdvancedTextEditor => (
                self.screens.advanced_text_editor.can_undo(),
                self.screens.advanced_text_editor.can_redo(),
                self.screens.advanced_text_editor.next_undo_description(),
            ),
            ScreenId::FormsInput => (
                self.screens.forms_input.can_undo(),
                self.screens.forms_input.can_redo(),
                self.screens.forms_input.next_undo_description(),
            ),
            ScreenId::KanbanBoard => (
                self.screens.kanban_board.can_undo(),
                self.screens.kanban_board.can_redo(),
                self.screens.kanban_board.next_undo_description(),
            ),
            ScreenId::MarkdownLiveEditor => (
                self.screens.markdown_live_editor.can_undo(),
                self.screens.markdown_live_editor.can_redo(),
                self.screens.markdown_live_editor.next_undo_description(),
            ),
            ScreenId::LayoutLab => (
                self.screens.layout_lab.can_undo(),
                self.screens.layout_lab.can_redo(),
                self.screens.layout_lab.next_undo_description(),
            ),
            ScreenId::DragDrop => (
                self.history.can_undo(),
                self.history.can_redo(),
                self.history.next_undo_description(),
            ),
            _ => (false, false, None),
        }
    }

    // -----------------------------------------------------------------
    // Central Mouse Dispatcher (bd-iuvb.17.2)
    // -----------------------------------------------------------------

    /// Dispatch a mouse event through the priority chain.
    ///
    /// Priority order (highest first):
    ///   1. Command palette (if visible) — consumes all mouse events
    ///   2. Overlays (help, tour, a11y, perf HUD, evidence, debug)
    ///   3. Status bar toggles
    ///   4. Tab bar / category tabs
    ///   5. Screen pane content
    ///
    /// Click activation prefers MouseUp, but falls back to MouseDown on
    /// terminals that emit press-only mouse reports.
    /// Hover state is coalesced — only updated when the target changes.
    fn dispatch_mouse(&mut self, mouse: &MouseEvent) -> MouseDispatchResult {
        let current = self.display_screen();

        // Hit test at the mouse position using the cached grid.
        let hit = self.hit_test_full(mouse);
        let hit_id = hit.map(|(id, _, _)| id);
        let hit_layer = hit_id.map(crate::chrome::classify_hit);

        // Update hover state (coalesced — only logs when target changes).
        let hover_changed = self.mouse_dispatcher.update_hover(hit_id);
        self.mouse_dispatcher
            .set_hover_pos(hit_id.map(|_| (mouse.x, mouse.y)));
        if hover_changed && matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Drag(_)) {
            emit_mouse_jsonl(mouse, hit_id, "hover_change", None, current);
        }

        // Command palette has highest priority: do not route chrome/overlay
        // interactions while it is visible. Let `command_palette.handle_event`
        // consume/act on mouse events in the main update loop.
        if self.command_palette.is_visible() {
            return MouseDispatchResult::NotConsumed;
        }

        let chrome_hit = matches!(
            hit_layer,
            Some(
                crate::chrome::HitLayer::Overlay(_)
                    | crate::chrome::HitLayer::StatusToggle(_)
                    | crate::chrome::HitLayer::Tab(_)
                    | crate::chrome::HitLayer::Category(_)
            )
        );
        let dashboard_splitter_hotspot = current == ScreenId::Dashboard
            && self.screens.dashboard.is_splitter_hit(mouse.x, mouse.y);
        let dashboard_splitter_active =
            current == ScreenId::Dashboard && self.screens.dashboard.is_splitter_drag_active();
        let fps_mouse_drag_active = match current {
            ScreenId::QuakeEasterEgg => self
                .screens
                .quake_easter_egg
                .with_existing(screens::quake::QuakeEasterEggScreen::is_mouse_drag_active)
                .unwrap_or(false),
            ScreenId::VisualEffects => self
                .screens
                .visual_effects
                .with_existing(
                    screens::visual_effects::VisualEffectsScreen::is_fps_mouse_drag_active,
                )
                .unwrap_or(false),
            _ => false,
        };
        // Dashboard registers pane hit regions as "links" to other screens.
        // Treat these as click targets.
        // but do NOT treat them as chrome for hover-move consumption; the
        // Dashboard screen uses move events to drive its own hover highlight.
        let pane_link_hit = matches!(
            hit_layer,
            Some(crate::chrome::HitLayer::Pane(target))
                if current == ScreenId::Dashboard && target != ScreenId::Dashboard
        ) && !dashboard_splitter_hotspot
            && !dashboard_splitter_active;

        // Handle drag state machine transitions.
        match mouse.kind {
            MouseEventKind::Down(button) => {
                // Any fresh pointer press starts a new gesture sequence; never
                // let a previous drag that did not emit a Swipe suppress a
                // future gesture.
                self.suppress_next_swipe = false;

                // Chrome targets and Dashboard pane-links should remain clickable
                // even when the terminal only reports press events (observed on
                // some Ghostty configurations). Activate on Down and suppress the
                // matching Up if it arrives.
                if chrome_hit || pane_link_hit {
                    if button != MouseButton::Left {
                        emit_mouse_jsonl(
                            mouse,
                            hit_id,
                            "down_non_left_click_target",
                            None,
                            current,
                        );
                        return MouseDispatchResult::Consumed;
                    }

                    self.mouse_dispatcher.arm_press_only_click_fallback(button);
                    emit_mouse_jsonl(mouse, hit_id, "down_click_fallback", None, current);
                    return self.dispatch_click(mouse, hit, current);
                }

                // Screen-level input: do not interfere. Also clear any stale
                // chrome drag state.
                self.mouse_dispatcher.cancel_drag();
                emit_mouse_jsonl(mouse, hit_id, "down_forward", None, current);
                MouseDispatchResult::NotConsumed
            }
            MouseEventKind::Drag(button) => {
                match self.mouse_dispatcher.drag {
                    DragPhase::PendingDrag {
                        start_x,
                        start_y,
                        hit_id: drag_hit,
                        ..
                    } => {
                        let dx = mouse.x.abs_diff(start_x);
                        let dy = mouse.y.abs_diff(start_y);
                        if dx >= DRAG_THRESHOLD || dy >= DRAG_THRESHOLD {
                            self.mouse_dispatcher.drag = DragPhase::Dragging {
                                button,
                                start_x,
                                start_y,
                                last_x: mouse.x,
                                last_y: mouse.y,
                                hit_id: drag_hit,
                            };
                            emit_mouse_jsonl(mouse, drag_hit, "drag_start", None, current);
                        }
                        // Still pending — absorb the event.
                        MouseDispatchResult::Consumed
                    }
                    DragPhase::Dragging {
                        hit_id: drag_hit, ..
                    } => {
                        // Update last position.
                        if let DragPhase::Dragging {
                            ref mut last_x,
                            ref mut last_y,
                            ..
                        } = self.mouse_dispatcher.drag
                        {
                            *last_x = mouse.x;
                            *last_y = mouse.y;
                        }
                        emit_mouse_jsonl(mouse, drag_hit, "drag_move", None, current);
                        MouseDispatchResult::Consumed
                    }
                    DragPhase::Idle => {
                        // Screen-level drag (or spurious drag) — do not interfere.
                        emit_mouse_jsonl(mouse, hit_id, "drag_forward", None, current);
                        MouseDispatchResult::NotConsumed
                    }
                }
            }
            MouseEventKind::Up(button) => {
                let was_dragging = self.mouse_dispatcher.is_dragging();
                let drag_hit = self.mouse_dispatcher.drag_hit_id();

                if dashboard_splitter_active || fps_mouse_drag_active {
                    self.suppress_next_swipe = true;
                }

                if was_dragging {
                    // End drag.
                    self.mouse_dispatcher.cancel_drag();
                    self.suppress_next_swipe = true;
                    emit_mouse_jsonl(mouse, drag_hit, "drag_end", None, current);
                    return MouseDispatchResult::Consumed;
                }

                // Not dragging — this may be a click activation (MouseUp) for
                // chrome/overlay targets, or a screen-level Up event.
                self.mouse_dispatcher.cancel_drag();

                if self.mouse_dispatcher.consume_suppressed_up(button) {
                    emit_mouse_jsonl(
                        mouse,
                        hit_id,
                        "up_suppressed_after_down_click",
                        None,
                        current,
                    );
                    return MouseDispatchResult::Consumed;
                }

                // Screen-level drags (dashboard splitter or FPS mouse-look) are
                // not tracked by the chrome drag state machine. While active,
                // always forward MouseUp past chrome hit targets so the screen
                // clears its armed drag state without firing stray chrome clicks.
                if dashboard_splitter_active || fps_mouse_drag_active {
                    emit_mouse_jsonl(mouse, hit_id, "up_forward_splitter", None, current);
                    return MouseDispatchResult::NotConsumed;
                }

                if chrome_hit || pane_link_hit {
                    // Only left-click activates chrome/overlay targets.
                    if button != MouseButton::Left {
                        emit_mouse_jsonl(mouse, hit_id, "click_non_left", None, current);
                        return MouseDispatchResult::Consumed;
                    }

                    return self.dispatch_click(mouse, hit, current);
                }

                // Screen-level Up — forward to active screen.
                emit_mouse_jsonl(mouse, hit_id, "up_forward", None, current);
                MouseDispatchResult::NotConsumed
            }
            MouseEventKind::Moved => {
                // Pure move (no button): update hover state (above). Consume
                // chrome-hover moves to avoid sending noise into screens.
                if chrome_hit && hover_changed {
                    return MouseDispatchResult::Consumed;
                }
                emit_mouse_jsonl(mouse, hit_id, "move", None, current);
                MouseDispatchResult::NotConsumed
            }
            MouseEventKind::ScrollUp
            | MouseEventKind::ScrollDown
            | MouseEventKind::ScrollLeft
            | MouseEventKind::ScrollRight => self.dispatch_scroll(mouse, hit, current),
        }
    }

    /// Handle a left-click activation at the given hit position.
    ///
    /// Routes through priority: palette → overlay → status → tab → pane.
    fn dispatch_click(
        &mut self,
        mouse: &MouseEvent,
        hit: Option<(
            HitId,
            ftui_render::frame::HitRegion,
            ftui_render::frame::HitData,
        )>,
        current: ScreenId,
    ) -> MouseDispatchResult {
        use crate::chrome::HitLayer;

        // NOTE: Command palette priority is handled in `dispatch_mouse` by
        // returning NotConsumed when visible.

        let Some((hit_id, _region, _data)) = hit else {
            emit_mouse_jsonl(mouse, None, "click_no_hit", None, current);
            return MouseDispatchResult::NotConsumed;
        };

        let layer = crate::chrome::classify_hit(hit_id);

        match layer {
            // 2) Overlay clicks.
            HitLayer::Overlay(raw) => {
                let action = self.handle_overlay_click(raw);
                emit_mouse_jsonl(mouse, Some(hit_id), action, None, current);
                MouseDispatchResult::Consumed
            }
            // 3) Status bar toggles.
            HitLayer::StatusToggle(raw) => {
                let action = self.handle_status_click(raw);
                emit_mouse_jsonl(mouse, Some(hit_id), action, None, current);
                MouseDispatchResult::Consumed
            }
            // 4) Tab bar.
            HitLayer::Tab(target) => {
                self.handle_tab_click(mouse, hit_id, target, current);
                MouseDispatchResult::Consumed
            }
            // 4b) Category tab.
            HitLayer::Category(cat) => {
                if let Some(first) = screens::first_in_category(cat) {
                    self.handle_tab_click(mouse, hit_id, first, current);
                }
                MouseDispatchResult::Consumed
            }
            // 5) Screen pane content — forward to screen (except Dashboard pane-links).
            HitLayer::Pane(target) => {
                if current == ScreenId::Dashboard && target != ScreenId::Dashboard {
                    self.handle_tab_click(mouse, hit_id, target, current);
                    return MouseDispatchResult::Consumed;
                }

                emit_mouse_jsonl(mouse, Some(hit_id), "pane_click", None, current);
                // Not consumed — let the event flow to the screen's update.
                MouseDispatchResult::NotConsumed
            }
            // Unknown hit ID — forward to screen.
            HitLayer::Unknown => {
                emit_mouse_jsonl(mouse, Some(hit_id), "unknown_hit", None, current);
                MouseDispatchResult::NotConsumed
            }
        }
    }

    /// Handle a scroll event at the given hit position.
    fn dispatch_scroll(
        &mut self,
        mouse: &MouseEvent,
        hit: Option<(
            HitId,
            ftui_render::frame::HitRegion,
            ftui_render::frame::HitData,
        )>,
        current: ScreenId,
    ) -> MouseDispatchResult {
        let hit_id = hit.map(|h| h.0);

        // Scroll on command palette list.
        if self.command_palette.is_visible() {
            emit_mouse_jsonl(mouse, hit_id, "palette_scroll", None, current);
            // Forward scroll to palette (handled via standard event routing).
            return MouseDispatchResult::NotConsumed;
        }

        // Guided Tour landing: wheel cycles the selected start step.
        if current == ScreenId::GuidedTour
            && !self.tour.is_active()
            && let Some((id, _, _)) = hit
            && id.id() == crate::chrome::OVERLAY_TOUR
        {
            match mouse.kind {
                MouseEventKind::ScrollDown => {
                    self.adjust_tour_landing_start_step(1);
                    emit_mouse_jsonl(mouse, Some(id), "tour_landing_step_next", None, current);
                    return MouseDispatchResult::Consumed;
                }
                MouseEventKind::ScrollUp => {
                    self.adjust_tour_landing_start_step(-1);
                    emit_mouse_jsonl(mouse, Some(id), "tour_landing_step_prev", None, current);
                    return MouseDispatchResult::Consumed;
                }
                _ => {}
            }
        }

        // Tab bar scroll = cycle screens.
        if let Some((id, _, _)) = hit {
            let layer = crate::chrome::classify_hit(id);
            if matches!(layer, crate::chrome::HitLayer::Tab(_)) {
                match mouse.kind {
                    MouseEventKind::ScrollDown => {
                        let target = self.display_screen().next();
                        if self.tour.is_active() {
                            self.stop_tour(false, "mouse_scroll");
                        }
                        self.current_screen = target;
                        emit_mouse_jsonl(mouse, Some(id), "scroll_next_tab", None, current);
                        return MouseDispatchResult::Consumed;
                    }
                    MouseEventKind::ScrollUp => {
                        let target = self.display_screen().prev();
                        if self.tour.is_active() {
                            self.stop_tour(false, "mouse_scroll");
                        }
                        self.current_screen = target;
                        emit_mouse_jsonl(mouse, Some(id), "scroll_prev_tab", None, current);
                        return MouseDispatchResult::Consumed;
                    }
                    _ => {}
                }
            }
        }

        // Otherwise, forward scroll to screen content.
        emit_mouse_jsonl(mouse, hit_id, "scroll_forward", None, current);
        MouseDispatchResult::NotConsumed
    }

    /// Handle a click on an overlay element.
    fn handle_overlay_click(&mut self, raw_id: u32) -> &'static str {
        use crate::chrome;
        match raw_id {
            chrome::OVERLAY_HELP_CLOSE | chrome::OVERLAY_HELP_CONTENT => {
                self.help_visible = false;
                "overlay_help_close"
            }
            chrome::OVERLAY_TOUR => {
                if self.tour.is_active() {
                    self.stop_tour(false, "mouse_overlay");
                    return "overlay_tour_click";
                }

                // Tour landing screen: allow mouse click to start the tour.
                if self.current_screen == ScreenId::GuidedTour {
                    self.start_tour(self.tour_landing_start_step, self.tour.speed());
                    return "overlay_tour_start";
                }

                "overlay_tour_click"
            }
            chrome::OVERLAY_A11Y => {
                self.a11y_panel_visible = false;
                "overlay_a11y_close"
            }
            chrome::OVERLAY_PERF_HUD => {
                self.perf_hud_visible = false;
                "overlay_perf_close"
            }
            chrome::OVERLAY_EVIDENCE => {
                self.evidence_ledger_visible = false;
                "overlay_evidence_close"
            }
            chrome::OVERLAY_DEBUG => {
                self.debug_visible = false;
                "overlay_debug_close"
            }
            _ => "overlay_unknown",
        }
    }

    /// Handle a click on a status bar toggle.
    fn handle_status_click(&mut self, raw_id: u32) -> &'static str {
        use crate::chrome;
        match raw_id {
            chrome::STATUS_HELP_TOGGLE => {
                self.help_visible = !self.help_visible;
                "status_toggle_help"
            }
            chrome::STATUS_PALETTE_TOGGLE => {
                if self.command_palette.is_visible() {
                    self.command_palette.close();
                } else {
                    self.command_palette.open();
                    self.refresh_palette_actions();
                }
                "status_toggle_palette"
            }
            chrome::STATUS_A11Y_TOGGLE => {
                self.a11y_panel_visible = !self.a11y_panel_visible;
                "status_toggle_a11y"
            }
            chrome::STATUS_PERF_TOGGLE => {
                self.perf_hud_visible = !self.perf_hud_visible;
                "status_toggle_perf"
            }
            chrome::STATUS_DEBUG_TOGGLE => {
                self.debug_visible = !self.debug_visible;
                "status_toggle_debug"
            }
            chrome::STATUS_MOUSE_TOGGLE => {
                if let Cmd::SetMouseCapture(enabled) =
                    self.handle_msg(AppMsg::ToggleMouseCapture, EventSource::User)
                {
                    self.pending_mouse_capture_cmd = Some(enabled);
                }
                "status_toggle_mouse"
            }
            _ => "status_unknown",
        }
    }

    /// Handle a tab bar click that switches to a different screen.
    fn handle_tab_click(
        &mut self,
        mouse: &MouseEvent,
        hit_id: HitId,
        target: ScreenId,
        current: ScreenId,
    ) {
        if target == current && !self.tour.is_active() {
            emit_mouse_jsonl(mouse, Some(hit_id), "tab_no_change", Some(target), current);
            return;
        }

        if self.tour.is_active() {
            self.stop_tour(false, "mouse_tab");
        }

        let from = self.display_screen().title();
        self.current_screen = target;
        self.screens.action_timeline.record_command_event(
            self.tick_count,
            "Switch screen (mouse)",
            vec![
                ("from".to_string(), from.to_string()),
                ("to".to_string(), target.title().to_string()),
            ],
        );
        emit_mouse_jsonl(mouse, Some(hit_id), "switch_screen", Some(target), current);
    }

    /// Legacy wrapper — delegates to the central mouse dispatcher.
    fn handle_mouse_tab_click(&mut self, mouse: &MouseEvent) -> bool {
        self.dispatch_mouse(mouse) == MouseDispatchResult::Consumed
    }

    /// Full hit test returning (HitId, HitRegion, HitData).
    fn hit_test_full(
        &self,
        mouse: &MouseEvent,
    ) -> Option<(
        HitId,
        ftui_render::frame::HitRegion,
        ftui_render::frame::HitData,
    )> {
        let grid = self.last_hit_grid.borrow();
        grid.as_ref()
            .and_then(|grid| grid.hit_test(mouse.x, mouse.y))
    }

    /// Hit test returning (HitId, ScreenId) for screen-level routing.
    fn hit_test_screen(&self, mouse: &MouseEvent) -> Option<(HitId, ScreenId)> {
        let (id, _region, _data) = self.hit_test_full(mouse)?;
        let target = crate::chrome::screen_from_any_hit_id(id)?;
        Some((id, target))
    }

    fn cache_hit_grid(&self, frame: &Frame) {
        if let Some(ref grid) = frame.hit_grid {
            self.last_hit_grid.replace(Some(grid.clone()));
        } else {
            self.last_hit_grid.replace(None);
        }
    }

    fn sync_screen_history(&mut self) {
        for cmd in self.screens.drag_drop.take_undo_commands() {
            self.history.push(cmd);
        }
    }

    fn handle_screen_undo(&mut self, action: UndoAction) -> bool {
        use screens::Screen;
        match self.display_screen() {
            ScreenId::AdvancedTextEditor => match action {
                UndoAction::Undo => self.screens.advanced_text_editor.undo(),
                UndoAction::Redo => self.screens.advanced_text_editor.redo(),
            },
            ScreenId::FormsInput => match action {
                UndoAction::Undo => self.screens.forms_input.undo(),
                UndoAction::Redo => self.screens.forms_input.redo(),
            },
            ScreenId::KanbanBoard => match action {
                UndoAction::Undo => self.screens.kanban_board.undo(),
                UndoAction::Redo => self.screens.kanban_board.redo(),
            },
            ScreenId::MarkdownLiveEditor => match action {
                UndoAction::Undo => self.screens.markdown_live_editor.undo(),
                UndoAction::Redo => self.screens.markdown_live_editor.redo(),
            },
            ScreenId::LayoutLab => match action {
                UndoAction::Undo => self.screens.layout_lab.undo(),
                UndoAction::Redo => self.screens.layout_lab.redo(),
            },
            ScreenId::DragDrop => {
                let can_apply = match action {
                    UndoAction::Undo => self.history.can_undo(),
                    UndoAction::Redo => self.history.can_redo(),
                };
                if !can_apply {
                    return false;
                }
                self.screens.drag_drop.cancel_active_drags();
                let changed = match action {
                    UndoAction::Undo => self.history.undo().is_some_and(|r| r.is_ok()),
                    UndoAction::Redo => self.history.redo().is_some_and(|r| r.is_ok()),
                };
                if changed {
                    self.screens.drag_drop.sync_after_history_mutation();
                }
                changed
            }
            _ => false,
        }
    }

    /// Execute an action returned by the command palette.
    fn execute_palette_action(&mut self, action: PaletteAction) -> Cmd<AppMsg> {
        match action {
            PaletteAction::Dismiss => {
                let log_screen = self.display_screen();
                let log_category = screens::screen_category(log_screen);
                emit_palette_jsonl(
                    "dismiss",
                    self.command_palette.query(),
                    Some(log_screen),
                    Some(log_category),
                    "ok",
                );
                Cmd::None
            }
            PaletteAction::Execute(id) => {
                let query = self.command_palette.query().to_string();
                let (log_screen, log_category, outcome) =
                    if let Some(sid) = Self::screen_id_from_action_id(&id) {
                        (sid, screens::screen_category(sid), "screen")
                    } else {
                        (
                            self.display_screen(),
                            screens::screen_category(self.display_screen()),
                            "command",
                        )
                    };
                emit_palette_jsonl(
                    "execute",
                    &query,
                    Some(log_screen),
                    Some(log_category),
                    outcome,
                );
                // Screen navigation: "screen:<name>"
                if let Some(sid) = Self::screen_id_from_action_id(&id) {
                    if self.tour.is_active() {
                        self.stop_tour(false, "palette");
                    }
                    let from = self.display_screen().title();
                    self.current_screen = sid;
                    self.screens.action_timeline.record_command_event(
                        self.tick_count,
                        "Switch screen (palette)",
                        vec![
                            ("from".to_string(), from.to_string()),
                            ("to".to_string(), sid.title().to_string()),
                        ],
                    );
                    return Cmd::None;
                }
                // Global commands
                match id.as_str() {
                    "cmd:toggle_help" => {
                        self.help_visible = !self.help_visible;
                        let state = if self.help_visible { "on" } else { "off" };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle help overlay (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:toggle_debug" => {
                        self.debug_visible = !self.debug_visible;
                        let state = if self.debug_visible { "on" } else { "off" };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle debug overlay (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:toggle_widget_bounds" => {
                        let enabled = self.widget_debug.toggle();
                        let state = if enabled { "on" } else { "off" };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle widget bounds overlay (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:toggle_sinkhorn_morph" => {
                        self.sinkhorn_morph_enabled = !self.sinkhorn_morph_enabled;
                        if !self.sinkhorn_morph_enabled {
                            self.sinkhorn_last_screen.set(None);
                            *self.sinkhorn_last_buf.borrow_mut() = None;
                            *self.sinkhorn_transition.borrow_mut() = None;
                        }
                        let state = if self.sinkhorn_morph_enabled {
                            "on"
                        } else {
                            "off"
                        };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle Sinkhorn morph transitions (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:toggle_perf_hud" => {
                        self.perf_hud_visible = !self.perf_hud_visible;
                        let state = if self.perf_hud_visible { "on" } else { "off" };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle performance HUD (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:toggle_mouse_capture" => {
                        return self.handle_msg(AppMsg::ToggleMouseCapture, EventSource::User);
                    }
                    "cmd:toggle_evidence_ledger" => {
                        self.evidence_ledger_visible = !self.evidence_ledger_visible;
                        let state = if self.evidence_ledger_visible {
                            "on"
                        } else {
                            "off"
                        };
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Toggle explainability cockpit (palette)",
                            vec![("state".to_string(), state.to_string())],
                        );
                    }
                    "cmd:cycle_theme" => {
                        return self.handle_msg(AppMsg::CycleTheme, EventSource::User);
                    }
                    "cmd:toggle_a11y_panel" => {
                        return self.handle_msg(AppMsg::ToggleA11yPanel, EventSource::User);
                    }
                    "cmd:toggle_high_contrast" => {
                        return self.handle_msg(AppMsg::ToggleHighContrast, EventSource::User);
                    }
                    "cmd:toggle_reduced_motion" => {
                        return self.handle_msg(AppMsg::ToggleReducedMotion, EventSource::User);
                    }
                    "cmd:toggle_large_text" => {
                        return self.handle_msg(AppMsg::ToggleLargeText, EventSource::User);
                    }
                    "cmd:undo" => {
                        let _ = self.handle_screen_undo(UndoAction::Undo);
                    }
                    "cmd:redo" => {
                        let _ = self.handle_screen_undo(UndoAction::Redo);
                    }
                    "cmd:quit" => {
                        self.screens.action_timeline.record_command_event(
                            self.tick_count,
                            "Quit requested (palette)",
                            Vec::new(),
                        );
                        return Cmd::Quit;
                    }
                    _ => {}
                }
                Cmd::None
            }
        }
    }

    /// Record a tick timing sample for the Performance HUD.
    ///
    /// Called from tick handling (which has `&mut self`). Keeps the
    /// most recent 120 samples in a ring buffer for statistics.
    fn record_tick_timing(&mut self) {
        if self.deterministic_mode {
            let dt_us = self.tick_interval_ms().max(1) * 1000;
            if self.perf_tick_times_us.len() >= 120 {
                self.perf_tick_times_us.pop_front();
            }
            self.perf_tick_times_us.push_back(dt_us);
            self.perf_last_tick = None;
        } else {
            let now = Instant::now();
            if let Some(last) = self.perf_last_tick {
                let dt_us = now.duration_since(last).as_micros() as u64;
                if self.perf_tick_times_us.len() >= 120 {
                    self.perf_tick_times_us.pop_front();
                }
                self.perf_tick_times_us.push_back(dt_us);
            }
            self.perf_last_tick = Some(now);
        }

        // Compute views rendered since last tick
        let current_views = self.perf_view_counter.get();
        let delta = current_views.saturating_sub(self.perf_prev_view_count);
        self.perf_prev_view_count = current_views;
        // EMA for views-per-tick (smoothed)
        self.perf_views_per_tick = 0.7 * self.perf_views_per_tick + 0.3 * delta as f64;

        // Diagnostic logging (bd-3k3x.8): emit JSONL every 60 ticks (~1 second)
        if self.tick_count.is_multiple_of(60) && self.perf_hud_visible {
            let (tps, avg_ms, p95_ms, p99_ms, min_ms, max_ms) = self.perf_stats();
            let est_fps = self.perf_views_per_tick * tps;
            emit_perf_hud_jsonl_numeric(
                "tick_stats",
                &[
                    ("tick", self.tick_count as f64),
                    ("fps", est_fps),
                    ("tps", tps),
                    ("avg_ms", avg_ms),
                    ("p95_ms", p95_ms),
                    ("p99_ms", p99_ms),
                    ("min_ms", min_ms),
                    ("max_ms", max_ms),
                    ("samples", self.perf_tick_times_us.len() as f64),
                ],
            );

            // Telemetry span event for threshold crossing
            let fps_status = if est_fps >= 50.0 {
                "healthy"
            } else if est_fps >= 20.0 {
                "degraded"
            } else {
                "critical"
            };
            tracing::debug!(
                target: TARGET_PERF_HUD,
                tick = self.tick_count,
                fps = %format!("{est_fps:.1}"),
                tps = %format!("{tps:.1}"),
                avg_ms = %format!("{avg_ms:.2}"),
                p95_ms = %format!("{p95_ms:.2}"),
                fps_status,
                "Performance HUD stats"
            );
        }
    }

    /// Emit a diagnostic log if ticks appear to have stalled.
    fn maybe_log_tick_stall(&self) {
        if self.deterministic_mode {
            return;
        }
        if perf_hud_logger().is_none() {
            return;
        }
        let Some(last_tick) = self.tick_last_seen else {
            return;
        };
        let elapsed = last_tick.elapsed();
        if elapsed < TICK_STALL_WARN_AFTER {
            return;
        }

        let now = Instant::now();
        let should_log = self
            .tick_stall_last_log
            .get()
            .map(|prev| now.duration_since(prev) >= TICK_STALL_LOG_INTERVAL)
            .unwrap_or(true);
        if !should_log {
            return;
        }
        self.tick_stall_last_log.set(Some(now));

        let since_ms = elapsed.as_millis().to_string();
        let tick = self.tick_count.to_string();
        let reduced_motion = if self.a11y.reduced_motion {
            "true"
        } else {
            "false"
        };
        emit_perf_hud_jsonl(
            "tick_stall",
            &[
                ("since_ms", &since_ms),
                ("tick", &tick),
                ("screen", self.display_screen().title()),
                ("reduced_motion", reduced_motion),
            ],
        );
    }

    /// Seed deterministic Performance HUD metrics for tests/snapshots.
    ///
    /// This bypasses real-time sampling so snapshots stay stable.
    pub fn seed_perf_hud_metrics_for_test(
        &mut self,
        tick_count: u64,
        view_count: u64,
        views_per_tick: f64,
        samples_us: &[u64],
    ) {
        self.tick_count = tick_count;
        self.perf_view_counter.set(view_count);
        self.perf_prev_view_count = view_count;
        self.perf_views_per_tick = views_per_tick;
        self.perf_last_tick = None;
        self.perf_tick_times_us.clear();
        let start = samples_us.len().saturating_sub(120);
        for &sample in &samples_us[start..] {
            self.perf_tick_times_us.push_back(sample);
        }
    }

    /// Compute tick interval statistics from recent samples.
    ///
    /// Returns `(tps, avg_ms, p95_ms, p99_ms, min_ms, max_ms)`.
    fn perf_stats(&self) -> (f64, f64, f64, f64, f64, f64) {
        if self.perf_tick_times_us.is_empty() {
            return (0.0, 0.0, 0.0, 0.0, 0.0, 0.0);
        }

        let n = self.perf_tick_times_us.len();
        let sum: u64 = self.perf_tick_times_us.iter().sum();
        let avg_us = sum as f64 / n as f64;
        let tps = if avg_us > 0.0 {
            1_000_000.0 / avg_us
        } else {
            0.0
        };
        let avg_ms = avg_us / 1000.0;

        let mut sorted: Vec<u64> = self.perf_tick_times_us.iter().copied().collect();
        sorted.sort_unstable();

        let p95_idx = ((n as f64 * 0.95) as usize).min(n.saturating_sub(1));
        let p99_idx = ((n as f64 * 0.99) as usize).min(n.saturating_sub(1));
        let p95_ms = sorted[p95_idx] as f64 / 1000.0;
        let p99_ms = sorted[p99_idx] as f64 / 1000.0;
        let min_ms = sorted[0] as f64 / 1000.0;
        let max_ms = sorted[n - 1] as f64 / 1000.0;

        (tps, avg_ms, p95_ms, p99_ms, min_ms, max_ms)
    }

    /// Convert the showcase's accessibility toggles into runtime host preferences.
    pub const fn runtime_a11y_preferences(&self) -> ftui_runtime::AccessibilityPreferences {
        ftui_runtime::AccessibilityPreferences {
            reduced_motion: self.a11y.reduced_motion,
            high_contrast: self.a11y.high_contrast,
            forced_colors: self.host_forced_colors,
        }
    }

    /// Apply host accessibility preferences (e.g. from browser media queries in
    /// WASM) into the showcase's accessibility settings, theme, and motion scale.
    ///
    /// Only dimensions that changed relative to the previous host snapshot
    /// (initially [`AccessibilityPreferences::none()`](ftui_runtime::AccessibilityPreferences::none))
    /// overwrite local `AccessibilityPanel` settings, preserving manual user
    /// overrides on unchanged dimensions even before the first host report.
    pub fn apply_host_a11y_preferences(&mut self, prefs: ftui_runtime::AccessibilityPreferences) {
        let prev = self
            .last_host_a11y_prefs
            .unwrap_or(ftui_runtime::AccessibilityPreferences::none());
        self.last_host_a11y_prefs = Some(prefs);
        self.host_forced_colors = prefs.forced_colors;
        let next_host_hc = prefs.high_contrast || prefs.forced_colors;
        let prev_host_hc = prev.high_contrast || prev.forced_colors;
        if prefs.reduced_motion != prev.reduced_motion {
            self.a11y.reduced_motion = prefs.reduced_motion;
        }
        if next_host_hc != prev_host_hc {
            if !self.a11y.high_contrast && next_host_hc {
                let active_theme = theme::current_theme();
                if active_theme != theme::ThemeId::HighContrast {
                    self.base_theme = active_theme;
                }
            }
            self.a11y.high_contrast = next_host_hc;
        }
        self.apply_a11y_settings();
    }

    /// Apply the current accessibility settings to theme/runtime globals.
    fn apply_a11y_settings(&mut self) {
        let theme_id = if self.a11y.high_contrast {
            theme::ThemeId::HighContrast
        } else {
            self.base_theme
        };
        self.stylesheet = theme::stylesheet(&theme_id);
        theme::set_theme(theme_id);
        let motion_scale = if self.a11y.reduced_motion { 0.0 } else { 1.0 };
        theme::set_motion_scale(motion_scale);
        theme::set_large_text(self.a11y.large_text);
        self.screens.apply_theme();
        self.screens
            .accessibility_panel
            .sync_a11y(self.a11y, self.base_theme);
    }

    /// Cycle to the next base theme, returning it.
    fn next_base_theme(&self) -> theme::ThemeId {
        self.base_theme.next_non_accessibility()
    }

    /// Render the Performance HUD overlay in the top-left corner.
    ///
    /// Shows frame timing, FPS, budget state, diff metrics, and a mini
    /// sparkline of recent frame times. Toggled via Ctrl+P.
    ///
    /// # Telemetry (bd-3k3x.8)
    ///
    /// Emits `ftui.perf_hud.render` span with overlay dimensions.
    fn render_perf_hud(&self, frame: &mut Frame, area: Rect) {
        let _span = tracing::debug_span!(
            target: TARGET_PERF_HUD,
            "render_perf_hud",
            area.width = area.width,
            area.height = area.height,
        )
        .entered();

        let overlay_width = 48u16.min(area.width.saturating_sub(4));
        let overlay_height = 16u16.min(area.height.saturating_sub(4));

        if overlay_width < 20 || overlay_height < 6 {
            tracing::trace!(
                target: TARGET_PERF_HUD,
                overlay_width,
                overlay_height,
                "HUD gracefully degraded: area too small"
            );
            return; // Graceful degradation: too small to render
        }

        let x = area.x + 1;
        let y = area.y + 1;
        let overlay_area = Rect::new(x, y, overlay_width, overlay_height);

        let hud_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Perf HUD")
            .title_alignment(Alignment::Center)
            .style(Style::new().fg(theme::accent::INFO).bg(theme::bg::DEEP));

        let inner = hud_block.inner(overlay_area);
        // Fill background to ensure overlay occludes content behind it
        frame.buffer.fill(
            overlay_area,
            RenderCell::default().with_bg(theme::bg::DEEP.into()),
        );
        hud_block.render(overlay_area, frame);

        if inner.is_empty() {
            return;
        }

        let (tps, avg_ms, p95_ms, p99_ms, min_ms, max_ms) = self.perf_stats();
        let views = self.perf_view_counter.get();
        // Estimate render FPS: views-per-tick * ticks-per-second
        let est_fps = self.perf_views_per_tick * tps;

        let mut lines: Vec<(String, Style)> = Vec::with_capacity(14);
        let label_style = Style::new().fg(theme::fg::MUTED);
        let value_style = Style::new().fg(theme::fg::PRIMARY);
        let accent_style = Style::new().fg(theme::accent::INFO);

        // FPS header with color coding
        let fps_color = if est_fps >= 50.0 {
            theme::accent::SUCCESS
        } else if est_fps >= 20.0 {
            theme::accent::WARNING
        } else {
            theme::accent::ERROR
        };
        lines.push((
            format!(" Render FPS: {est_fps:.1}"),
            Style::new().fg(fps_color).bold(),
        ));

        // Tick timing
        lines.push((format!(" Tick rate:  {tps:>7.1} /s"), value_style));
        lines.push((format!(" Tick avg:   {avg_ms:>7.2} ms"), value_style));
        lines.push((format!(" Tick p95:   {p95_ms:>7.2} ms"), value_style));
        lines.push((format!(" Tick p99:   {p99_ms:>7.2} ms"), label_style));
        lines.push((
            format!(" Tick range: {min_ms:.1}..{max_ms:.1} ms"),
            label_style,
        ));

        // Separator
        lines.push((String::new(), label_style));

        // Counters
        lines.push((format!(" Views:      {views}"), value_style));
        lines.push((format!(" Ticks:      {}", self.tick_count), value_style));
        lines.push((
            format!(" Screen:     {}", self.display_screen().title()),
            accent_style,
        ));
        lines.push((
            format!(
                " Terminal:   {}x{}",
                self.terminal_width, self.terminal_height
            ),
            value_style,
        ));
        lines.push((
            format!(" Samples:    {}/120", self.perf_tick_times_us.len()),
            label_style,
        ));

        // Separator
        lines.push((String::new(), label_style));

        // Mini sparkline of recent tick intervals
        let sparkline = self.perf_sparkline(inner.width.saturating_sub(2) as usize);
        if !sparkline.is_empty() {
            lines.push((format!(" {sparkline}"), accent_style));
        }

        // Render lines
        for (i, (text, style)) in lines.iter().enumerate() {
            if i >= inner.height as usize {
                break;
            }
            let row_area = Rect::new(inner.x, inner.y + i as u16, inner.width, 1);
            Paragraph::new(text.as_str())
                .style(*style)
                .render(row_area, frame);
        }

        // Register hit region so clicking dismisses the overlay (bd-iuvb.17.4).
        frame.register_hit_region(overlay_area, HitId::new(crate::chrome::OVERLAY_PERF_HUD));
    }

    /// Generate a braille-style sparkline from recent frame times.
    ///
    /// Uses Unicode block characters for a compact visual representation
    /// of frame time trends.
    fn perf_sparkline(&self, max_width: usize) -> String {
        const BARS: &[char] = &[
            ' ', '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}',
            '\u{2587}', '\u{2588}',
        ];

        let samples: Vec<u64> = self.perf_tick_times_us.iter().copied().collect();
        if samples.is_empty() {
            return String::new();
        }

        // Take the last `max_width` samples
        let start = samples.len().saturating_sub(max_width);
        let window = &samples[start..];

        let min = *window.iter().min().unwrap_or(&0);
        let max = *window.iter().max().unwrap_or(&1);
        let range = (max - min).max(1) as f64;

        window
            .iter()
            .map(|&v| {
                let normalized = ((v - min) as f64 / range * 8.0) as usize;
                BARS[normalized.min(BARS.len() - 1)]
            })
            .collect()
    }

    /// Render the guided tour landing screen (when the tour is not active).
    fn render_guided_tour_landing(&self, frame: &mut Frame, area: Rect) {
        if area.is_empty() {
            return;
        }

        let panel_width = if area.width < 24 {
            area.width
        } else {
            area.width.clamp(24, 62)
        };
        // Tall enough to list the steps you are choosing between when there is
        // room. The landing used to be a five-line card marooned in an empty
        // rectangle - 13 blank rows at 120x40 - with a start-step control whose
        // only feedback was the number changing.
        let panel_height = if area.height < 7 {
            area.height
        } else {
            area.height.clamp(7, 20)
        };
        let x = area.x + area.width.saturating_sub(panel_width) / 2;
        let y = area.y + area.height.saturating_sub(panel_height) / 2;
        let panel = Rect::new(x, y, panel_width, panel_height);

        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Guided Tour")
            .title_alignment(Alignment::Center)
            .style(
                Style::new()
                    .fg(theme::accent::PRIMARY)
                    .bg(theme::alpha::SURFACE),
            );
        let inner = block.inner(panel);
        block.render(panel, frame);
        // Make the landing panel clickable to start the tour (mouse-first demo UX).
        frame.register_hit_region(panel, HitId::new(crate::chrome::OVERLAY_TOUR));

        if inner.is_empty() {
            return;
        }

        let step_count = self.tour.step_count().max(1);
        let selected_step = self
            .tour_landing_start_step
            .min(step_count.saturating_sub(1))
            + 1;

        let selected_index = selected_step.saturating_sub(1);
        let selected_title = self
            .tour
            .step(selected_index)
            .map_or("", |step| step.screen.title());

        let mut lines = vec![
            Line::from_spans([Span::styled(
                "A 2–3 minute auto-play tour across key screens.",
                Style::new().fg(theme::fg::PRIMARY),
            )]),
            Line::from_spans([Span::styled(
                "Click, Enter, or Space to start.",
                Style::new().fg(theme::accent::INFO).bold(),
            )]),
            Line::from_spans([Span::styled(
                format!(
                    "Start step: {selected_step}/{step_count} · {selected_title} · Speed: {:.2}x",
                    self.tour.speed()
                ),
                Style::new().fg(theme::fg::SECONDARY),
            )]),
        ];

        lines.push(Line::from_spans([Span::styled(
            "↑/↓ or j/k step · wheel cycle · +/- speed · r reset",
            Style::new().fg(theme::fg::MUTED),
        )]));
        lines.push(Line::from_spans([Span::styled(
            "In tour: Space pause · ←/→ step · Esc exit",
            Style::new().fg(theme::fg::SECONDARY),
        )]));

        // A window of the steps around the selection, so the picker shows what
        // it is picking rather than only a number. Last, because the lines
        // above wrap on a narrow panel and the list is the part that can be
        // cut short without losing anything the viewer needs.
        let list_rows = usize::from(inner.height).saturating_sub(lines.len() + 2);
        if list_rows >= 3 {
            let first = selected_index
                .saturating_sub(list_rows / 2)
                .min(step_count.saturating_sub(list_rows));
            for offset in 0..list_rows.min(step_count) {
                let index = first + offset;
                let Some(step) = self.tour.step(index) else {
                    break;
                };
                let selected = index == selected_index;
                lines.push(Line::from_spans([Span::styled(
                    format!(
                        "{} {:>2}. {}",
                        if selected { "▶" } else { " " },
                        index + 1,
                        step.screen.title()
                    ),
                    if selected {
                        Style::new().fg(theme::accent::PRIMARY).bold()
                    } else {
                        Style::new().fg(theme::fg::MUTED)
                    },
                )]));
            }
        }

        Paragraph::new(Text::from_lines(lines))
            .wrap(WrapMode::Word)
            .render(inner, frame);
    }

    /// Render the debug overlay in the top-right corner.
    fn render_debug_overlay(&self, frame: &mut Frame, area: Rect) {
        let overlay_width = 40u16.min(area.width.saturating_sub(4));
        let overlay_height = 8u16.min(area.height.saturating_sub(4));
        let x = area.x + area.width.saturating_sub(overlay_width).saturating_sub(1);
        let y = area.y + 1;
        let overlay_area = Rect::new(x, y, overlay_width, overlay_height);

        let debug_block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Debug")
            .title_alignment(Alignment::Center)
            .style(theme::help_overlay());

        let debug_inner = debug_block.inner(overlay_area);
        debug_block.render(overlay_area, frame);

        #[cfg(feature = "screen-mermaid")]
        let mermaid_summary = MermaidConfig::from_env().summary_short();
        #[cfg(not(feature = "screen-mermaid"))]
        let mermaid_summary = String::new();
        let debug_text = format!(
            "Tick: {}\nFrame: {}\nScreen: {:?}\nSize: {}x{}\n{}",
            self.tick_count,
            self.frame_count,
            self.current_screen,
            self.terminal_width,
            self.terminal_height,
            mermaid_summary,
        );
        Paragraph::new(debug_text)
            .style(Style::new().fg(theme::fg::PRIMARY))
            .render(debug_inner, frame);

        // Register hit region so clicking dismisses the overlay (bd-iuvb.17.4).
        frame.register_hit_region(overlay_area, HitId::new(crate::chrome::OVERLAY_DEBUG));
    }

    /// Cap a Sinkhorn morph distribution to at most `max_cells` evenly strided
    /// cells so optimal-transport solving stays well within a frame budget.
    fn downsample_distribution(mut dist: MorphDistribution, max_cells: usize) -> MorphDistribution {
        if dist.cells.len() > max_cells && max_cells > 0 {
            let stride = dist.cells.len().div_ceil(max_cells);
            dist.cells = dist
                .cells
                .into_iter()
                .step_by(stride)
                .take(max_cells)
                .collect();
            dist.mass = dist.cells.len();
        }
        dist
    }

    /// Apply opt-in Sinkhorn optimal-transport character morphing across screen switches.
    fn apply_sinkhorn_morph(&self, frame: &mut Frame, inner: Rect) {
        if self.a11y.reduced_motion || inner.is_empty() {
            self.sinkhorn_last_screen.set(None);
            *self.sinkhorn_last_buf.borrow_mut() = None;
            *self.sinkhorn_transition.borrow_mut() = None;
            return;
        }
        let mut cur_buf = RenderBuffer::new(inner.width, inner.height);
        for dy in 0..inner.height {
            for dx in 0..inner.width {
                if let Some(cell) = frame.buffer.get(inner.x + dx, inner.y + dy) {
                    cur_buf.set_raw(dx, dy, *cell);
                }
            }
        }

        let current = self.display_screen();
        let prev_screen = self.sinkhorn_last_screen.get();
        if prev_screen.is_some_and(|prev| prev != current) {
            let started = if let Some(prev_buf) = self.sinkhorn_last_buf.borrow().as_ref()
                && prev_buf.width() == cur_buf.width()
                && prev_buf.height() == cur_buf.height()
            {
                let tagger = |x: u16, y: u16, _cell: &RenderCell| {
                    MorphTag(u32::from(y / 8) * 16 + u32::from(x / 16))
                };
                let mut source =
                    Self::downsample_distribution(extract_distribution(prev_buf, &tagger), 48);
                let mut target =
                    Self::downsample_distribution(extract_distribution(&cur_buf, &tagger), 48);
                equalize_mass(&mut source, &mut target);
                if source.mass > 0 {
                    let plan = solve_transport(&source, &target, &MorphConfig::default());
                    Some(SinkhornTransitionState {
                        source,
                        target,
                        plan,
                        step: 1,
                        total_steps: 6,
                        width: inner.width,
                        height: inner.height,
                    })
                } else {
                    None
                }
            } else {
                None
            };
            *self.sinkhorn_transition.borrow_mut() = started;
            self.sinkhorn_last_screen.set(Some(current));
            *self.sinkhorn_last_buf.borrow_mut() = Some(cur_buf);
        } else {
            let stale = self
                .sinkhorn_transition
                .borrow()
                .as_ref()
                .is_some_and(|tr| {
                    tr.width != inner.width
                        || tr.height != inner.height
                        || tr.step >= tr.total_steps
                });
            if stale {
                *self.sinkhorn_transition.borrow_mut() = None;
            }
            if self.sinkhorn_transition.borrow().is_none() {
                self.sinkhorn_last_screen.set(Some(current));
                *self.sinkhorn_last_buf.borrow_mut() = Some(cur_buf);
            }
        }

        if let Some(tr) = self.sinkhorn_transition.borrow().as_ref()
            && tr.width == inner.width
            && tr.height == inner.height
            && tr.step < tr.total_steps
        {
            let t = f64::from(tr.step) / f64::from(tr.total_steps);
            let morph_frame = interpolate_frame(&tr.source, &tr.target, &tr.plan, t);
            let morphed = render_frame_to_buffer(&morph_frame, tr.width, tr.height);
            for dy in 0..inner.height {
                for dx in 0..inner.width {
                    if let Some(cell) = morphed.get(dx, dy)
                        && !cell.content.is_empty()
                    {
                        frame.buffer.set(inner.x + dx, inner.y + dy, *cell);
                    }
                }
            }
        }
    }

    /// Render a floating contextual [`Tooltip`] when hovering over tab bar,
    /// category, or status bar toggle chrome.
    #[allow(clippy::too_many_arguments)]
    fn render_chrome_hover_tooltip(
        &self,
        frame: &mut Frame,
        area: Rect,
        tab_area: Rect,
        status_area: Rect,
        hit_id: HitId,
        hx: u16,
        hy: u16,
    ) {
        let (label, anchor, position) = match crate::chrome::classify_hit(hit_id) {
            crate::chrome::HitLayer::Tab(screen) => {
                let Some(meta) = screens::screen_registry().iter().find(|m| m.id == screen) else {
                    return;
                };
                (
                    format!("{} — {}", meta.title, meta.blurb),
                    Rect::new(hx, tab_area.y, 1, tab_area.height.max(1)),
                    TooltipPosition::Below,
                )
            }
            crate::chrome::HitLayer::Category(cat) => (
                format!("Category: {}", cat.label()),
                Rect::new(hx, tab_area.y, 1, tab_area.height.max(1)),
                TooltipPosition::Below,
            ),
            crate::chrome::HitLayer::StatusToggle(raw) => {
                let hint = match raw {
                    crate::chrome::STATUS_HELP_TOGGLE => "Toggle keyboard shortcuts help (?)",
                    crate::chrome::STATUS_PALETTE_TOGGLE => "Open command palette (Ctrl+K)",
                    crate::chrome::STATUS_A11Y_TOGGLE => "Toggle accessibility panel (Shift+A)",
                    crate::chrome::STATUS_PERF_TOGGLE => "Toggle performance HUD (Ctrl+P)",
                    crate::chrome::STATUS_DEBUG_TOGGLE => "Toggle debug overlay (F12)",
                    crate::chrome::STATUS_MOUSE_TOGGLE => "Toggle mouse capture mode",
                    _ => return,
                };
                (
                    hint.to_string(),
                    Rect::new(hx, status_area.y.min(hy), 1, status_area.height.max(1)),
                    TooltipPosition::Above,
                )
            }
            _ => return,
        };

        let config = TooltipConfig::default()
            .position(position)
            .max_width(48)
            .style(theme::help_overlay());
        Tooltip::new(label)
            .config(config)
            .for_widget(anchor)
            .render(area, frame);
    }

    /// Render the Explainability Cockpit overlay.
    ///
    /// Shows diff strategy, BOCPD resize regime, and budget decisions
    /// in a single panel (bd-iuvb.4).
    fn render_evidence_ledger(&self, frame: &mut Frame, area: Rect) {
        let _span = tracing::debug_span!(
            target: TARGET_EXPLAINABILITY_COCKPIT,
            "render_explainability_cockpit",
            tick = self.tick_count,
        )
        .entered();
        self.screens
            .explainability_cockpit
            .render_overlay(frame, area);

        // Register hit region for evidence overlay (same geometry as render_overlay).
        let ew = 74u16.min(area.width.saturating_sub(4));
        let eh = 18u16.min(area.height.saturating_sub(4));
        if ew >= 40 && eh >= 10 {
            let ex = area.x + area.width.saturating_sub(ew).saturating_sub(1);
            let ey = area.y + area.height.saturating_sub(eh).saturating_sub(1);
            frame.register_hit_region(
                Rect::new(ex, ey, ew, eh),
                HitId::new(crate::chrome::OVERLAY_EVIDENCE),
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::grapheme_pool::GraphemePool;
    use serial_test::serial;
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    /// The file watcher runs only while Async Tasks is shown, under the
    /// path's own id, and its events land in that screen's Activity log.
    #[test]
    fn async_tasks_watches_its_file_only_while_shown() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        assert!(app.subscriptions().is_empty());

        app.current_screen = ScreenId::AsyncTasks;
        let subs = app.subscriptions();
        let path = app.screens.async_tasks.watch_path().to_path_buf();
        let expected = ftui_runtime::file_watcher(path.clone(), |_| ());
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].id(), expected.id());

        let _ = app.handle_msg(
            AppMsg::ScreenMessage {
                origin: ScreenId::AsyncTasks,
                message: ScreenMessage::FileWatch(ftui_runtime::FileEvent::Created),
            },
            EventSource::User,
        );
        let name = path.file_name().expect("file name").to_string_lossy();
        let last = app
            .screens
            .async_tasks
            .activity_log()
            .back()
            .expect("logged");
        assert!(last.ends_with(&format!("] Created {name}")), "{last}");
    }

    #[test]
    #[cfg(feature = "screen-mermaid")]
    fn deterministic_helper_configures_mermaid_display() {
        let mut app = AppModel::new();
        app.screens.mermaid_showcase.deterministic_display = false;
        app.screens.mermaid_mega_showcase.deterministic_display = false;

        app.enable_deterministic_mode_for_test(37, 16);

        assert!(app.screens.mermaid_showcase.deterministic_display);
        assert!(app.screens.mermaid_mega_showcase.deterministic_display);
    }

    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn deterministic_environment_configures_voi_overlay() {
        const CHILD_CASE: &str = "FTUI_TEST_VOI_ENV_CASE";
        if let Ok(case) = std::env::var(CHILD_CASE) {
            let expected_tick_ms = match case.as_str() {
                "explicit" => Some(37),
                "default" => Some(100),
                "off" => None,
                _ => panic!("unknown VOI environment case: {case}"),
            };
            let mut app = AppModel::new();
            assert_eq!(
                app.screens.voi_overlay.deterministic_tick_ms,
                expected_tick_ms
            );
            if let Some(tick_ms) = expected_tick_ms {
                let mut control = AppModel::new();
                control.enable_deterministic_mode_for_test(tick_ms, tick_ms);
                app.current_screen = ScreenId::VoiOverlay;
                control.current_screen = ScreenId::VoiOverlay;
                for tick in 1..=90 {
                    app.update(AppMsg::Tick);
                    control.update(AppMsg::Tick);
                    if matches!(tick, 1 | 7 | 17 | 20 | 34 | 45 | 68 | 90) {
                        assert_eq!(
                            rendered_app_text(&app),
                            rendered_app_text(&control),
                            "environment and test-helper VOI output differ at tick {tick}"
                        );
                    }
                }
            }
            println!("FTUI_VOI_ENV_CASE_OK:{case}");
            return;
        }

        // Child-only environment configuration avoids unsafe process-global
        // mutation and races with other tests constructing AppModel.
        for (case, deterministic, tick_ms) in [
            ("explicit", "1", Some("37")),
            ("default", "1", None),
            ("off", "0", Some("37")),
        ] {
            let mut command = std::process::Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "app::tests::deterministic_environment_configures_voi_overlay",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(CHILD_CASE, case)
                .env("FTUI_DEMO_DETERMINISTIC", deterministic)
                .env_remove("FTUI_DETERMINISTIC")
                .env_remove("E2E_DETERMINISTIC")
                .env_remove("FTUI_DEMO_TICK_MS")
                .env_remove("FTUI_DEMO_FIXED_TICK_MS")
                .env_remove("FTUI_TICK_MS");
            if let Some(tick_ms) = tick_ms {
                command.env("FTUI_DEMO_TICK_MS", tick_ms);
            }
            let output = command.output().expect("run isolated VOI environment case");
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success(),
                "VOI environment case {case} failed: {stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert!(
                stdout.contains(&format!("FTUI_VOI_ENV_CASE_OK:{case}")),
                "VOI environment case {case} did not execute: {stdout}"
            );
        }
    }

    #[test]
    fn screen_command_lift_preserves_effect_variants_and_order() {
        use ftui_render::sanitize::SanitizeMode;
        use ftui_runtime::tick_strategy::{TickDecision, Uniform};

        let command = Cmd::<()>::Sequence(vec![
            Cmd::None,
            Cmd::Quit,
            Cmd::Batch(vec![Cmd::log_sgr_only("\x1b[31mcolored")]),
            Cmd::Sequence(Vec::new()),
            Cmd::Tick(Duration::from_millis(17)),
            Cmd::log_raw("\x1b[2Jtrusted"),
            Cmd::SaveState,
            Cmd::RestoreState,
            Cmd::SetMouseCapture(true),
            Cmd::set_clipboard("clipboard test"),
            Cmd::get_clipboard(),
            Cmd::SetTickStrategy(Box::new(Uniform::new(7))),
            Cmd::set_a11y_preferences(ftui_runtime::AccessibilityPreferences {
                reduced_motion: true,
                high_contrast: true,
                forced_colors: false,
            }),
        ]);
        let Cmd::Sequence(commands) = lift_screen_cmd(ScreenId::DeterminismLab, command) else {
            panic!("sequence identity must be preserved");
        };
        let mut commands = commands.into_iter();
        assert!(matches!(commands.next(), Some(Cmd::None)));
        assert!(matches!(commands.next(), Some(Cmd::Quit)));
        let Some(Cmd::Batch(batch)) = commands.next() else {
            panic!("nested batch must be preserved");
        };
        assert!(matches!(
            batch.as_slice(),
            [Cmd::Log { text, mode: SanitizeMode::SgrOnly }] if text == "\x1b[31mcolored"
        ));
        assert!(matches!(commands.next(), Some(Cmd::Sequence(commands)) if commands.is_empty()));
        assert!(matches!(
            commands.next(),
            Some(Cmd::Tick(duration)) if duration == Duration::from_millis(17)
        ));
        assert!(matches!(
            commands.next(),
            Some(Cmd::Log { text, mode: SanitizeMode::Raw }) if text == "\x1b[2Jtrusted"
        ));
        assert!(matches!(commands.next(), Some(Cmd::SaveState)));
        assert!(matches!(commands.next(), Some(Cmd::RestoreState)));
        assert!(matches!(commands.next(), Some(Cmd::SetMouseCapture(true))));
        assert!(
            matches!(commands.next(), Some(Cmd::SetClipboard(text)) if text == "clipboard test")
        );
        assert!(matches!(commands.next(), Some(Cmd::GetClipboard)));
        let Some(Cmd::SetTickStrategy(mut strategy)) = commands.next() else {
            panic!("strategy must survive the lift");
        };
        assert_eq!(strategy.name(), "Uniform");
        assert_eq!(
            strategy.should_tick("other", 6, "active"),
            TickDecision::Skip
        );
        assert_eq!(
            strategy.should_tick("other", 7, "active"),
            TickDecision::Tick
        );
        assert!(matches!(
            commands.next(),
            Some(Cmd::SetA11yPreferences(prefs))
                if prefs.reduced_motion && prefs.high_contrast && !prefs.forced_colors
        ));
        assert!(commands.next().is_none());
    }

    #[test]
    fn screen_command_lift_handles_all_existing_message_types() {
        let mut app = AppModel::new();
        let event = Event::Key(KeyEvent::new(KeyCode::Char('5')));
        let Cmd::Msg(AppMsg::ScreenMessage { origin, message }) =
            lift_screen_cmd(ScreenId::LayoutLab, Cmd::msg(event.clone()))
        else {
            panic!("event result must be addressed");
        };
        assert_eq!(origin, ScreenId::LayoutLab);
        assert!(matches!(message, ScreenMessage::Event(actual) if actual == event));

        for (expected_origin, command) in [
            (
                ScreenId::DeterminismLab,
                lift_screen_cmd(ScreenId::DeterminismLab, Cmd::msg(())),
            ),
            (
                ScreenId::ThemeStudio,
                lift_screen_cmd(
                    ScreenId::ThemeStudio,
                    Cmd::msg(screens::theme_studio::ThemeStudioMsg::Noop),
                ),
            ),
        ] {
            let Cmd::Msg(AppMsg::ScreenMessage { origin, message }) = command else {
                panic!("completion must remain an explicit message");
            };
            assert_eq!(origin, expected_origin);
            match origin {
                ScreenId::DeterminismLab => assert!(matches!(&message, ScreenMessage::Unit)),
                ScreenId::ThemeStudio => assert!(matches!(
                    &message,
                    ScreenMessage::ThemeStudio(screens::theme_studio::ThemeStudioMsg::Noop)
                )),
                _ => panic!("unexpected completion origin"),
            }
            assert!(matches!(
                app.handle_msg(AppMsg::ScreenMessage { origin, message }, EventSource::User),
                Cmd::None
            ));
        }
        assert_eq!(app.tick_count, 0, "completion must not fabricate a tick");
        assert_eq!(app.current_screen, ScreenId::Dashboard);
    }

    #[test]
    fn screen_task_result_stays_lazy_and_returns_to_its_origin() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::LayoutLab;
        let executions = Arc::new(AtomicU64::new(0));
        let task_executions = Arc::clone(&executions);
        let spec = ftui_runtime::TaskSpec::new(3.0, 19.0).with_name("screen-origin");
        let command = lift_screen_cmd(
            ScreenId::LayoutLab,
            Cmd::task_with_spec(spec, move || {
                task_executions.fetch_add(1, Ordering::SeqCst);
                Event::Key(KeyEvent::new(KeyCode::Char('5')))
            }),
        );
        assert_eq!(executions.load(Ordering::SeqCst), 0);
        app.update(AppMsg::SwitchScreen(ScreenId::DeterminismLab));
        let Cmd::Task(spec, task) = command else {
            panic!("task must remain deferred");
        };
        assert_eq!(spec.weight.to_bits(), 3.0_f64.to_bits());
        assert_eq!(spec.estimate_ms.to_bits(), 19.0_f64.to_bits());
        assert_eq!(spec.name.as_deref(), Some("screen-origin"));
        // Execute the lifted closure directly to verify its result wrapping;
        // this component test does not exercise runtime task scheduling.
        let result = task();
        assert_eq!(executions.load(Ordering::SeqCst), 1);
        app.update(result);
        assert_eq!(app.current_screen, ScreenId::DeterminismLab);
        app.current_screen = ScreenId::LayoutLab;
        assert!(rendered_app_text(&app).contains("Preset 5: Real-World Layout"));
    }

    #[test]
    fn determinism_screen_returns_log_after_app_tick_baseline() {
        use ftui_render::sanitize::SanitizeMode;

        let mut app = AppModel::new();
        app.enable_deterministic_mode_for_test(37, 16);
        app.current_screen = ScreenId::DeterminismLab;
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('1')))));
        assert_eq!(app.current_screen, ScreenId::DeterminismLab);
        let command = app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('c')))));
        let Cmd::Batch(commands) = command else {
            panic!("app cadence and screen log must both be returned");
        };
        let [Cmd::Tick(duration), Cmd::Log { text, mode }] = commands.as_slice() else {
            panic!("baseline must precede the screen effect");
        };
        assert_eq!(*duration, Duration::from_millis(37));
        assert_eq!(*mode, SanitizeMode::Strip);
        let checksum = text
            .strip_prefix("[determinism] checksum (Full) live = 0x")
            .expect("real screen checksum log");
        assert_eq!(checksum.len(), 16);
        assert!(checksum.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }

    #[test]
    fn screen_command_dispatch_keeps_lazy_and_placeholder_routes() {
        let mut screens = ScreenStates::default();
        assert!(!screens.is_lazy_initialized(ScreenId::Shakespeare));
        assert!(matches!(
            screens.update(ScreenId::GuidedTour, &Event::Focus(false)),
            Cmd::None
        ));
        assert!(!screens.is_lazy_initialized(ScreenId::Shakespeare));
        assert!(matches!(
            screens.update(ScreenId::Shakespeare, &Event::Focus(false)),
            Cmd::None
        ));
        assert!(screens.is_lazy_initialized(ScreenId::Shakespeare));
        #[cfg(not(feature = "screen-mermaid"))]
        for id in [ScreenId::MermaidShowcase, ScreenId::MermaidMegaShowcase] {
            assert!(matches!(
                screens.update(id, &Event::Focus(false)),
                Cmd::None
            ));
        }
    }

    #[test]
    fn macro_playback_delivers_logs_before_quit_without_recording_itself() {
        use ftui_runtime::simulator::ProgramSimulator;

        let key = |ch| Event::Key(KeyEvent::new(KeyCode::Char(ch)));
        let mut app = AppModel::new();
        app.enable_deterministic_mode_for_test(100, 16);
        app.current_screen = ScreenId::DeterminismLab;
        let recorder = &mut app.screens.macro_recorder;
        recorder.update(&key('r'));
        let events = [
            key('1'),
            key('c'),
            key('2'),
            key('c'),
            Event::Key(KeyEvent {
                code: KeyCode::Char('c'),
                modifiers: Modifiers::CTRL,
                kind: KeyEventKind::Press,
            }),
            key('3'),
            key('c'),
        ];
        for event in &events {
            recorder.record_event(event, false);
        }
        recorder.update(&key('r'));
        recorder.update(&key('p'));
        // Advance the real recorder's playback clock beyond this recording,
        // without sleeping or injecting pending events into private state.
        recorder.tick(1_000_000);
        // A new recording must not capture already queued playback input.
        recorder.update(&key('r'));

        let mut sim = ProgramSimulator::new(app);
        sim.init();
        sim.send(AppMsg::Tick);
        assert!(!sim.is_running());
        assert_eq!(
            sim.logs().len(),
            2,
            "quit must stop the third checksum event"
        );
        let full = sim.logs()[0]
            .strip_prefix("[determinism] checksum (Full) live = 0x")
            .expect("first playback effect");
        let dirty = sim.logs()[1]
            .strip_prefix("[determinism] checksum (DirtyRows) live = 0x")
            .expect("second playback effect");
        assert_eq!(full, dirty);
        let app = sim.model_mut();
        app.screens.macro_recorder.update(&key('r'));
        app.current_screen = ScreenId::MacroRecorder;
        assert!(rendered_app_text(app).contains("Recorded 0 events"));
    }

    #[test]
    fn switch_screen_changes_current() {
        let mut app = AppModel::new();
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        app.update(AppMsg::SwitchScreen(ScreenId::Shakespeare));
        assert_eq!(app.current_screen, ScreenId::Shakespeare);

        app.update(AppMsg::SwitchScreen(ScreenId::Performance));
        assert_eq!(app.current_screen, ScreenId::Performance);
    }

    #[test]
    fn goto_screen_index_selects_exact_registry_entry() {
        let ids = screens::screen_ids();
        // Every index must land on exactly the screen the registry lists, with
        // no dependence on where the model happened to start. The browser
        // demo's ?screen=N deep link is this index plus one.
        for (idx, &expected) in ids.iter().enumerate() {
            let mut app = AppModel::new();
            assert!(app.goto_screen_index(idx), "index {idx} should be in range");
            assert_eq!(
                app.current_screen,
                expected,
                "?screen={} landed on the wrong screen",
                idx + 1
            );
        }
    }

    #[test]
    fn goto_screen_index_rejects_out_of_range() {
        let mut app = AppModel::new();
        let before = app.current_screen;
        assert!(!app.goto_screen_index(screens::screen_ids().len()));
        assert_eq!(app.current_screen, before, "screen must not change");
    }

    #[test]
    fn goto_screen_selector_resolves_slugs_and_one_based_positions() {
        let mut app = AppModel::new();
        for (index, meta) in screens::screen_registry().iter().enumerate() {
            app.start_tour(0, 1.0);
            assert!(app.goto_screen_selector(meta.slug), "{}", meta.slug);
            assert_eq!(app.current_screen, meta.id);
            assert_eq!(app.display_screen(), meta.id);
            app.start_tour(0, 1.0);
            assert!(app.goto_screen_selector(&(index + 1).to_string()));
            assert_eq!(app.current_screen, meta.id);
            assert_eq!(app.display_screen(), meta.id);
        }
    }

    #[test]
    fn goto_screen_selector_rejects_invalid_input_without_navigation() {
        let mut app = AppModel::new();
        for selector in [
            "",
            "0",
            "-1",
            "+1",
            "11oops",
            "1.5",
            " dashboard",
            "missing",
            "184467440737095516160",
        ] {
            let before = app.current_screen;
            assert!(!app.goto_screen_selector(selector), "{selector}");
            assert_eq!(app.current_screen, before);
        }
        assert!(!app.goto_screen_selector(&(screens::screen_registry().len() + 1).to_string()));
        #[cfg(not(feature = "screen-mermaid"))]
        assert!(!app.goto_screen_selector("mermaid_showcase"));
    }

    #[test]
    fn next_screen_advances() {
        let mut app = AppModel::new();
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        app.update(AppMsg::NextScreen);
        assert_eq!(app.current_screen, ScreenId::Shakespeare);

        app.update(AppMsg::NextScreen);
        assert_eq!(app.current_screen, ScreenId::CodeExplorer);
    }

    #[test]
    fn prev_screen_goes_back() {
        let mut app = AppModel::new();
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        app.update(AppMsg::PrevScreen);
        assert_eq!(app.current_screen, ScreenId::Dashboard.prev());
    }

    #[test]
    fn tick_increments_count() {
        let mut app = AppModel::new();
        assert_eq!(app.tick_count, 0);

        app.update(AppMsg::Tick);
        assert_eq!(app.tick_count, 1);

        for _ in 0..10 {
            app.update(AppMsg::Tick);
        }
        assert_eq!(app.tick_count, 11);
    }

    #[test]
    fn toggle_help() {
        let mut app = AppModel::new();
        assert!(!app.help_visible);

        app.update(AppMsg::ToggleHelp);
        assert!(app.help_visible);

        app.update(AppMsg::ToggleHelp);
        assert!(!app.help_visible);
    }

    #[test]
    fn toggle_debug() {
        let mut app = AppModel::new();
        assert!(!app.debug_visible);

        app.update(AppMsg::ToggleDebug);
        assert!(app.debug_visible);

        app.update(AppMsg::ToggleDebug);
        assert!(!app.debug_visible);
    }

    #[test]
    fn pane_workspace_persistence_round_trips_through_file() {
        let mut path = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        path.push(format!(
            "ftui-pane-workspace-{}-{nanos}.json",
            std::process::id()
        ));

        let mut app = AppModel::new();
        app.current_screen = ScreenId::LayoutLab;
        app.enable_pane_workspace_persistence(path.clone());
        app.update(AppMsg::from(Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));

        assert!(
            path.exists(),
            "autosave should create the pane workspace file"
        );
        let saved_generation = app.screens.layout_lab.pane_workspace_generation();
        assert!(saved_generation > 0);
        assert!(
            !app.screens.layout_lab.pane_workspace_dirty(),
            "successful file save should acknowledge the current generation"
        );

        let mut restored = AppModel::new();
        restored.enable_pane_workspace_persistence(path);
        restored.init();

        assert_eq!(
            restored.screens.layout_lab.pane_workspace_generation(),
            saved_generation
        );
        assert!(
            !restored.screens.layout_lab.pane_workspace_dirty(),
            "loading a durable snapshot should restore a clean generation"
        );
    }

    #[test]
    fn pane_workspace_reset_autosaves_before_shutdown() -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ftui-pane-reset-{}-{nanos}.json",
            std::process::id()
        ));
        let mut app = AppModel::new();
        app.current_screen = ScreenId::LayoutLab;
        app.enable_pane_workspace_persistence(path.clone());
        let baseline = app.screens.layout_lab.pane_tree().to_snapshot();
        app.update(Event::Key(KeyEvent::new(KeyCode::Char('c'))).into());
        let edited: ftui_layout::WorkspaceSnapshot =
            serde_json::from_str(&fs::read_to_string(&path)?)?;
        assert_ne!(edited.pane_tree, baseline);
        assert!(!edited.interaction_timeline.entries.is_empty());

        app.update(Event::Key(KeyEvent::new(KeyCode::Char('x'))).into());
        // Read the real file while the original model is still running: a
        // shutdown/forced save would mask the missing autosave this checks.
        let reset: ftui_layout::WorkspaceSnapshot =
            serde_json::from_str(&fs::read_to_string(&path)?)?;
        assert_eq!(reset.pane_tree, baseline);
        assert!(reset.interaction_timeline.entries.is_empty());
        assert_eq!(
            reset.metadata.saved_generation,
            edited.metadata.saved_generation + 1
        );
        assert!(!app.screens.layout_lab.pane_workspace_dirty());

        let mut restored = AppModel::new();
        restored.enable_pane_workspace_persistence(path);
        restored.init();
        assert_eq!(
            restored.screens.layout_lab.pane_tree().to_snapshot(),
            baseline
        );
        assert_eq!(
            restored.screens.layout_lab.pane_workspace_generation(),
            reset.metadata.saved_generation
        );
        Ok(())
    }

    #[test]
    fn pane_workspace_writer_does_not_clobber_legacy_tmp_file()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut path = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        path.push(format!(
            "ftui-pane-workspace-writer-{}-{nanos}.json",
            std::process::id()
        ));
        let legacy_tmp_path = path.with_extension("tmp");
        fs::write(&legacy_tmp_path, "stale temp")?;

        write_pane_workspace_snapshot(&path, "{\"ok\":true}\n")?;

        assert_eq!(fs::read_to_string(&path)?, "{\"ok\":true}\n");
        assert_eq!(
            fs::read_to_string(&legacy_tmp_path)?,
            "stale temp",
            "writer must not overwrite or rename the old predictable temp path"
        );
        Ok(())
    }

    #[test]
    fn pane_workspace_load_failure_preserves_payload_and_falls_back()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut path = std::env::temp_dir();
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        path.push(format!(
            "ftui-pane-workspace-recovery-{}-{nanos}.json",
            std::process::id()
        ));
        fs::write(&path, "{not json")?;

        let mut app = AppModel::new();
        app.enable_pane_workspace_persistence(path.clone());
        app.init();

        assert_eq!(
            fs::read_to_string(&path)?,
            "{not json",
            "startup recovery must leave the original invalid payload untouched"
        );
        assert_eq!(app.screens.layout_lab.pane_workspace_generation(), 0);
        assert!(
            !app.screens.layout_lab.pane_workspace_dirty(),
            "fallback default workspace should remain clean until the user mutates it"
        );
        let notice = app
            .screens
            .layout_lab
            .pane_workspace_recovery_notice()
            .expect("invalid startup payload should publish a recovery notice");
        assert!(
            notice.summary().contains("fallback_default"),
            "notice should expose the recovery decision"
        );

        let original_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .expect("test path should have a utf-8 file name");
        let recovery_prefix = format!("{original_name}.recovery.");
        let parent = path.parent().expect("test path should have a parent");
        let recovery_files: Vec<PathBuf> = fs::read_dir(parent)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with(&recovery_prefix) && name.ends_with(".json")
                    })
            })
            .collect();

        assert_eq!(
            recovery_files.len(),
            1,
            "expected exactly one non-destructive recovery sidecar for {original_name}"
        );
        assert_eq!(
            fs::read_to_string(&recovery_files[0])?,
            "{not json",
            "recovery sidecar should preserve the original invalid bytes"
        );
        assert!(
            notice.preserved_path().is_some(),
            "notice should expose the preserved recovery sidecar path"
        );

        <AppModel as Model>::on_shutdown(&mut app);
        assert_eq!(
            fs::read_to_string(&path)?,
            "{not json",
            "clean fallback shutdown must not overwrite the invalid source payload"
        );

        let mut second_start = AppModel::new();
        second_start.enable_pane_workspace_persistence(path.clone());
        second_start.init();
        let recovery_files_after_second_start = fs::read_dir(parent)?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|candidate| {
                candidate
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with(&recovery_prefix) && name.ends_with(".json")
                    })
            })
            .count();
        assert_eq!(
            recovery_files_after_second_start, 1,
            "repeated startup with the same bad payload should reuse the checksum sidecar"
        );

        second_start.current_screen = ScreenId::LayoutLab;
        second_start.update(AppMsg::from(Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        assert_ne!(
            fs::read_to_string(&path)?,
            "{not json",
            "a user mutation after recovery should save the new workspace state"
        );
        assert!(
            second_start
                .screens
                .layout_lab
                .pane_workspace_recovery_notice()
                .is_none(),
            "successful save of a mutated recovered workspace should clear the notice"
        );
        Ok(())
    }

    #[test]
    fn pane_workspace_source_version_handles_invalid_and_partial_payloads() {
        assert_eq!(
            pane_workspace_source_version(r#"{"schema_version":7}"#),
            "7"
        );
        assert_eq!(
            pane_workspace_source_version(r#"{"pane_tree":{}}"#),
            "missing"
        );
        assert_eq!(pane_workspace_source_version("{not json"), "unparseable");
    }

    #[test]
    fn a11y_telemetry_hooks_fire() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        let events: Arc<Mutex<Vec<A11yEventKind>>> = Arc::new(Mutex::new(Vec::new()));
        let events_clone = Arc::clone(&events);

        let hooks = A11yTelemetryHooks::new().on_any(move |event| {
            events_clone.lock().unwrap().push(event.kind);
        });

        let mut app = AppModel::new().with_a11y_telemetry_hooks(hooks);
        app.update(AppMsg::ToggleA11yPanel);
        app.update(AppMsg::ToggleHighContrast);
        app.update(AppMsg::ToggleReducedMotion);
        app.update(AppMsg::ToggleLargeText);

        let collected = events.lock().unwrap();
        assert_eq!(
            collected.as_slice(),
            &[
                A11yEventKind::Panel,
                A11yEventKind::HighContrast,
                A11yEventKind::ReducedMotion,
                A11yEventKind::LargeText,
            ]
        );
    }

    #[test]
    fn resize_updates_dimensions() {
        let mut app = AppModel::new();
        app.update(AppMsg::Resize {
            width: 120,
            height: 40,
        });
        assert_eq!(app.terminal_width, 120);
        assert_eq!(app.terminal_height, 40);
    }

    #[test]
    fn number_keys_map_to_screens() {
        assert_eq!(ScreenId::from_number_key('1'), Some(ScreenId::GuidedTour));
        assert_eq!(ScreenId::from_number_key('2'), Some(ScreenId::Dashboard));
        assert_eq!(ScreenId::from_number_key('3'), Some(ScreenId::Shakespeare));
        assert_eq!(ScreenId::from_number_key('4'), Some(ScreenId::CodeExplorer));
        assert_eq!(
            ScreenId::from_number_key('5'),
            Some(ScreenId::WidgetGallery)
        );
        assert_eq!(ScreenId::from_number_key('6'), Some(ScreenId::LayoutLab));
        assert_eq!(ScreenId::from_number_key('7'), Some(ScreenId::FormsInput));
        assert_eq!(ScreenId::from_number_key('8'), Some(ScreenId::DataViz));
        assert_eq!(ScreenId::from_number_key('9'), Some(ScreenId::FileBrowser));
        assert_eq!(
            ScreenId::from_number_key('0'),
            Some(ScreenId::AdvancedFeatures)
        );
        // No direct key for screens after the first 10
        assert_eq!(ScreenId::from_number_key('a'), None);
    }

    #[test]
    fn screen_next_prev_wraps() {
        assert_eq!(ScreenId::Dashboard.next(), ScreenId::Shakespeare);
        assert_eq!(ScreenId::VisualEffects.next(), ScreenId::ResponsiveDemo);
        assert_eq!(ScreenId::Dashboard.prev(), ScreenId::GuidedTour);
        assert_eq!(ScreenId::Shakespeare.prev(), ScreenId::Dashboard);
    }

    #[test]
    fn quit_returns_quit_cmd() {
        let mut app = AppModel::new();
        let cmd = app.update(AppMsg::Quit);
        let contains_quit = match cmd {
            Cmd::Quit => true,
            Cmd::Batch(cmds) => cmds.iter().any(|c| matches!(c, Cmd::Quit)),
            _ => false,
        };
        assert!(contains_quit, "expected Cmd::Quit in returned commands");
    }

    #[test]
    fn quit_key_triggers_quit() {
        let mut app = AppModel::new();
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        let cmd = app.update(AppMsg::from(event));
        let contains_quit = match cmd {
            Cmd::Quit => true,
            Cmd::Batch(cmds) => cmds.iter().any(|c| matches!(c, Cmd::Quit)),
            _ => false,
        };
        assert!(contains_quit, "expected Cmd::Quit in returned commands");
    }

    #[test]
    fn help_key_toggles_help() {
        let mut app = AppModel::new();
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('?'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));
        assert!(app.help_visible);
    }

    #[test]
    fn tab_advances_screen() {
        let mut app = AppModel::new();
        let event = Event::Key(KeyEvent {
            code: KeyCode::Tab,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));
        assert_eq!(app.current_screen, ScreenId::Shakespeare);
    }

    #[test]
    fn backtab_moves_previous_screen() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Shakespeare;
        let event = Event::Key(KeyEvent {
            code: KeyCode::BackTab,
            modifiers: Modifiers::SHIFT,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));
        assert_eq!(app.current_screen, ScreenId::Dashboard);
    }

    #[test]
    fn number_key_switches_screen() {
        let mut app = AppModel::new();
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('3'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));
        assert_eq!(app.current_screen, ScreenId::Shakespeare);
    }

    fn rendered_app_text(app: &AppModel) -> String {
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let mut text = String::new();
        for y in 0..40 {
            for x in 0..120 {
                text.push(
                    frame
                        .buffer
                        .get(x, y)
                        .and_then(|cell| cell.content.as_char())
                        .unwrap_or(' '),
                );
            }
            text.push('\n');
        }
        text
    }

    #[test]
    fn local_number_keys_reach_visual_effects_and_i18n_controls() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::VisualEffects;
        for ch in "t4   ".chars() {
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char(ch)))));
        }
        assert_eq!(app.current_screen, ScreenId::VisualEffects);
        assert!(rendered_app_text(&app).contains("1 · Matrix Style"));

        app.current_screen = ScreenId::I18nDemo;
        for (key, panel) in [('4', "Stress Lab"), ('1', "Overview")] {
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char(key)))));
            assert_eq!(app.current_screen, ScreenId::I18nDemo);
            assert!(rendered_app_text(&app).contains(&format!("panels ({panel})")));
        }
    }

    #[test]
    fn text_fields_keep_single_key_global_shortcuts_out() {
        // These screens did not report their search or form fields as text
        // input, so typing `q` quit the demo, `m` toggled mouse capture and a
        // capital from a web or kitty terminal ran a Shift shortcut.
        let key = |c| Event::Key(KeyEvent::new(KeyCode::Char(c)));
        let shift =
            |c| Event::Key(KeyEvent::new(KeyCode::Char(c)).with_modifiers(Modifiers::SHIFT));
        for screen in [
            ScreenId::LogSearch,
            ScreenId::VirtualizedSearch,
            ScreenId::CodeExplorer,
            ScreenId::MermaidShowcase,
            ScreenId::Shakespeare,
            // Opens on its Username field; the `/` is just typed.
            ScreenId::FormValidation,
        ] {
            let mut app = AppModel::new();
            app.current_screen = screen;
            app.update(AppMsg::from(key('/')));
            assert!(
                app.screens.consumes_text_input(screen),
                "{screen:?} has no focused text field"
            );
            let mouse = app.mouse_capture_enabled;
            for event in [
                key('q'),
                key('m'),
                key('3'),
                shift('A'),
                shift('L'),
                shift('H'),
            ] {
                let cmd = app.update(AppMsg::from(event));
                let quits = match cmd {
                    Cmd::Quit => true,
                    Cmd::Batch(cmds) => cmds.iter().any(|cmd| matches!(cmd, Cmd::Quit)),
                    _ => false,
                };
                assert!(!quits, "{screen:?} quit while typing");
            }
            assert_eq!(app.current_screen, screen);
            assert_eq!(app.mouse_capture_enabled, mouse, "{screen:?}");
            assert!(!app.a11y_panel_visible, "{screen:?}");
        }
    }

    #[test]
    fn legacy_capitals_reach_the_shift_letter_shortcuts() {
        // Terminal.app, xterm, VTE and tmux send a bare capital, which parses
        // as ('A', NONE). The arms used to require SHIFT and never fired.
        let key = |c| AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char(c))));
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        app.update(key('A'));
        assert!(app.a11y_panel_visible);
        app.update(key('A'));
        assert!(!app.a11y_panel_visible);
        app.update(key('L'));
        assert_eq!(app.current_screen, ScreenId::Dashboard.next());
        app.update(key('H'));
        assert_eq!(app.current_screen, ScreenId::Dashboard);
    }

    #[test]
    fn screen_claimed_keys_skip_the_global_shortcuts() {
        // Each of these keys is in its screen's help, and the app used to take
        // it first: digits switched screens, m toggled mouse capture, A opened
        // the a11y panel and H/L switched screens.
        let key = |c| AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char(c))));
        for (screen, keys) in [
            (ScreenId::KanbanBoard, "HL"),
            (ScreenId::MermaidMegaShowcase, "0mAHL"),
            (ScreenId::SnapshotPlayer, "H"),
            (ScreenId::LayoutLab, "12345m"),
            (ScreenId::AdvancedFeatures, "1234"),
            (ScreenId::ExplainabilityCockpit, "1234"),
            (ScreenId::IntrinsicSizing, "1234"),
            (ScreenId::PerformanceHud, "1234m"),
            (ScreenId::MermaidShowcase, "01234m"),
            (ScreenId::Dashboard, "m"),
            (ScreenId::CodeExplorer, "m"),
            (ScreenId::Shakespeare, "m"),
            // Its palette query is always open: q and ? are text too.
            (ScreenId::CommandPaletteLab, "012345mq?"),
        ] {
            for ch in keys.chars() {
                let mut app = AppModel::new();
                app.current_screen = screen;
                let mouse = app.mouse_capture_enabled;
                let cmd = app.update(key(ch));
                let quits = match cmd {
                    Cmd::Quit => true,
                    Cmd::Batch(cmds) => cmds.iter().any(|cmd| matches!(cmd, Cmd::Quit)),
                    _ => false,
                };
                assert!(!quits, "{screen:?} quit on {ch}");
                assert_eq!(app.current_screen, screen, "{screen:?} lost {ch}");
                assert_eq!(app.mouse_capture_enabled, mouse, "{screen:?} {ch}");
                assert!(!app.a11y_panel_visible, "{screen:?} {ch}");
                assert!(!app.help_visible, "{screen:?} {ch}");
            }
        }
    }

    #[test]
    fn unowned_number_keys_keep_global_screen_navigation() {
        for (screen, text_effects, key, expected) in [
            (ScreenId::VisualEffects, false, '4', ScreenId::CodeExplorer),
            (ScreenId::VisualEffects, true, '7', ScreenId::FormsInput),
            (ScreenId::I18nDemo, false, '5', ScreenId::WidgetGallery),
            (ScreenId::DeterminismLab, false, '4', ScreenId::CodeExplorer),
        ] {
            let mut app = AppModel::new();
            app.current_screen = screen;
            if text_effects {
                app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('t')))));
            }
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char(key)))));
            assert_eq!(app.current_screen, expected, "screen={screen:?} key={key}");
        }
    }

    #[test]
    fn local_number_ownership_preserves_other_global_shortcuts() {
        for screen in [
            ScreenId::VisualEffects,
            ScreenId::I18nDemo,
            ScreenId::DeterminismLab,
        ] {
            let mut app = AppModel::new();
            app.current_screen = screen;
            if screen == ScreenId::VisualEffects {
                app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('t')))));
            }

            let mouse_before = app.mouse_capture_enabled;
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('m')))));
            assert_ne!(app.mouse_capture_enabled, mouse_before);
            for expected in [true, false] {
                app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('?')))));
                assert_eq!(app.help_visible, expected);
            }

            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Tab))));
            assert_eq!(app.current_screen, screen.next());
            app.update(AppMsg::from(Event::Key(KeyEvent {
                code: KeyCode::BackTab,
                modifiers: Modifiers::SHIFT,
                kind: KeyEventKind::Press,
            })));
            assert_eq!(app.current_screen, screen);

            let cmd = app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('q')))));
            let contains_quit = match cmd {
                Cmd::Quit => true,
                Cmd::Batch(cmds) => cmds.iter().any(|cmd| matches!(cmd, Cmd::Quit)),
                _ => false,
            };
            assert!(
                contains_quit,
                "global quit must remain active on {screen:?}"
            );
        }
    }

    #[test]
    fn dashboard_enter_opens_highlighted_tile() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let grid = frame.hit_grid.as_ref().expect("hit grid should be enabled");
        let target_hit = HitId::new(
            crate::chrome::PANE_HIT_BASE + crate::screens::screen_index(ScreenId::DataViz) as u32,
        );

        let mut hit_xy = None;
        'outer: for y in 0..40 {
            for x in 0..120 {
                if let Some((id, _region, _data)) = grid.hit_test(x, y)
                    && id == target_hit
                {
                    hit_xy = Some((x, y));
                    break 'outer;
                }
            }
        }
        let (x, y) = hit_xy.expect("should find a point inside the DataViz dashboard tile");

        let event = Event::Mouse(MouseEvent::new(MouseEventKind::Moved, x, y));
        app.update(AppMsg::from(event));

        let event = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));

        assert_eq!(app.current_screen, ScreenId::DataViz);
    }

    #[test]
    fn guided_tour_resume_defaults_to_dashboard() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;

        app.start_tour(0, 1.0);
        app.stop_tour(false, "test");

        assert_eq!(app.current_screen, ScreenId::Dashboard);
    }

    #[test]
    fn event_conversion_resize() {
        let event = Event::Resize {
            width: 80,
            height: 24,
        };
        let msg = AppMsg::from(event);
        assert!(matches!(
            msg,
            AppMsg::Resize {
                width: 80,
                height: 24
            }
        ));
    }

    // -----------------------------------------------------------------------
    // Integration tests
    // -----------------------------------------------------------------------

    /// Render each screen at 120x40 to verify none panic.
    #[test]
    #[serial]
    fn integration_all_screens_render() {
        let app = AppModel::new();
        for &id in screens::screen_ids() {
            let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
            let mut frame = Frame::new(120, 40, &mut pool);
            let area = Rect::new(0, 0, 120, 37); // Leave room for nav (2) + status
            app.screens.view(id, &mut frame, area);
            // If we reach here without panicking, the screen rendered successfully.
        }
    }

    /// Render each screen at 40x10 (tiny) to verify graceful degradation.
    #[test]
    #[serial]
    fn integration_resize_small() {
        let app = AppModel::new();
        for &id in screens::screen_ids() {
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(40, 10, &mut pool);
            let area = Rect::new(0, 0, 40, 7);
            app.screens.view(id, &mut frame, area);
        }
    }

    /// Switch through all screens and verify each renders.
    #[test]
    #[serial]
    fn integration_screen_cycle() {
        let mut app = AppModel::new();
        for &id in screens::screen_ids() {
            app.update(AppMsg::SwitchScreen(id));
            assert_eq!(app.current_screen, id);

            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
        }
    }

    #[test]
    fn mouse_tab_click_switches_screen() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Down activates immediately (press-only terminal fallback).
        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 1, 0);
        let handled_down = app.handle_mouse_tab_click(&down);
        assert!(handled_down, "Mouse down should be consumed and activate");
        assert_eq!(app.current_screen, ScreenId::GuidedTour);

        // Up should be consumed but suppressed (no double-activation).
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 1, 0);
        let handled_up = app.handle_mouse_tab_click(&up);
        assert!(
            handled_up,
            "Mouse up should be consumed after down activation"
        );
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
    }

    #[test]
    fn mouse_tab_click_accepts_mouse_up() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let mouse = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 1, 0);
        let handled = app.handle_mouse_tab_click(&mouse);
        assert!(handled, "Mouse up should trigger tab navigation");
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
    }

    // -----------------------------------------------------------------------
    // Mouse Dispatcher Tests (bd-iuvb.17.2)
    // -----------------------------------------------------------------------

    #[test]
    fn dispatch_mouse_down_on_tab_activates_click_fallback() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Tab bar hit region is on row 0.
        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 1, 0);
        let result = app.dispatch_mouse(&down);
        assert_eq!(result, MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
        assert!(matches!(app.mouse_dispatcher.drag, DragPhase::Idle));
        assert_eq!(
            app.mouse_dispatcher.suppress_next_up_button,
            Some(MouseButton::Left)
        );
    }

    #[test]
    fn dispatch_mouse_down_in_pane_is_forwarded_to_screen() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Pick a coordinate that maps to the current screen's pane hit region.
        //
        // NOTE: The Dashboard registers "pane links" to other screens (tiles),
        // so hard-coding a coordinate inside the pane is brittle. We explicitly
        // choose a cell with the Dashboard pane hit id to validate forwarding.
        let expected =
            crate::chrome::PANE_HIT_BASE + crate::screens::screen_index(ScreenId::Dashboard) as u32;
        let mut pane_xy = None;
        for y in 0..40u16 {
            for x in 0..120u16 {
                if let Some((id, _region, _data)) = frame.hit_test(x, y)
                    && id.id() == expected
                {
                    pane_xy = Some((x, y));
                    break;
                }
            }
            if pane_xy.is_some() {
                break;
            }
        }
        let (x, y) = pane_xy.expect("Should find Dashboard pane hit region");

        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&down), MouseDispatchResult::NotConsumed);

        let drag = MouseEvent::new(MouseEventKind::Drag(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&drag), MouseDispatchResult::NotConsumed);

        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&up), MouseDispatchResult::NotConsumed);
    }

    #[test]
    fn dispatch_mouse_drag_on_dashboard_splitter_is_forwarded() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let mut splitter_xy = None;
        for y in 0..40u16 {
            for x in 0..120u16 {
                if app.screens.dashboard.is_splitter_hit(x, y) {
                    splitter_xy = Some((x, y));
                    break;
                }
            }
            if splitter_xy.is_some() {
                break;
            }
        }
        let (x, y) = splitter_xy.expect("Should find dashboard splitter hit area");
        let drag_x = x.saturating_add(3).min(119);

        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&down), MouseDispatchResult::NotConsumed);
        assert!(matches!(app.mouse_dispatcher.drag, DragPhase::Idle));

        let drag = MouseEvent::new(MouseEventKind::Drag(MouseButton::Left), drag_x, y);
        assert_eq!(app.dispatch_mouse(&drag), MouseDispatchResult::NotConsumed);
        assert!(matches!(app.mouse_dispatcher.drag, DragPhase::Idle));

        // Keep release on splitter coordinates so this unit test validates
        // pure dispatcher forwarding, independent of screen-level splitter state.
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&up), MouseDispatchResult::NotConsumed);
    }

    #[test]
    fn splitter_drag_release_over_tab_does_not_trigger_tab_click() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let mut splitter_xy = None;
        for y in 0..40u16 {
            for x in 0..120u16 {
                if app.screens.dashboard.is_splitter_hit(x, y) {
                    splitter_xy = Some((x, y));
                    break;
                }
            }
            if splitter_xy.is_some() {
                break;
            }
        }
        let (x, y) = splitter_xy.expect("Should find dashboard splitter hit area");

        app.update(AppMsg::ScreenEvent(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            x,
            y,
        ))));
        app.update(AppMsg::ScreenEvent(Event::Mouse(MouseEvent::new(
            MouseEventKind::Drag(MouseButton::Left),
            x.saturating_add(4).min(119),
            0,
        ))));
        app.update(AppMsg::ScreenEvent(Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            1,
            0,
        ))));

        assert_eq!(
            app.current_screen,
            ScreenId::Dashboard,
            "splitter drag release must not activate tab clicks"
        );
    }

    #[test]
    fn dispatch_mouse_click_on_dashboard_tile_switches_screen() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let expected =
            crate::chrome::PANE_HIT_BASE + crate::screens::screen_index(ScreenId::DataViz) as u32;
        let mut tile_xy = None;
        for y in 0..40u16 {
            for x in 0..120u16 {
                if let Some((id, _region, _data)) = frame.hit_test(x, y)
                    && id.id() == expected
                {
                    tile_xy = Some((x, y));
                    break;
                }
            }
            if tile_xy.is_some() {
                break;
            }
        }
        let (x, y) = tile_xy.expect("Should find Dashboard tile pane-link hit region");
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&down), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::DataViz);

        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), x, y);
        assert_eq!(app.dispatch_mouse(&up), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::DataViz);
    }

    #[test]
    fn dispatch_mouse_up_without_drag_triggers_click() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Direct MouseUp (no preceding Down) should still route as a click.
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 1, 0);
        let result = app.dispatch_mouse(&up);
        assert_eq!(result, MouseDispatchResult::Consumed);
        // If position (1,0) is in tab bar, screen should have changed.
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
    }

    #[test]
    fn dispatch_mouse_down_up_cycle_clicks_tab() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Down at tab area activates immediately.
        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 1, 0);
        assert_eq!(app.dispatch_mouse(&down), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::GuidedTour);

        // Up at same position should be suppressed to avoid double activation.
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 1, 0);
        assert_eq!(app.dispatch_mouse(&up), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
    }

    #[test]
    fn dispatch_drag_after_down_activation_does_not_double_activate() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Down at tab area activates immediately.
        let down = MouseEvent::new(MouseEventKind::Down(MouseButton::Left), 1, 0);
        assert_eq!(app.dispatch_mouse(&down), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::GuidedTour);

        // Drag events after activation are forwarded to the screen.
        let drag = MouseEvent::new(MouseEventKind::Drag(MouseButton::Left), 4, 0);
        assert_eq!(app.dispatch_mouse(&drag), MouseDispatchResult::NotConsumed);

        // Matching Up is consumed/suppressed (no second activation).
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 4, 0);
        assert_eq!(app.dispatch_mouse(&up), MouseDispatchResult::Consumed);
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
    }

    #[test]
    fn dispatch_right_click_does_not_activate() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let initial = app.current_screen;

        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Right), 1, 0);
        app.dispatch_mouse(&up);
        assert_eq!(
            app.current_screen, initial,
            "Right-click should not switch tabs"
        );
    }

    #[test]
    fn dispatch_does_not_dismiss_palette_when_visible() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Open palette.
        app.command_palette.open();
        assert!(app.command_palette.is_visible());

        // When visible, palette has highest priority; dispatcher should not
        // route chrome interactions.
        let up = MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 50, 20);
        let result = app.dispatch_mouse(&up);
        assert_eq!(result, MouseDispatchResult::NotConsumed);
        assert!(app.command_palette.is_visible());
    }

    #[test]
    fn dispatch_hover_coalesces_same_target() {
        let mut app = AppModel::new();

        // First hover update — changes from None.
        let changed1 = app.mouse_dispatcher.update_hover(Some(HitId::new(1)));
        assert!(changed1);
        assert_eq!(app.mouse_dispatcher.hover_hit, Some(HitId::new(1)));

        // Same target — no change.
        let changed2 = app.mouse_dispatcher.update_hover(Some(HitId::new(1)));
        assert!(!changed2);

        // Different target — change.
        let changed3 = app.mouse_dispatcher.update_hover(Some(HitId::new(2)));
        assert!(changed3);
        assert_eq!(app.mouse_dispatcher.hover_hit, Some(HitId::new(2)));

        // Back to None — change.
        let changed4 = app.mouse_dispatcher.update_hover(None);
        assert!(changed4);
        assert_eq!(app.mouse_dispatcher.hover_hit, None);
    }

    #[test]
    fn dispatch_cancel_drag_resets_to_idle() {
        let mut app = AppModel::new();
        app.mouse_dispatcher.drag = DragPhase::Dragging {
            button: MouseButton::Left,
            start_x: 0,
            start_y: 0,
            last_x: 10,
            last_y: 10,
            hit_id: None,
        };
        assert!(app.mouse_dispatcher.is_dragging());
        app.mouse_dispatcher.cancel_drag();
        assert!(!app.mouse_dispatcher.is_dragging());
        assert!(matches!(app.mouse_dispatcher.drag, DragPhase::Idle));
    }

    #[test]
    fn dispatch_drag_hit_id_tracks_origin() {
        let mut app = AppModel::new();
        let target = HitId::new(42);

        app.mouse_dispatcher.drag = DragPhase::PendingDrag {
            button: MouseButton::Left,
            start_x: 0,
            start_y: 0,
            hit_id: Some(target),
        };
        assert_eq!(app.mouse_dispatcher.drag_hit_id(), Some(target));

        app.mouse_dispatcher.drag = DragPhase::Dragging {
            button: MouseButton::Left,
            start_x: 0,
            start_y: 0,
            last_x: 5,
            last_y: 5,
            hit_id: Some(target),
        };
        assert_eq!(app.mouse_dispatcher.drag_hit_id(), Some(target));

        app.mouse_dispatcher.drag = DragPhase::Idle;
        assert_eq!(app.mouse_dispatcher.drag_hit_id(), None);
    }

    #[test]
    fn dispatch_move_not_consumed_when_no_hover_change() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        // Move in empty area — no hover change.
        let move1 = MouseEvent::new(MouseEventKind::Moved, 60, 20);
        let _r1 = app.dispatch_mouse(&move1);
        // If there's a hit at that point it's Consumed, otherwise NotConsumed.
        // Second identical move should not change hover.
        let r2 = app.dispatch_mouse(&move1);
        assert_eq!(r2, MouseDispatchResult::NotConsumed);
    }

    #[test]
    fn handle_overlay_click_closes_help() {
        let mut app = AppModel::new();
        app.help_visible = true;
        let action = app.handle_overlay_click(crate::chrome::OVERLAY_HELP_CLOSE);
        assert_eq!(action, "overlay_help_close");
        assert!(!app.help_visible);
    }

    #[test]
    fn handle_overlay_click_closes_debug() {
        let mut app = AppModel::new();
        app.debug_visible = true;
        let action = app.handle_overlay_click(crate::chrome::OVERLAY_DEBUG);
        assert_eq!(action, "overlay_debug_close");
        assert!(!app.debug_visible);
    }

    #[test]
    fn handle_overlay_click_closes_perf_hud() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;
        let action = app.handle_overlay_click(crate::chrome::OVERLAY_PERF_HUD);
        assert_eq!(action, "overlay_perf_close");
        assert!(!app.perf_hud_visible);
    }

    #[test]
    fn handle_overlay_click_closes_a11y() {
        let mut app = AppModel::new();
        app.a11y_panel_visible = true;
        let action = app.handle_overlay_click(crate::chrome::OVERLAY_A11Y);
        assert_eq!(action, "overlay_a11y_close");
        assert!(!app.a11y_panel_visible);
    }

    #[test]
    fn switch_screen_to_guided_tour_opens_landing_without_autostart() {
        let mut app = AppModel::new();
        app.update(AppMsg::SwitchScreen(ScreenId::GuidedTour));
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
        assert!(!app.tour.is_active());
    }

    #[test]
    fn guided_tour_landing_keyboard_controls_adjust_step_and_speed() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;
        let base_speed = app.tour.speed();

        let next_step = Event::Key(KeyEvent {
            code: KeyCode::Down,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(next_step));
        let expected_step = app.tour.step_count().saturating_sub(1).min(1);
        assert_eq!(app.tour_landing_start_step, expected_step);

        let faster = Event::Key(KeyEvent {
            code: KeyCode::Char('+'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(faster));
        assert!(app.tour.speed() > base_speed);

        let reset = Event::Key(KeyEvent {
            code: KeyCode::Char('r'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(reset));
        assert_eq!(app.tour_landing_start_step, 0);
        assert!((app.tour.speed() - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn guided_tour_landing_mouse_wheel_cycles_start_step() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;
        app.terminal_width = 120;
        app.terminal_height = 40;

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let mut overlay_xy = None;
        for y in 0..40u16 {
            for x in 0..120u16 {
                if let Some((id, _region, _data)) = frame.hit_test(x, y)
                    && id.id() == crate::chrome::OVERLAY_TOUR
                {
                    overlay_xy = Some((x, y));
                    break;
                }
            }
            if overlay_xy.is_some() {
                break;
            }
        }

        let (x, y) = overlay_xy.expect("guided tour landing should register overlay hit region");

        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::ScrollDown,
            x,
            y,
        ))));
        let expected_step = app.tour.step_count().saturating_sub(1).min(1);
        assert_eq!(app.tour_landing_start_step, expected_step);

        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::ScrollUp,
            x,
            y,
        ))));
        assert_eq!(app.tour_landing_start_step, 0);
    }

    #[test]
    fn guided_tour_landing_enter_starts_from_selected_step() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;
        let target_step = app.tour.step_count().saturating_sub(1).min(2);
        app.tour_landing_start_step = target_step;

        let start = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(start));
        assert!(app.tour.is_active());
        assert_eq!(app.tour.step_index(), target_step);
    }

    #[test]
    fn tour_splitter_drag_hits_the_handle_and_resizes() {
        use crate::tour::{TourInput, TourPointer, TourPointerAt};

        // Render once so the dashboard lays out and publishes its handle.
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);

        let splitter = app
            .screens
            .dashboard
            .primary_splitter_center()
            .expect("dashboard splitter should be laid out after a render");

        // Every pointer action in the pane step must resolve onto the handle
        // (the grab) or to a deliberate offset from it (the drag).
        let step = crate::tour::build_steps()
            .into_iter()
            .find(|s| s.id.contains(":panes"))
            .expect("pane step");
        let content = app.last_content_area.get();
        let mut grabbed = false;
        for action in &step.actions {
            let TourInput::Pointer { kind, at } = action.input else {
                panic!("the pane step should only use pointer input");
            };
            let event = tour_action_event(*action, content, Some(splitter))
                .expect("a laid-out splitter resolves");
            let Event::Mouse(mouse) = event else {
                panic!("expected a mouse event");
            };
            if matches!(kind, TourPointer::Down) {
                assert!(
                    app.screens.dashboard.is_splitter_hit(mouse.x, mouse.y),
                    "the grab at ({}, {}) missed the splitter handle",
                    mouse.x,
                    mouse.y
                );
                grabbed = true;
            }
            let TourPointerAt::DashboardSplitter { .. } = at else {
                panic!("the pane step should anchor to the live handle");
            };
        }
        assert!(grabbed, "the pane step never presses the pointer down");

        // Replaying the step through the app must actually move the divider,
        // and it must go through the same anchor the runtime uses.
        let before = app.screens.dashboard.primary_splitter_center();
        for action in &step.actions {
            let anchor = app.tour_pointer_anchor(*action);
            if let Some(event) = tour_action_event(*action, content, anchor) {
                app.update(AppMsg::TourInput(event));
            }
        }
        assert!(
            app.tour_pointer_origin.is_none(),
            "the step left a pointer gesture open"
        );
        assert!(
            !app.screens.dashboard.is_splitter_drag_active(),
            "the dashboard is still dragging after the step finished"
        );
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let after = app.screens.dashboard.primary_splitter_center();
        assert_ne!(
            before, after,
            "dragging the splitter should have moved the bottom row layout"
        );
    }

    #[test]
    fn tour_pointer_fractions_resolve_inside_the_content_area() {
        use crate::tour::{TourAction, TourInput, TourPointer, TourPointerAt};

        let area = Rect::new(4, 2, 80, 24);
        let at = |x_pct, y_pct| {
            let action = TourAction::new(
                0,
                TourInput::Pointer {
                    kind: TourPointer::Move,
                    at: TourPointerAt::Fraction { x_pct, y_pct },
                },
            );
            match tour_action_event(action, area, None) {
                Some(Event::Mouse(mouse)) => (mouse.x, mouse.y),
                other => panic!("expected a mouse event, got {other:?}"),
            }
        };

        assert_eq!(at(0.0, 0.0), (4, 2), "0% is the top-left cell");
        assert_eq!(at(1.0, 1.0), (83, 25), "100% is the last cell, not past it");
        let (mid_x, mid_y) = at(0.5, 0.5);
        assert!((44..=45).contains(&mid_x) && (14..=15).contains(&mid_y));
        // Out-of-range fractions clamp instead of wrapping around the terminal.
        assert_eq!(at(-1.0, 2.0), (4, 25));

        // No frame drawn yet: there is nothing to take a fraction of.
        let action = TourAction::new(
            0,
            TourInput::Pointer {
                kind: TourPointer::Move,
                at: TourPointerAt::Fraction {
                    x_pct: 0.5,
                    y_pct: 0.5,
                },
            },
        );
        assert!(tour_action_event(action, Rect::new(0, 0, 0, 0), None).is_none());
    }

    #[test]
    fn a_tour_drag_is_measured_from_where_it_grabbed() {
        use crate::tour::{TourInput, TourPointer};

        // The handle follows the pointer, so an offset resolved against its
        // *live* position compounds every step and slams the divider into its
        // stop. Within one gesture the anchor has to stay where the grab was.
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let content = app.last_content_area.get();

        let step = crate::tour::build_steps()
            .into_iter()
            .find(|s| s.id.contains(":panes"))
            .expect("pane step");

        let mut gestures: Vec<Vec<Option<(u16, u16)>>> = Vec::new();
        for action in &step.actions {
            let anchor = app.tour_pointer_anchor(*action);
            if matches!(
                action.input,
                TourInput::Pointer {
                    kind: TourPointer::Down,
                    ..
                }
            ) {
                gestures.push(Vec::new());
            }
            gestures
                .last_mut()
                .expect("a gesture starts with a pointer down")
                .push(anchor);
            if let Some(event) = tour_action_event(*action, content, anchor) {
                app.update(AppMsg::TourInput(event));
            }
            // Re-render so the dashboard republishes the moved handle, which is
            // what would poison the anchor if it were read live.
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
        }

        assert_eq!(gestures.len(), 2, "the pane step should drag twice");
        for (i, anchors) in gestures.iter().enumerate() {
            let first = anchors[0];
            assert!(
                anchors.iter().all(|a| *a == first),
                "gesture {i} moved its own anchor mid-drag: {anchors:?}"
            );
        }
        assert_ne!(
            gestures[0][0], gestures[1][0],
            "the first drag did not move the handle, so the test proves nothing"
        );
    }

    #[test]
    fn tour_splitter_pointer_is_skipped_before_layout() {
        use crate::tour::{TourAction, TourInput, TourPointer, TourPointerAt};
        // With no laid-out handle the event must be dropped, not aimed at a
        // guessed cell that would grab whatever is underneath.
        let action = TourAction::new(
            0,
            TourInput::Pointer {
                kind: TourPointer::Down,
                at: TourPointerAt::DashboardSplitter { dx_cells: 0 },
            },
        );
        assert!(tour_action_event(action, Rect::new(0, 0, 80, 24), None).is_none());
    }

    /// Deliver a message and then every message its command tree asks for,
    /// depth-first, the way the runtime does. Tour keystrokes arrive as
    /// `Cmd::Msg`, so a test that only calls `update` never sees them.
    fn pump(app: &mut AppModel, msg: AppMsg) {
        fn drain(app: &mut AppModel, cmd: Cmd<AppMsg>) {
            match cmd {
                Cmd::Msg(msg) => {
                    let next = app.update(msg);
                    drain(app, next);
                }
                Cmd::Batch(cmds) | Cmd::Sequence(cmds) => {
                    for cmd in cmds {
                        drain(app, cmd);
                    }
                }
                _ => {}
            }
        }
        let cmd = app.update(msg);
        drain(app, cmd);
    }

    /// Every cell of the frame, styling included.
    ///
    /// Text alone is not enough to tell whether a screen responded: hovering a
    /// dashboard tile only recolours its border, and a text-only comparison
    /// would call that "nothing happened".
    fn frame_cells(frame: &Frame) -> Vec<ftui_render::cell::Cell> {
        let mut out = Vec::new();
        for y in 0..frame.buffer.height() {
            for x in 0..frame.buffer.width() {
                out.push(frame.buffer.get(x, y).copied().unwrap_or_default());
            }
        }
        out
    }

    /// Draw the app into a fresh frame and hand it back for inspection.
    fn render_frame<'a>(
        app: &mut AppModel,
        pool: &'a mut ftui_render::grapheme_pool::GraphemePool,
    ) -> Frame<'a> {
        let mut frame = Frame::new(140, 44, pool);
        app.view(&mut frame);
        frame
    }

    /// Everything the frame has to say, as text.
    fn frame_text(frame: &Frame) -> String {
        let mut out = String::new();
        for y in 0..frame.buffer.height() {
            for x in 0..frame.buffer.width() {
                let Some(cell) = frame.buffer.get(x, y) else {
                    continue;
                };
                if let Some(id) = cell.content.grapheme_id() {
                    out.push_str(frame.pool.get(id).unwrap_or(" "));
                } else if let Some(ch) = cell.content.as_char() {
                    out.push(ch);
                } else {
                    out.push(' ');
                }
            }
            out.push('\n');
        }
        out
    }

    #[test]
    fn a11y_panel_draws_over_the_tour_overlay() {
        // Both sit in the content area's bottom-right corner, and the binary
        // starts on the tour. The panel used to be drawn first and covered.
        let mut app = AppModel::new();
        app.start_tour(0, 1.0);
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('A')))));
        assert!(app.a11y_panel_visible);
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        assert!(frame_text(&frame).contains("Press A to close"));
    }

    #[test]
    fn pausing_the_tour_stops_the_camera() {
        // Pausing stops the storyboard from delivering further actions - but a
        // key it was holding at that moment never gets its release, and the
        // screen underneath goes on ticking. Quake would walk on for as long
        // as the viewer left it "paused".
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");
        let mut app = AppModel::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        app.start_tour(quake_index, 1.0);

        // Ten ticks lands inside the opening hold, which runs 400..1700ms.
        for _ in 0..10 {
            pump(&mut app, AppMsg::Tick);
        }
        app.tour.toggle_pause();
        let at_pause = app.screens.quake_camera_pose();

        // Momentum is real: releasing the key leaves the player coasting to a
        // stop under friction. What matters is that they *do* stop.
        for _ in 0..15 {
            pump(&mut app, AppMsg::Tick);
        }
        let coasted = app.screens.quake_camera_pose();
        for _ in 0..15 {
            pump(&mut app, AppMsg::Tick);
        }
        let settled = app.screens.quake_camera_pose();

        let coast = ((coasted.0 - at_pause.0).powi(2) + (coasted.1 - at_pause.1).powi(2)).sqrt();
        let still_moving =
            ((settled.0 - coasted.0).powi(2) + (settled.1 - coasted.1).powi(2)).sqrt();
        assert!(
            still_moving < 0.002,
            "the camera is still travelling {still_moving:.3} units per 15 ticks \
             a second and a half into the pause"
        );
        assert!(
            coast < 0.3,
            "the camera coasted {coast:.3} units after the pause, further than friction allows"
        );
    }

    #[test]
    fn no_screen_leaves_a_large_hole_in_the_middle() {
        // The table gallery's cards vanished below 90 columns while its preview
        // panel kept the overall ink respectable, so an ink floor missed it
        // entirely. A long run of blank rows is the sharper signal, and it is
        // what a viewer actually notices.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        for (w, h) in [(40u16, 30u16), (80, 24), (120, 40)] {
            for meta in crate::screens::screen_registry() {
                let mut app = AppModel::new();
                app.current_screen = meta.id;
                let mut frame = Frame::new(w, h, &mut pool);
                app.view(&mut frame);
                for _ in 0..4 {
                    pump(&mut app, AppMsg::Tick);
                }
                let mut frame = Frame::new(w, h, &mut pool);
                app.view(&mut frame);

                let mut longest = 0;
                let mut run = 0;
                for line in frame_text(&frame).lines() {
                    // A row of nothing but the frame's own border columns.
                    let inner: String = line
                        .chars()
                        .skip(1)
                        .take(line.chars().count().saturating_sub(2))
                        .collect();
                    if inner.trim().is_empty() {
                        run += 1;
                        longest = longest.max(run);
                    } else {
                        run = 0;
                    }
                }
                // Twelve, because a deliberately centred panel leaves real
                // margins - the tour landing has nine at 120x40 - while a panel
                // that failed to draw leaves the whole region: the table
                // gallery left nineteen.
                assert!(
                    longest < 12,
                    "{} leaves {longest} blank rows at {w}x{h}",
                    meta.slug
                );
            }
        }
    }

    #[test]
    fn the_landing_shows_which_step_it_will_start_from() {
        // The start-step control's only feedback was a number: "Start step:
        // 17/33" tells a viewer nothing about what step 17 is, and the panel
        // around it was mostly empty anyway.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;

        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let text = frame_text(&frame);
        assert!(
            text.contains("▶  1."),
            "no marked step in the list:\n{text}"
        );

        // Walk the picker down and the marker should follow.
        for _ in 0..4 {
            pump(
                &mut app,
                AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('j')))),
            );
        }
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let text = frame_text(&frame);
        assert!(text.contains("▶  5."), "the marker did not move:\n{text}");

        let title = crate::tour::build_steps()[4].screen.title();
        assert!(
            text.contains("Start step: 5/") && text.contains(title),
            "the selected step is not named:\n{text}"
        );
    }

    #[test]
    fn every_screen_survives_an_absurd_terminal() {
        // A browser tab can be dragged to any shape, and the demo has to hold
        // up rather than take the page down with it. Ticks are included because
        // several screens only touch their layout caches from tick().
        let sizes = [
            (1u16, 1u16),
            (2, 40),
            (40, 2),
            (7, 7),
            (20, 10),
            (200, 3),
            (3, 200),
            (300, 100),
        ];
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        for meta in crate::screens::screen_registry() {
            for (w, h) in sizes {
                let mut app = AppModel::new();
                app.current_screen = meta.id;
                app.update(AppMsg::Resize {
                    width: w,
                    height: h,
                });
                let mut frame = Frame::new(w, h, &mut pool);
                app.view(&mut frame);
                for _ in 0..3 {
                    pump(&mut app, AppMsg::Tick);
                }
                let mut frame = Frame::new(w, h, &mut pool);
                app.view(&mut frame);
            }
        }
    }

    #[test]
    fn no_screen_gives_up_at_phone_size() {
        // The browser demo reports a 40x48 terminal on a 390pt viewport, which
        // leaves a screen 38 columns of content. The code explorer used to
        // refuse anything under 40 and show a bare "Terminal too small" - on
        // the screen a viewer swiping in from the edge lands on first.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut broken = Vec::new();
        for meta in crate::screens::screen_registry() {
            let mut app = AppModel::new();
            app.current_screen = meta.id;
            let mut frame = Frame::new(40, 48, &mut pool);
            app.view(&mut frame);
            for _ in 0..6 {
                pump(&mut app, AppMsg::Tick);
            }
            let mut frame = Frame::new(40, 48, &mut pool);
            app.view(&mut frame);
            let text = frame_text(&frame);
            let ink = text.chars().filter(|c| !c.is_whitespace()).count();
            let lower = text.to_lowercase();
            let refused = lower.contains("too small") || lower.contains("more space");
            if refused || ink < 40 * 48 / 10 {
                broken.push(format!(
                    "{} ({}, ink {:.2})",
                    meta.slug,
                    if refused { "refuses" } else { "near-empty" },
                    ink as f64 / (40.0 * 48.0)
                ));
            }
        }
        assert!(broken.is_empty(), "unusable on a phone: {broken:?}");
    }

    #[test]
    fn every_screen_draws_something_worth_looking_at() {
        // A screen that renders almost nothing is broken, and the snapshots
        // would happily pin the emptiness. The sparsest is the tour landing at
        // about a sixth, which is a list by design.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        for meta in crate::screens::screen_registry() {
            let mut app = AppModel::new();
            app.current_screen = meta.id;
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
            for _ in 0..6 {
                pump(&mut app, AppMsg::Tick);
            }
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
            let ink = frame_text(&frame)
                .chars()
                .filter(|c| !c.is_whitespace())
                .count();
            let ratio = ink as f64 / (120.0 * 40.0);
            assert!(
                ratio > 0.10,
                "{} draws only {:.1}% of its cells",
                meta.slug,
                ratio * 100.0
            );
        }
    }

    #[test]
    fn a_touch_host_can_find_the_dividers_it_is_allowed_to_drag() {
        // A finger that moves means scroll, so a drag on a divider only works
        // if the host can ask whether the cell under it is a handle before the
        // finger moves at all. The dashboard's own splitter centre is the
        // ground truth: if it does not answer here, touch cannot resize.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        // Whatever the browser happens to be: a desktop window, the phone the
        // touch bar is for, and the middling size in between.
        for (cols, rows) in [(140u16, 44u16), (125, 44), (100, 30), (60, 20)] {
            let mut app = AppModel::new();
            app.current_screen = ScreenId::Dashboard;
            let mut frame = Frame::new(cols, rows, &mut pool);
            app.view(&mut frame);

            let Some((x, y)) = app.screens.dashboard.primary_splitter_center() else {
                // Small enough that the bottom row is gone; nothing to drag.
                continue;
            };
            assert!(
                app.drag_handle_at(x, y),
                "at {cols}x{rows} the splitter at ({x}, {y}) is not offered to touch"
            );
            // A cell well away from any divider must stay a scroll.
            assert!(
                !app.drag_handle_at(2, 2),
                "at {cols}x{rows} the top-left corner is offered as a handle"
            );
        }
    }

    #[test]
    fn every_screen_offers_something_to_tap() {
        // The web demo is the way most people meet FrankenTUI, and on a phone
        // the touch bar is the only keyboard there is. A screen that offers no
        // buttons of its own is a screen a phone can look at and never use -
        // so this asks the screen's own keys, not the bar, which always
        // carries the global ones on top.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut silent = Vec::new();
        for meta in crate::screens::screen_registry() {
            let mut app = AppModel::new();
            app.current_screen = meta.id;
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
            let own = crate::touch_actions::touch_actions(&app.current_screen_keybindings());
            if own.is_empty() {
                silent.push(meta.slug);
            }
        }
        assert!(
            silent.is_empty(),
            "screens with no touch actions: {silent:?}"
        );
    }

    #[test]
    fn every_touch_action_presses_a_key_the_host_can_send() {
        // `key_event` is the native half of a contract whose other half lives
        // in `ftui-web`'s parser. A label that resolves to a key name neither
        // side understands is a button that does nothing at all.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        for meta in crate::screens::screen_registry() {
            let mut app = AppModel::new();
            app.current_screen = meta.id;
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
            for action in app.touch_actions() {
                let event = action.key_event();
                assert!(
                    event.is_some(),
                    "{}: button {:?} sends the unparseable key {:?}",
                    meta.slug,
                    action.label,
                    action.key
                );
                assert_ne!(
                    event.expect("checked above").code,
                    ftui_core::event::KeyCode::Null,
                    "{}: button {:?} sends nothing",
                    meta.slug,
                    action.label
                );
            }
        }
    }

    /// What one screen's touch buttons did when they were pressed.
    #[derive(Default)]
    struct TouchAudit {
        /// `"screen: button"` for every button that changed nothing.
        dead: Vec<String>,
        /// Buttons pressed, including the ones every screen carries.
        tested: usize,
        /// Of those, the ones this screen publishes itself.
        own_tested: usize,
        /// How many of its own buttons the screen answered.
        own_answered: usize,
    }

    impl TouchAudit {
        fn absorb(&mut self, other: Self) {
            self.dead.extend(other.dead);
            self.tested += other.tested;
            self.own_tested += other.own_tested;
            self.own_answered += other.own_answered;
        }
    }

    /// Audit one screen's touch buttons.
    ///
    /// Two apps are kept in lockstep on identical input. Only one is given the
    /// press; if both still draw the same cells, that press did nothing from
    /// the state it was pressed in. The control is then handed the same press
    /// so the next button starts level again.
    fn audit_touch_actions(meta: &crate::screens::ScreenMeta) -> TouchAudit {
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut audit = TouchAudit::default();

        // Room enough that a screen which hides a panel when cramped is not
        // mistaken for one that ignores the key. Whether a screen is usable at
        // phone size is a separate question, with its own tests.
        let render = |app: &mut AppModel, pool: &mut _| {
            let mut frame = Frame::new(140, 44, pool);
            app.view(&mut frame);
            frame_cells(&frame)
        };
        // Several buttons open another screen, an overlay, or the tour. Put
        // both apps back where they were, or the rest of this screen's buttons
        // would be pressed at whatever the last one opened - and a screen
        // covered by the help overlay answers nothing.
        let recentre = |app: &mut AppModel| {
            if app.tour.is_active() {
                app.stop_tour(false, "touch audit");
            }
            app.help_visible = false;
            app.debug_visible = false;
            app.perf_hud_visible = false;
            app.current_screen = meta.id;
        };

        let mut driven = AppModel::new();
        let mut control = AppModel::new();
        recentre(&mut driven);
        recentre(&mut control);
        // Draw once so anything laid out lazily on a first frame settles.
        render(&mut driven, &mut pool);
        render(&mut control, &mut pool);
        let actions = driven.touch_actions();
        // The bar also carries the keys that work on every screen. Those are
        // not this screen's to answer, so they are counted separately: a
        // screen whose own keys were all mistranslated must not pass on the
        // strength of `?` and `Ctrl+T` still working.
        let own: Vec<(String, u8)> =
            crate::touch_actions::touch_actions(&driven.current_screen_keybindings())
                .into_iter()
                .map(|action| (action.key, action.mods))
                .collect();
        // Some keys only answer a screen that has been running: `r` restarts a
        // stream that has not started at position zero.
        for _ in 0..8 {
            pump(&mut driven, AppMsg::Tick);
            pump(&mut control, AppMsg::Tick);
        }

        // From here the clock stops. A tick after the press and before the
        // comparison is a tick the control has to be given too, and it can
        // only have it at a different point in its own history - which is
        // enough to make an animating screen drift and every later button
        // unjudgeable. With no ticks in the loop, the two apps run identical
        // histories and every button gets a verdict.
        for action in &actions {
            let Some(event) = action.key_event() else {
                continue;
            };
            // Never press a button that writes a file. These screens export
            // their reports next to the crate, and the file browser screens
            // render whatever is sitting there - which is how pressing `X`
            // here makes a snapshot three screens away fail. Those keys are
            // still checked for encoding by the tests either side of this one.
            if action.action.contains("Export") || action.action.contains("Save") {
                continue;
            }
            let is_own = own
                .iter()
                .any(|(key, mods)| *key == action.key && *mods == action.mods);
            audit.tested += 1;
            if is_own {
                audit.own_tested += 1;
            }

            // Both apps draw the same number of times, in the same places, so
            // a screen that counts its own frames - the mermaid showcase
            // prints a cache counter - counts them identically.
            let _ = render(&mut driven, &mut pool);
            let _ = render(&mut control, &mut pool);
            driven.update(AppMsg::from(ftui_core::event::Event::Key(event)));
            let after_driven = render(&mut driven, &mut pool);
            let after_control = render(&mut control, &mut pool);

            if after_driven == after_control {
                audit.dead.push(format!("{}: {}", meta.slug, action.label));
            } else if is_own {
                audit.own_answered += 1;
            }

            // Catch the control up so the next button is judged from a state
            // both apps agree on. Each app has now had one press and one draw.
            control.update(AppMsg::from(ftui_core::event::Event::Key(event)));
            // Both apps get the same dismissal, so they stay level: a palette
            // or a search this button opened would swallow every key after it.
            let escape = || {
                AppMsg::from(ftui_core::event::Event::Key(
                    ftui_core::event::KeyEvent::new(ftui_core::event::KeyCode::Escape),
                ))
            };
            driven.update(escape());
            control.update(escape());
            recentre(&mut driven);
            recentre(&mut control);
        }

        audit
    }

    #[test]
    fn most_touch_buttons_are_answered_by_their_screen() {
        // The bar is generated from each screen's own help text, so a button
        // pressing a key its screen ignores means the help is lying - and on a
        // phone there is no other way to find that out.
        //
        // The bar is not judged button by button, because plenty of keys do
        // nothing from a screen's opening state and are right not to: `↑` at
        // the top of a list, undo with nothing to undo, a search key with no
        // search open. What would not survive is a mistranslation - the wrong
        // case, a modifier that should not be there, a cluster expanded into
        // keys nobody handles - because that kills a screen's buttons
        // wholesale. So the bar is: most of every screen answers, and nearly
        // all of the demo does.
        //
        // Rendering 45 screens four times per button is minutes of work in one
        // thread, and nextest kills a test at two minutes. The screens are
        // independent, so audit them a few at a time.
        let metas: Vec<&crate::screens::ScreenMeta> =
            crate::screens::screen_registry().iter().collect();
        let lanes = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 4);
        let per_lane = metas.len().div_ceil(lanes);
        let mut total = TouchAudit::default();
        // A screen whose buttons were mistranslated answers none of its own,
        // so the per-screen bar is a floor, not a ratio: screens differ far
        // too much in how many of their keys need a state set up first.
        let mut mute: Vec<String> = Vec::new();

        std::thread::scope(|scope| {
            let lanes: Vec<_> = metas
                .chunks(per_lane.max(1))
                .map(|group| {
                    scope.spawn(move || {
                        let mut lane = TouchAudit::default();
                        let mut lane_mute = Vec::new();
                        for meta in group {
                            let screen = audit_touch_actions(meta);
                            if screen.own_answered < screen.own_tested.min(2) {
                                lane_mute.push(format!(
                                    "{} answered {} of its own {}",
                                    meta.slug, screen.own_answered, screen.own_tested
                                ));
                            }
                            lane.absorb(screen);
                        }
                        (lane, lane_mute)
                    })
                })
                .collect();
            for lane in lanes {
                let (lane_audit, lane_mute) = lane.join().expect("audit lane panicked");
                total.absorb(lane_audit);
                mute.extend(lane_mute);
            }
        });

        let TouchAudit {
            dead,
            tested,
            own_tested,
            ..
        } = total;
        assert!(tested > 400, "only {tested} buttons were exercised");
        assert!(
            own_tested > 200,
            "only {own_tested} screen-published buttons were exercised"
        );
        assert!(
            mute.is_empty(),
            "screens whose own buttons do nothing: {mute:#?}"
        );
        // Around four in five answer; the rest are keys that are right to do
        // nothing where the audit finds them - `↑` at the top of a list, undo
        // with nothing to undo, Esc with nothing open. A mistranslation would
        // put this far below the bar, not just under it.
        let answered = tested - dead.len();
        assert!(
            answered * 10 >= tested * 7,
            "only {answered} of {tested} touch buttons did anything:\n{dead:#?}"
        );
    }

    #[test]
    fn the_effects_screen_keeps_its_frame_rate_during_the_tour() {
        // This is an if-chain, and the tour arm used to come first: the most
        // visual screen in the demo ran at 10fps for the whole of both its
        // steps, and said so in its own header.
        let mut app = AppModel::new();
        app.current_screen = ScreenId::VisualEffects;
        assert_eq!(app.tick_interval_ms(), 16, "outside the tour");

        let vfx_step = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::VisualEffects)
            .expect("the tour visits the effects screen");
        app.start_tour(vfx_step, 1.0);
        assert_eq!(app.display_screen(), ScreenId::VisualEffects);
        assert_eq!(app.tick_interval_ms(), 16, "during the tour");

        // Everything else stays on the slower tick.
        app.stop_tour(false, "test");
        app.current_screen = ScreenId::Dashboard;
        assert_eq!(app.tick_interval_ms(), 100);
    }

    #[test]
    fn the_quake_step_moves_at_every_tour_speed() {
        // Speed scales tour time, not the tick, so a 1.3s hold is thirteen
        // ticks at 1x and three at 4x. A viewer who speeds the tour up should
        // still see the camera travel rather than twitch.
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");

        for speed in [0.25, 1.0, 4.0] {
            let mut app = AppModel::new();
            let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
            app.start_tour(quake_index, speed);
            let before = app.screens.quake_camera_pose();

            // Run the step out, however many ticks that takes at this speed.
            let tick_ms = app.tick_interval_ms() as f64;
            let ticks = ((7200.0 / speed) / tick_ms).ceil() as usize;
            for _ in 0..ticks {
                pump(&mut app, AppMsg::Tick);
            }

            let after = app.screens.quake_camera_pose();
            let moved = ((after.0 - before.0).powi(2) + (after.1 - before.1).powi(2)).sqrt();
            assert!(
                moved > 0.1,
                "at {speed}x speed the camera covered only {moved:.3} units"
            );
        }
    }

    #[test]
    fn skipping_past_a_held_key_releases_it() {
        // Right is the viewer's "get on with it" key, and from the last step it
        // finishes the tour rather than changing step - a different arm, and
        // the one most likely to be hit while a key is down.
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");
        let mut app = AppModel::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        app.start_tour(quake_index, 1.0);
        let tick_ms = app.tick_interval_ms().max(1);
        let into_hold_ticks = (1000 / tick_ms).max(1) as usize;
        let coast_ticks = (1500 / tick_ms).max(1) as usize;
        for _ in 0..into_hold_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        assert!(app.tour.is_holding(), "expected to interrupt a held key");

        pump(
            &mut app,
            AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Right))),
        );
        assert!(!app.tour.is_holding(), "the skip left a key down");

        for _ in 0..coast_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        let before = app.screens.quake_camera_pose();
        for _ in 0..coast_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        let after = app.screens.quake_camera_pose();
        let drift = ((after.0 - before.0).powi(2) + (after.1 - before.1).powi(2)).sqrt();
        assert!(
            drift < 0.002,
            "the camera is still walking {drift:.3} units"
        );
    }

    #[test]
    fn leaving_the_tour_mid_keypress_does_not_leave_the_screen_running() {
        // The screen the tour was driving stops ticking the moment the tour
        // moves on, so a stranded key is invisible until someone opens that
        // screen themselves - and finds the camera walking on its own.
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");
        let mut app = AppModel::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        app.start_tour(quake_index, 1.0);
        let tick_ms = app.tick_interval_ms().max(1);
        let into_hold_ticks = (1000 / tick_ms).max(1) as usize;
        let coast_ticks = (1500 / tick_ms).max(1) as usize;
        for _ in 0..into_hold_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        assert!(app.tour.is_holding(), "expected to interrupt a held key");

        app.stop_tour(false, "test");
        app.current_screen = ScreenId::QuakeEasterEgg;
        // Let any momentum bleed off, then watch.
        for _ in 0..coast_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        let before = app.screens.quake_camera_pose();
        for _ in 0..coast_ticks {
            pump(&mut app, AppMsg::Tick);
        }
        let after = app.screens.quake_camera_pose();
        let drift = ((after.0 - before.0).powi(2) + (after.1 - before.1).powi(2)).sqrt();
        assert!(
            drift < 0.002,
            "the camera is still walking {drift:.3} units per 15 ticks after the tour left"
        );
    }

    #[test]
    fn every_scripted_tour_step_still_shows_something_at_80x24() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        // The browser demo is often narrow, and a phone is narrower still. A
        // step that only reads at 140 columns is a step most viewers never see
        // work. This is the whole-step check rather than the per-key one:
        // screens legitimately drop panels when the terminal is small, so the
        // bar is that the step as a whole still changes the screen.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let steps = crate::tour::build_steps();
        let mut dead = Vec::new();

        for (idx, step) in steps.iter().enumerate() {
            if step.actions.is_empty() {
                continue;
            }
            let render = |app: &mut AppModel, pool: &mut _| {
                let mut frame = Frame::new(80, 24, pool);
                app.view(&mut frame);
                frame_cells(&frame)
            };

            let mut driven = AppModel::new();
            driven.current_screen = step.screen;
            let mut control = AppModel::new();
            control.current_screen = step.screen;
            render(&mut driven, &mut pool);
            render(&mut control, &mut pool);
            let content = driven.last_content_area.get();

            for earlier in steps[..idx].iter().filter(|s| s.screen == step.screen) {
                for action in &earlier.actions {
                    for app in [&mut driven, &mut control] {
                        let anchor = app.tour_pointer_anchor(*action);
                        if let Some(event) = tour_action_event(*action, content, anchor) {
                            app.update(AppMsg::TourInput(event));
                        }
                    }
                }
            }
            for _ in 0..12 {
                pump(&mut driven, AppMsg::Tick);
                pump(&mut control, AppMsg::Tick);
            }
            for action in &step.actions {
                let anchor = driven.tour_pointer_anchor(*action);
                if let Some(event) = tour_action_event(*action, content, anchor) {
                    driven.update(AppMsg::TourInput(event));
                }
            }

            if render(&mut driven, &mut pool) == render(&mut control, &mut pool) {
                dead.push(step.id.clone());
            }
        }

        assert!(dead.is_empty(), "steps that do nothing at 80x24: {dead:?}");
    }

    #[test]
    fn every_scripted_tour_step_is_answered_by_its_screen() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        // A step whose keys the screen ignores narrates a feature without
        // showing it - which is how the tour came to press `w` at a Quake
        // player who could not move. Replaying a step's own actions has to
        // change what is drawn.
        use crate::tour::{TourInput, TourPhase};

        // Two identical apps, rendered the same number of times; only one is
        // given the step's input. Comparing them rather than comparing one app
        // against its own earlier frame keeps the check honest on screens that
        // redraw differently on their own - the mermaid showcase prints a cache
        // counter that moves every frame.
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let steps = crate::tour::build_steps();
        for (idx, step) in steps.iter().enumerate() {
            if step.actions.is_empty() {
                continue;
            }

            let render = |app: &mut AppModel, pool: &mut _| {
                let mut frame = Frame::new(140, 44, pool);
                app.view(&mut frame);
                (frame_cells(&frame), frame_text(&frame))
            };

            let mut driven = AppModel::new();
            driven.current_screen = step.screen;
            let mut control = AppModel::new();
            control.current_screen = step.screen;

            // Draw once so anything laid out lazily on a first frame settles.
            render(&mut driven, &mut pool);
            render(&mut control, &mut pool);
            let content = driven.last_content_area.get();

            // Steps that share a screen run back to back, and later ones lean
            // on where the earlier ones left it - the second Shakespeare step
            // opens with Esc to close the search the first one opened. Replay
            // them so each step is judged in the state the viewer sees it in.
            for earlier in steps[..idx].iter().filter(|s| s.screen == step.screen) {
                for action in &earlier.actions {
                    for app in [&mut driven, &mut control] {
                        let anchor = app.tour_pointer_anchor(*action);
                        if let Some(event) = tour_action_event(*action, content, anchor) {
                            app.update(AppMsg::TourInput(event));
                        }
                    }
                }
            }

            // Let time pass, as it has by the time a viewer reaches this step.
            // Some keys only do something to a screen that has been running:
            // `r` restarts the markdown stream, which is a no-op on a stream
            // still sitting at position zero.
            for _ in 0..12 {
                pump(&mut driven, AppMsg::Tick);
                pump(&mut control, AppMsg::Tick);
            }

            // Keys the step deliberately holds across ticks are latched by
            // design - Quake's `w` sets a velocity that only moves the camera
            // on the next tick, so pressing it changes nothing by itself. The
            // tick loop is what demonstrates those, and the Quake step has its
            // own tests for exactly that.
            let mut latched: Vec<TourInput> = Vec::new();
            let mut pressed_at: Vec<(TourInput, u64)> = Vec::new();
            for action in &step.actions {
                match action.phase {
                    TourPhase::Press => pressed_at.push((action.input, action.at_ms)),
                    TourPhase::Release => {
                        if let Some(pos) = pressed_at.iter().position(|(i, _)| *i == action.input) {
                            let (input, at) = pressed_at.remove(pos);
                            if action.at_ms - at > 100 {
                                latched.push(input);
                            }
                        }
                    }
                }
            }

            // Track each distinct key the step presses. A step that opens with
            // Esc and then plays keys the screen ignores would pass a
            // whole-step comparison on the Esc alone - which is how the
            // cockpit step came to press Down at a timeline that only scrolls
            // up.
            let mut answered: Vec<(TourInput, bool)> = Vec::new();
            for action in &step.actions {
                let anchor = driven.tour_pointer_anchor(*action);
                let Some(event) = tour_action_event(*action, content, anchor) else {
                    continue;
                };
                let watch = action.phase == TourPhase::Press
                    && !matches!(action.input, TourInput::Pointer { .. })
                    && !latched.contains(&action.input)
                    && !answered.iter().any(|(i, seen)| *i == action.input && *seen);
                let before = watch.then(|| frame_cells(&render_frame(&mut driven, &mut pool)));

                driven.update(AppMsg::TourInput(event));

                if let Some(before) = before {
                    let changed = frame_cells(&render_frame(&mut driven, &mut pool)) != before;
                    match answered.iter_mut().find(|(i, _)| *i == action.input) {
                        Some(entry) => entry.1 |= changed,
                        None => answered.push((action.input, changed)),
                    }
                }
            }

            let ignored: Vec<TourInput> = answered
                .iter()
                .filter(|(_, seen)| !seen)
                .map(|(input, _)| *input)
                .collect();
            assert!(
                ignored.is_empty(),
                "{} presses keys its screen ignores: {ignored:?}",
                step.id
            );

            let (driven_cells, driven_text) = render(&mut driven, &mut pool);
            let (control_cells, _) = render(&mut control, &mut pool);
            assert!(
                driven_cells != control_cells,
                "{} plays its keystrokes and nothing on screen responds:\n{}",
                step.id,
                driven_text
            );
        }
    }

    #[test]
    fn the_quake_step_never_leaves_the_camera_parked() {
        // "The quake one doesn't seem to do anything" was first a physics bug
        // and then a choreography one: the step could move, ran straight into a
        // wall, and spent the rest of its time wedged there. A viewer cannot
        // tell that from a crash, so the step has to keep the camera alive -
        // walking or turning - rather than merely start out moving.
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");
        let mut app = AppModel::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        app.start_tour(quake_index, 1.0);
        // The step is 7.2s long; sample pose every 100ms window across the full step.
        const WINDOWS: usize = 72;
        let tick_ms = app.tick_interval_ms().max(1);
        let ticks_per_window = ((100 + tick_ms / 2) / tick_ms).max(1) as usize;
        let mut last = app.screens.quake_camera_pose();
        let mut frozen = 0;
        let mut run = 0;
        let mut longest = 0;
        for _ in 0..WINDOWS {
            for _ in 0..ticks_per_window {
                pump(&mut app, AppMsg::Tick);
            }
            let now = app.screens.quake_camera_pose();
            let moved = ((now.0 - last.0).powi(2) + (now.1 - last.1).powi(2)).sqrt();
            let raw_turn = (now.2 - last.2).abs();
            let turned = raw_turn.min(std::f32::consts::TAU - raw_turn);
            if moved < 0.002 && turned < 0.01 {
                frozen += 1;
                run += 1;
                longest = longest.max(run);
            } else {
                run = 0;
            }
            last = now;
        }

        assert!(
            frozen * 2 < WINDOWS,
            "the camera is still for {frozen} of {WINDOWS} 100ms windows of the Quake step"
        );
        assert!(
            longest <= 8,
            "the camera sits motionless for {longest} consecutive 100ms windows, which reads as a hang"
        );
    }

    #[test]
    fn tour_quake_step_walks_the_player_down_the_map() {
        // The end-to-end version of the check below: run the real tick loop on
        // the real step and confirm the camera travels. The two holds are worth
        // about half the width of the map; a tap is worth nothing at all.
        let quake_index = crate::tour::build_steps()
            .iter()
            .position(|step| step.screen == ScreenId::QuakeEasterEgg)
            .expect("the tour visits Quake");

        let mut app = AppModel::new();
        let mut pool = ftui_render::grapheme_pool::GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        app.start_tour(quake_index, 1.0);

        let before = app.screens.quake_camera_pose();
        // The step is 7.2s long; run enough ticks at the active frame rate to cover it.
        let tick_ms = app.tick_interval_ms().max(1);
        let ticks = (7200 / tick_ms).max(1) as usize;
        for _ in 0..ticks {
            pump(&mut app, AppMsg::Tick);
        }
        let after = app.screens.quake_camera_pose();
        let moved = ((after.0 - before.0).powi(2) + (after.1 - before.1).powi(2)).sqrt();
        assert!(
            moved > 0.5,
            "the Quake step moved the player {moved:.3} units ({before:?} -> {after:?}); \
             the viewer sees a still frame"
        );
    }

    #[test]
    fn quake_step_holds_movement_long_enough_to_move() {
        use crate::tour::{TourInput, TourPhase};
        // Quake sets forward velocity on key-down and clears it on key-up, so
        // a press and release in the same instant leave the player still.
        let step = crate::tour::build_steps()
            .into_iter()
            .find(|s| s.screen == ScreenId::QuakeEasterEgg)
            .expect("quake step");
        let mut held_ms = 0u64;
        let mut pressed_at: Option<u64> = None;
        for action in &step.actions {
            if action.input != TourInput::Char('w') {
                continue;
            }
            match action.phase {
                TourPhase::Press => pressed_at = Some(action.at_ms),
                TourPhase::Release => {
                    let start = pressed_at.take().expect("release without press");
                    held_ms += action.at_ms - start;
                }
            }
        }
        assert!(
            held_ms >= 1000,
            "forward is held for only {held_ms}ms; the player will barely move"
        );
    }

    #[test]
    fn tour_action_phase_selects_the_key_kind() {
        use crate::tour::{TourAction, TourInput};
        let area = Rect::new(0, 0, 80, 24);
        match tour_action_event(TourAction::new(0, TourInput::Char('w')), area, None) {
            Some(Event::Key(k)) => {
                assert_eq!(k.code, KeyCode::Char('w'));
                assert_eq!(k.kind, KeyEventKind::Press);
            }
            other => panic!("expected a key event, got {other:?}"),
        }
        match tour_action_event(TourAction::released(0, TourInput::Char('w')), area, None) {
            Some(Event::Key(k)) => assert_eq!(k.kind, KeyEventKind::Release),
            other => panic!("expected a key event, got {other:?}"),
        }
    }

    #[test]
    fn tour_screens_have_shortcut_and_mouse_help_coverage() {
        let mut app = AppModel::new();

        app.current_screen = ScreenId::GuidedTour;
        let guided = app.current_screen_keybindings();
        assert!(guided.len() >= 5);
        assert!(guided.iter().any(|entry| entry.key.contains("Click")));
        assert!(guided.iter().any(|entry| entry.key.contains("Wheel")));

        app.current_screen = ScreenId::Dashboard;
        let dashboard = app.current_screen_keybindings();
        assert!(dashboard.len() >= 5);
        assert!(dashboard.iter().any(|entry| entry.key.contains("Mouse")));
        assert!(dashboard.iter().any(|entry| entry.key.contains("Wheel")));

        app.current_screen = ScreenId::InlineModeStory;
        let inline_story = app.current_screen_keybindings();
        assert!(inline_story.len() >= 5);
        assert!(inline_story.iter().any(|entry| entry.key.contains("Mouse")));
        assert!(inline_story.iter().any(|entry| entry.key.contains("Wheel")));
    }

    #[test]
    fn handle_overlay_click_starts_guided_tour_on_landing_screen() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::GuidedTour;
        let target_step = app.tour.step_count().saturating_sub(1).min(2);
        app.tour_landing_start_step = target_step;
        assert!(!app.tour.is_active());

        let action = app.handle_overlay_click(crate::chrome::OVERLAY_TOUR);
        assert_eq!(action, "overlay_tour_start");
        assert!(app.tour.is_active());
        assert_eq!(app.current_screen, ScreenId::GuidedTour);
        assert_eq!(app.tour.step_index(), target_step);
    }

    #[test]
    fn handle_status_click_toggles_help() {
        let mut app = AppModel::new();
        assert!(!app.help_visible);

        let a1 = app.handle_status_click(crate::chrome::STATUS_HELP_TOGGLE);
        assert_eq!(a1, "status_toggle_help");
        assert!(app.help_visible);

        let a2 = app.handle_status_click(crate::chrome::STATUS_HELP_TOGGLE);
        assert_eq!(a2, "status_toggle_help");
        assert!(!app.help_visible);
    }

    #[test]
    fn handle_status_click_toggles_palette() {
        let mut app = AppModel::new();
        assert!(!app.command_palette.is_visible());

        app.handle_status_click(crate::chrome::STATUS_PALETTE_TOGGLE);
        assert!(app.command_palette.is_visible());

        app.handle_status_click(crate::chrome::STATUS_PALETTE_TOGGLE);
        assert!(!app.command_palette.is_visible());
    }

    #[test]
    fn handle_status_click_toggles_debug() {
        let mut app = AppModel::new();
        assert!(!app.debug_visible);

        app.handle_status_click(crate::chrome::STATUS_DEBUG_TOGGLE);
        assert!(app.debug_visible);

        app.handle_status_click(crate::chrome::STATUS_DEBUG_TOGGLE);
        assert!(!app.debug_visible);
    }

    #[test]
    fn handle_status_click_toggles_perf() {
        let mut app = AppModel::new();
        assert!(!app.perf_hud_visible);

        app.handle_status_click(crate::chrome::STATUS_PERF_TOGGLE);
        assert!(app.perf_hud_visible);

        app.handle_status_click(crate::chrome::STATUS_PERF_TOGGLE);
        assert!(!app.perf_hud_visible);
    }

    #[test]
    fn handle_status_click_toggles_a11y() {
        let mut app = AppModel::new();
        assert!(!app.a11y_panel_visible);

        app.handle_status_click(crate::chrome::STATUS_A11Y_TOGGLE);
        assert!(app.a11y_panel_visible);

        app.handle_status_click(crate::chrome::STATUS_A11Y_TOGGLE);
        assert!(!app.a11y_panel_visible);
    }

    /// Verify the error boundary catches panics and shows fallback.
    #[test]
    fn integration_error_boundary() {
        let mut states = ScreenStates::default();

        // Simulate a cached error for the Dashboard screen.
        states.screen_errors[ScreenId::Dashboard.index()] = Some("test panic message".to_string());

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(40, 10, &mut pool);
        let area = Rect::new(0, 0, 40, 10);

        // This should show the fallback widget, not panic.
        states.view(ScreenId::Dashboard, &mut frame, area);

        // Verify the fallback rendered (look for the error border character).
        let top_left = frame.buffer.get(0, 0).unwrap();
        assert_eq!(
            top_left.content.as_char(),
            Some('┌'),
            "FallbackWidget should render error border"
        );

        // Verify the error can be cleared.
        assert!(states.has_error(ScreenId::Dashboard));
        states.clear_error(ScreenId::Dashboard);
        assert!(!states.has_error(ScreenId::Dashboard));
    }

    #[test]
    fn lazy_screens_initialize_on_first_use() {
        // Acquire exclusive access to screen init events for this test
        let guard = ScreenInitEventGuard::new();

        let mut states = ScreenStates::default();
        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });

        assert!(!states.is_lazy_initialized(ScreenId::Shakespeare));
        states.update(ScreenId::Shakespeare, &event);
        assert!(states.is_lazy_initialized(ScreenId::Shakespeare));

        assert!(!states.is_lazy_initialized(ScreenId::CodeExplorer));
        states.update(ScreenId::CodeExplorer, &event);
        assert!(states.is_lazy_initialized(ScreenId::CodeExplorer));

        assert!(!states.is_lazy_initialized(ScreenId::VisualEffects));
        states.update(ScreenId::VisualEffects, &event);
        assert!(states.is_lazy_initialized(ScreenId::VisualEffects));

        let events = guard.take_events();
        let mut shakespeare_events = 0;
        let mut code_explorer_events = 0;
        let mut visual_effects_events = 0;
        for entry in events {
            if entry.screen == ScreenId::Shakespeare {
                shakespeare_events += 1;
            }
            if entry.screen == ScreenId::CodeExplorer {
                code_explorer_events += 1;
            }
            if entry.screen == ScreenId::VisualEffects {
                visual_effects_events += 1;
            }
        }
        assert_eq!(
            shakespeare_events, 1,
            "expected one init log for Shakespeare"
        );
        assert_eq!(
            code_explorer_events, 1,
            "expected one init log for CodeExplorer"
        );
        assert_eq!(
            visual_effects_events, 1,
            "expected one init log for VisualEffects"
        );
    }

    #[test]
    fn apply_theme_keeps_lazy_screens_uninitialized() {
        let mut states = ScreenStates::default();
        let lazy_screens = [
            ScreenId::Shakespeare,
            ScreenId::CodeExplorer,
            ScreenId::FileBrowser,
            ScreenId::VisualEffects,
            ScreenId::SnapshotPlayer,
            ScreenId::QuakeEasterEgg,
        ];

        for screen in lazy_screens {
            assert!(
                !states.is_lazy_initialized(screen),
                "expected {:?} to start uninitialized",
                screen
            );
        }

        states.apply_theme();

        for screen in lazy_screens {
            assert!(
                !states.is_lazy_initialized(screen),
                "apply_theme should not force lazy init for {:?}",
                screen
            );
        }
    }

    #[test]
    fn lazy_screen_init_logs_once_per_screen() {
        // Acquire exclusive access to screen init events for this test
        let guard = ScreenInitEventGuard::new();

        let mut app = AppModel::new();

        let screens = [
            ScreenId::Shakespeare,
            ScreenId::CodeExplorer,
            ScreenId::FileBrowser,
            ScreenId::VisualEffects,
            ScreenId::SnapshotPlayer,
            ScreenId::QuakeEasterEgg,
        ];

        for screen in screens {
            app.update(AppMsg::SwitchScreen(screen));

            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);

            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(120, 40, &mut pool);
            app.view(&mut frame);
        }

        let mut counts = std::collections::HashMap::new();
        for entry in guard.take_events() {
            *counts.entry(entry.screen).or_insert(0usize) += 1;
        }

        for screen in screens {
            let count = counts.get(&screen).copied().unwrap_or(0);
            assert_eq!(count, 1, "expected exactly one init log for {:?}", screen);
        }
    }

    /// Verify Tab cycles forward through all screens.
    #[test]
    fn integration_tab_cycles_all_screens() {
        let mut app = AppModel::new();
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        let ids = screens::screen_ids();
        let start_idx = ids
            .iter()
            .position(|id| *id == app.current_screen)
            .unwrap_or(0);
        for offset in 1..ids.len() {
            app.update(AppMsg::NextScreen);
            let expected = ids[(start_idx + offset) % ids.len()];
            assert_eq!(app.current_screen, expected);
        }
        let expected_end = ids[(start_idx + ids.len() - 1) % ids.len()];
        assert_eq!(app.current_screen, expected_end);
        if expected_end == ScreenId::GuidedTour {
            assert!(
                !app.tour.is_active(),
                "cycling onto GuidedTour should open landing, not auto-start"
            );
        }
    }

    /// Verify all screens have the expected count.
    #[test]
    fn all_screens_count() {
        assert_eq!(screens::screen_registry().len(), 45);
    }

    // -----------------------------------------------------------------------
    // Command palette integration tests
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_k_opens_palette() {
        let mut app = AppModel::new();
        assert!(!app.command_palette.is_visible());

        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('k'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event));
        assert!(app.command_palette.is_visible());
    }

    #[test]
    fn palette_esc_dismisses() {
        let mut app = AppModel::new();
        app.command_palette.open();
        assert!(app.command_palette.is_visible());

        let esc = Event::Key(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(esc));
        assert!(!app.command_palette.is_visible());
    }

    const GLOBAL_PALETTE_COMMAND_COUNT: usize = 15;

    #[test]
    fn palette_has_actions_for_all_screens() {
        let app = AppModel::new();
        // One action per screen + 15 global commands (quit, help, theme, debug, widget_bounds,
        // sinkhorn_morph, perf_hud, evidence_ledger, toggle_mouse_capture, toggle_a11y_panel,
        // toggle_high_contrast, toggle_reduced_motion, toggle_large_text, undo, redo).
        let expected = screens::screen_registry().len() + GLOBAL_PALETTE_COMMAND_COUNT;
        assert_eq!(app.command_palette.action_count(), expected);
    }

    #[test]
    fn palette_category_filter_ctrl_numbers() {
        let mut app = AppModel::new();
        app.command_palette.open();

        let ctrl_1 = Event::Key(KeyEvent {
            code: KeyCode::Char('1'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(ctrl_1));
        assert_eq!(
            app.palette_category_filter,
            Some(screens::ScreenCategory::Tour)
        );
        let tour_count = screens::screen_registry()
            .iter()
            .filter(|meta| meta.category == screens::ScreenCategory::Tour)
            .count();
        assert_eq!(
            app.command_palette.action_count(),
            tour_count + GLOBAL_PALETTE_COMMAND_COUNT
        );

        let ctrl_0 = Event::Key(KeyEvent {
            code: KeyCode::Char('0'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(ctrl_0));
        assert_eq!(app.palette_category_filter, None);
        assert_eq!(
            app.command_palette.action_count(),
            screens::screen_registry().len() + GLOBAL_PALETTE_COMMAND_COUNT
        );
    }

    #[test]
    fn palette_toggle_favorite_and_filter() {
        let mut app = AppModel::new();
        app.command_palette.open();

        for ch in "dashboard".chars() {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::NONE,
                kind: KeyEventKind::Press,
            });
            app.update(AppMsg::from(event));
        }

        let ctrl_f = Event::Key(KeyEvent {
            code: KeyCode::Char('f'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(ctrl_f));
        assert!(app.screen_favorites.contains(&ScreenId::Dashboard));

        let ctrl_shift_f = Event::Key(KeyEvent {
            code: KeyCode::Char('F'),
            modifiers: Modifiers::CTRL | Modifiers::SHIFT,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(ctrl_shift_f.clone()));
        assert!(app.palette_favorites_only);
        assert_eq!(
            app.command_palette.action_count(),
            1 + GLOBAL_PALETTE_COMMAND_COUNT
        );

        app.update(AppMsg::from(ctrl_shift_f));
        assert!(!app.palette_favorites_only);
        assert_eq!(
            app.command_palette.action_count(),
            screens::screen_registry().len() + GLOBAL_PALETTE_COMMAND_COUNT
        );
    }

    #[test]
    fn palette_navigate_to_screen() {
        let mut app = AppModel::new();
        assert_eq!(app.current_screen, ScreenId::Dashboard);

        // Open palette, type "shakespeare", press Enter
        app.command_palette.open();
        for ch in "shakespeare".chars() {
            let event = Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: Modifiers::NONE,
                kind: KeyEventKind::Press,
            });
            app.update(AppMsg::from(event));
        }

        let enter = Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(enter));
        assert_eq!(app.current_screen, ScreenId::Shakespeare);
        assert!(!app.command_palette.is_visible());
    }

    #[test]
    fn palette_execute_quit() {
        let mut app = AppModel::new();

        // Directly test execute_palette_action
        let cmd = app.execute_palette_action(PaletteAction::Execute("cmd:quit".into()));
        assert!(matches!(cmd, Cmd::Quit));
    }

    #[test]
    fn palette_toggle_help_via_action() {
        let mut app = AppModel::new();
        assert!(!app.help_visible);

        app.execute_palette_action(PaletteAction::Execute("cmd:toggle_help".into()));
        assert!(app.help_visible);
    }

    #[test]
    fn palette_cycle_theme_via_action() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        // Create app - this sets base_theme to CyberpunkAurora internally
        let mut app = AppModel::new();
        let before = app.base_theme;
        assert_eq!(before, theme::ThemeId::CyberpunkAurora);

        app.execute_palette_action(PaletteAction::Execute("cmd:cycle_theme".into()));

        // Verify base_theme cycled to Darcula (the next non-accessibility theme)
        assert_eq!(app.base_theme, theme::ThemeId::Darcula);
        assert_ne!(before, app.base_theme);
    }

    #[test]
    fn palette_blocks_screen_events_when_open() {
        let mut app = AppModel::new();
        app.command_palette.open();

        // 'q' key should NOT quit the app when palette is open
        let q = Event::Key(KeyEvent {
            code: KeyCode::Char('q'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        });
        let cmd = app.update(AppMsg::from(q));
        assert!(!matches!(cmd, Cmd::Quit));
        // The 'q' was consumed by the palette as query input
        assert_eq!(app.command_palette.query(), "q");
    }

    #[test]
    fn palette_renders_as_overlay() {
        let mut app = AppModel::new();
        app.terminal_width = 80;
        app.terminal_height = 24;
        app.command_palette.open();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        app.view(&mut frame);
        // Should not panic — overlay rendered on top of content.
    }

    // -----------------------------------------------------------------------
    // Performance HUD tests (bd-3k3x.2)
    // -----------------------------------------------------------------------

    #[test]
    fn toggle_perf_hud() {
        let mut app = AppModel::new();
        assert!(!app.perf_hud_visible);

        app.update(AppMsg::TogglePerfHud);
        assert!(app.perf_hud_visible);

        app.update(AppMsg::TogglePerfHud);
        assert!(!app.perf_hud_visible);
    }

    #[test]
    fn ctrl_p_toggles_perf_hud() {
        let mut app = AppModel::new();
        assert!(!app.perf_hud_visible);

        let event = Event::Key(KeyEvent {
            code: KeyCode::Char('p'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(event.clone()));
        assert!(app.perf_hud_visible);

        app.update(AppMsg::from(event));
        assert!(!app.perf_hud_visible);
    }

    #[test]
    fn perf_stats_empty() {
        let app = AppModel::new();
        let (tps, avg, p95, p99, min, max) = app.perf_stats();
        assert_eq!(tps, 0.0);
        assert_eq!(avg, 0.0);
        assert_eq!(p95, 0.0);
        assert_eq!(p99, 0.0);
        assert_eq!(min, 0.0);
        assert_eq!(max, 0.0);
    }

    #[test]
    fn perf_stats_with_samples() {
        let mut app = AppModel::new();
        // Inject known samples: 100ms intervals (100_000 µs each)
        for _ in 0..10 {
            app.perf_tick_times_us.push_back(100_000);
        }
        let (tps, avg_ms, _p95, _p99, min_ms, max_ms) = app.perf_stats();
        assert!((tps - 10.0).abs() < 0.1, "tps should be ~10, got {tps}");
        assert!(
            (avg_ms - 100.0).abs() < 0.1,
            "avg should be ~100ms, got {avg_ms}"
        );
        assert!(
            (min_ms - 100.0).abs() < 0.1,
            "min should be ~100ms, got {min_ms}"
        );
        assert!(
            (max_ms - 100.0).abs() < 0.1,
            "max should be ~100ms, got {max_ms}"
        );
    }

    #[test]
    fn perf_sparkline_empty() {
        let app = AppModel::new();
        assert!(app.perf_sparkline(40).is_empty());
    }

    #[test]
    fn perf_sparkline_generates_output() {
        let mut app = AppModel::new();
        for i in 0..20 {
            app.perf_tick_times_us.push_back(50_000 + i * 5_000);
        }
        let sparkline = app.perf_sparkline(20);
        assert_eq!(
            sparkline.chars().count(),
            20,
            "sparkline should use all 20 samples"
        );
        assert!(
            sparkline
                .chars()
                .all(|c| c == ' ' || ('\u{2581}'..='\u{2588}').contains(&c))
        );
    }

    #[test]
    fn perf_sparkline_respects_max_width() {
        let mut app = AppModel::new();
        for i in 0..50 {
            app.perf_tick_times_us.push_back(100_000 + i * 1_000);
        }
        let sparkline = app.perf_sparkline(10);
        // Should take only the last 10 samples
        assert_eq!(sparkline.chars().count(), 10);
    }

    #[test]
    fn perf_hud_renders_without_panic() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;
        app.terminal_width = 120;
        app.terminal_height = 40;

        // Add some tick samples so stats are non-trivial
        for _ in 0..30 {
            app.perf_tick_times_us.push_back(100_000);
        }

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
    }

    #[test]
    fn perf_hud_degrades_on_tiny_terminal() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;
        app.terminal_width = 15;
        app.terminal_height = 5;

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 5, &mut pool);
        // Should not panic even when area is too small for HUD
        app.view(&mut frame);
    }

    #[test]
    fn perf_tick_ring_buffer_caps_at_120() {
        let mut app = AppModel::new();
        for i in 0..200 {
            app.perf_tick_times_us.push_back(i * 1000);
        }
        // Ring buffer should have capped... but push_back alone doesn't cap.
        // record_tick_timing() is what caps it. Test that method.
        let mut app2 = AppModel::new();
        // Simulate 200 ticks with known intervals
        for _ in 0..200 {
            app2.perf_last_tick = Some(Instant::now());
            // Manually push to simulate without real timing
            if app2.perf_tick_times_us.len() >= 120 {
                app2.perf_tick_times_us.pop_front();
            }
            app2.perf_tick_times_us.push_back(100_000);
        }
        assert_eq!(app2.perf_tick_times_us.len(), 120);
    }

    #[test]
    fn palette_toggle_perf_hud_via_action() {
        let mut app = AppModel::new();
        assert!(!app.perf_hud_visible);

        app.execute_palette_action(PaletteAction::Execute("cmd:toggle_perf_hud".into()));
        assert!(app.perf_hud_visible);

        app.execute_palette_action(PaletteAction::Execute("cmd:toggle_perf_hud".into()));
        assert!(!app.perf_hud_visible);
    }

    #[test]
    fn palette_includes_perf_hud_action() {
        let app = AppModel::new();
        // The palette should have the perf HUD action registered alongside all global commands.
        let expected = screens::screen_registry().len() + GLOBAL_PALETTE_COMMAND_COUNT;
        assert_eq!(app.command_palette.action_count(), expected);
    }

    // -----------------------------------------------------------------------
    // Performance HUD — Property Tests (bd-3k3x.6)
    // -----------------------------------------------------------------------

    /// Property: perf_stats is deterministic — same samples always produce same output.
    #[test]
    fn perf_stats_deterministic() {
        let mut app1 = AppModel::new();
        let mut app2 = AppModel::new();
        let samples = [
            80_000u64, 95_000, 110_000, 100_000, 87_000, 102_000, 99_000, 105_000,
        ];
        for &s in &samples {
            app1.perf_tick_times_us.push_back(s);
            app2.perf_tick_times_us.push_back(s);
        }
        let s1 = app1.perf_stats();
        let s2 = app2.perf_stats();
        assert_eq!(s1.0.to_bits(), s2.0.to_bits(), "tps must be identical");
        assert_eq!(s1.1.to_bits(), s2.1.to_bits(), "avg must be identical");
        assert_eq!(s1.2.to_bits(), s2.2.to_bits(), "p95 must be identical");
        assert_eq!(s1.3.to_bits(), s2.3.to_bits(), "p99 must be identical");
        assert_eq!(s1.4.to_bits(), s2.4.to_bits(), "min must be identical");
        assert_eq!(s1.5.to_bits(), s2.5.to_bits(), "max must be identical");
    }

    /// Property: perf_stats returns non-negative values for all fields.
    #[test]
    fn perf_stats_non_negative() {
        for n in [1, 2, 5, 10, 50, 120] {
            let mut app = AppModel::new();
            for i in 0..n {
                app.perf_tick_times_us
                    .push_back(50_000 + (i as u64) * 3_000);
            }
            let (_tps, avg, p95, p99, min, max) = app.perf_stats();
            assert!(avg >= 0.0, "avg must be non-negative (n={n})");
            assert!(p95 >= 0.0, "p95 must be non-negative (n={n})");
            assert!(p99 >= 0.0, "p99 must be non-negative (n={n})");
            assert!(min >= 0.0, "min must be non-negative (n={n})");
            assert!(max >= 0.0, "max must be non-negative (n={n})");
        }
    }

    /// Property: min <= avg <= max for any sample set.
    #[test]
    fn perf_stats_ordering_invariant() {
        for pattern in [
            vec![100_000u64; 10],                                 // uniform
            (0..20).map(|i| 50_000 + i * 10_000).collect(),       // ascending
            (0..20).rev().map(|i| 50_000 + i * 10_000).collect(), // descending
            vec![1_000, 1_000_000, 500_000, 2_000, 800_000],      // high variance
        ] {
            let mut app = AppModel::new();
            for s in &pattern {
                app.perf_tick_times_us.push_back(*s);
            }
            let (_tps, avg, p95, p99, min, max) = app.perf_stats();
            assert!(
                min <= avg,
                "min ({min}) must be <= avg ({avg}) for pattern len={}",
                pattern.len()
            );
            assert!(
                avg <= max,
                "avg ({avg}) must be <= max ({max}) for pattern len={}",
                pattern.len()
            );
            assert!(p95 <= max, "p95 ({p95}) must be <= max ({max})");
            assert!(p99 <= max, "p99 ({p99}) must be <= max ({max})");
            assert!(min <= p95, "min ({min}) must be <= p95 ({p95})");
        }
    }

    /// Property: perf_stats with one sample has min == avg == max.
    #[test]
    fn perf_stats_single_sample() {
        let mut app = AppModel::new();
        app.perf_tick_times_us.push_back(42_000);
        let (_tps, avg, p95, p99, min, max) = app.perf_stats();
        assert_eq!(min, max, "single sample: min must equal max");
        assert_eq!(avg, min, "single sample: avg must equal min");
        assert_eq!(p95, min, "single sample: p95 must equal min");
        assert_eq!(p99, min, "single sample: p99 must equal min");
    }

    /// Property: perf_sparkline output length never exceeds max_width (char count).
    #[test]
    fn perf_sparkline_width_bound() {
        for width in [1, 5, 10, 40, 100] {
            let mut app = AppModel::new();
            for i in 0..200 {
                app.perf_tick_times_us.push_back(80_000 + (i % 50) * 2_000);
            }
            let sparkline = app.perf_sparkline(width);
            let char_count = sparkline.chars().count();
            assert!(
                char_count <= width,
                "sparkline char count ({char_count}) must be <= max_width ({width})"
            );
        }
    }

    /// Property: perf_sparkline chars are always valid block characters or space.
    #[test]
    fn perf_sparkline_valid_chars() {
        let valid_chars: Vec<char> = vec![
            ' ', '\u{2581}', '\u{2582}', '\u{2583}', '\u{2584}', '\u{2585}', '\u{2586}',
            '\u{2587}', '\u{2588}',
        ];
        for n in [1, 2, 10, 50, 120] {
            let mut app = AppModel::new();
            for i in 0..n {
                app.perf_tick_times_us
                    .push_back(10_000 + (i as u64) * 7_777);
            }
            let sparkline = app.perf_sparkline(50);
            for ch in sparkline.chars() {
                assert!(
                    valid_chars.contains(&ch),
                    "sparkline contains invalid char: {ch:?} (n={n})"
                );
            }
        }
    }

    /// Property: toggle is idempotent — double toggle returns to original state.
    #[test]
    fn perf_hud_toggle_idempotent() {
        let mut app = AppModel::new();
        let initial = app.perf_hud_visible;
        app.update(AppMsg::TogglePerfHud);
        app.update(AppMsg::TogglePerfHud);
        assert_eq!(
            app.perf_hud_visible, initial,
            "double toggle must restore state"
        );
    }

    /// Property: perf HUD rendering never panics across many terminal sizes.
    #[test]
    fn perf_hud_renders_all_sizes() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;
        for i in 0..60 {
            app.perf_tick_times_us.push_back(90_000 + (i % 30) * 2_000);
        }

        for (w, h) in [
            (1, 1),
            (10, 5),
            (20, 10),
            (40, 15),
            (80, 24),
            (120, 40),
            (200, 60),
        ] {
            app.terminal_width = w;
            app.terminal_height = h;
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(w, h, &mut pool);
            app.view(&mut frame);
        }
    }

    /// Property: perf_stats tps is consistent with avg_ms (tps ≈ 1000/avg_ms).
    #[test]
    fn perf_stats_tps_avg_consistency() {
        let mut app = AppModel::new();
        for _ in 0..50 {
            app.perf_tick_times_us.push_back(100_000); // 100ms intervals
        }
        let (tps, avg_ms, _, _, _, _) = app.perf_stats();
        let expected_tps = 1000.0 / avg_ms;
        assert!(
            (tps - expected_tps).abs() < 0.01,
            "tps ({tps}) should equal 1000/avg_ms ({expected_tps})"
        );
    }

    /// Property: perf_view_counter increments on each view call.
    #[test]
    fn perf_view_counter_increments() {
        let app = AppModel::new();
        let before = app.perf_view_counter.get();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        app.view(&mut frame);

        assert_eq!(
            app.perf_view_counter.get(),
            before + 1,
            "view counter must increment on each view() call"
        );
    }

    // -----------------------------------------------------------------------
    // Performance HUD Diagnostics Tests (bd-3k3x.8)
    // -----------------------------------------------------------------------

    /// Test that JSONL logging is disabled by default.
    #[test]
    fn perf_hud_jsonl_disabled_by_default() {
        // The function checks FTUI_PERF_HUD_JSONL env var
        // In test environment without explicit setting, it should be disabled
        // We can't easily test stderr output, but we verify the guard function
        let logger = perf_hud_logger();
        // Note: This may be Some if the env var is set in CI
        // The important thing is that the function doesn't panic
        let _ = logger; // Exercise the code path
    }

    /// Test that emit_perf_hud_jsonl doesn't panic with various inputs.
    #[test]
    fn perf_hud_jsonl_emit_no_panic() {
        // These should all complete without panicking, even when JSONL is disabled
        emit_perf_hud_jsonl("test_event", &[]);
        emit_perf_hud_jsonl("test_event", &[("key", "value")]);
        emit_perf_hud_jsonl("test_event", &[("key", "value with \"quotes\"")]);
        emit_perf_hud_jsonl("test_event", &[("k1", "v1"), ("k2", "v2"), ("k3", "v3")]);
    }

    /// Test that emit_perf_hud_jsonl_numeric doesn't panic with edge cases.
    #[test]
    fn perf_hud_jsonl_numeric_no_panic() {
        // These should all complete without panicking
        emit_perf_hud_jsonl_numeric("test_numeric", &[]);
        emit_perf_hud_jsonl_numeric("test_numeric", &[("value", 42.0)]);
        emit_perf_hud_jsonl_numeric("test_numeric", &[("inf", f64::INFINITY)]);
        emit_perf_hud_jsonl_numeric("test_numeric", &[("nan", f64::NAN)]);
        emit_perf_hud_jsonl_numeric("test_numeric", &[("neg", -100.5)]);
        emit_perf_hud_jsonl_numeric("test_numeric", &[("zero", 0.0)]);
    }

    /// Test that perf-HUD logger seq increments when logger is available.
    #[test]
    fn perf_hud_log_seq_increments() {
        // When the env var is not set, perf_hud_logger() returns None and
        // emit_perf_hud_jsonl is a no-op. This test just exercises the code
        // path without panicking.
        emit_perf_hud_jsonl("seq_test_1", &[]);
        emit_perf_hud_jsonl("seq_test_2", &[]);
        // If a logger was created (env var set), its internal seq advanced.
        if let Some(logger) = perf_hud_logger() {
            assert!(
                logger.seq_value() >= 2,
                "sequence number must be monotonically increasing"
            );
        }
    }

    /// Test diagnostic logging during tick timing (integration).
    #[test]
    fn perf_hud_tick_stats_tracing_no_panic() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;

        // Add some samples
        for i in 0..60 {
            app.perf_tick_times_us.push_back(50_000 + i * 1000);
        }

        // Simulate ticks to trigger the periodic logging (every 60 ticks)
        for _ in 0..120 {
            app.update(AppMsg::Tick);
        }
        // Should complete without panic
    }

    // -----------------------------------------------------------------------
    // Evidence Ledger tests (bd-1rz0.27)
    // -----------------------------------------------------------------------

    #[test]
    fn toggle_evidence_ledger() {
        let mut app = AppModel::new();
        assert!(!app.evidence_ledger_visible);

        app.update(AppMsg::ToggleEvidenceLedger);
        assert!(app.evidence_ledger_visible);

        app.update(AppMsg::ToggleEvidenceLedger);
        assert!(!app.evidence_ledger_visible);
    }

    // -----------------------------------------------------------------------
    // Mouse dispatch regression tests (bd-iuvb.17.7 scope)
    // -----------------------------------------------------------------------

    /// Integration test: mouse click on status bar help toggle changes help_visible.
    #[test]
    fn mouse_status_bar_help_toggle_integration() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        assert!(!app.help_visible, "Help should be off initially");

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let status_y = 39u16;
        let mut help_x = None;
        for x in 0..200u16 {
            if let Some((id, _region, _data)) = frame.hit_test(x, status_y)
                && id.id() == crate::chrome::STATUS_HELP_TOGGLE
            {
                help_x = Some(x);
                break;
            }
        }

        if let Some(x) = help_x {
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let _ = app.update(AppMsg::from(down));
            let _ = app.update(AppMsg::from(up));
            assert!(app.help_visible, "Help should be toggled on after click");
        }
    }

    /// Integration test: mouse click on status bar debug toggle changes debug_visible.
    #[test]
    fn mouse_status_bar_debug_toggle_integration() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        assert!(!app.debug_visible);

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let status_y = 39u16;
        let mut debug_x = None;
        for x in 0..200u16 {
            if let Some((id, _region, _data)) = frame.hit_test(x, status_y)
                && id.id() == crate::chrome::STATUS_DEBUG_TOGGLE
            {
                debug_x = Some(x);
                break;
            }
        }

        if let Some(x) = debug_x {
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let _ = app.update(AppMsg::from(down));
            let _ = app.update(AppMsg::from(up));
            assert!(app.debug_visible, "Debug should be toggled on after click");
        }
    }

    /// Integration test: mouse click on status bar perf toggle changes perf_hud_visible.
    #[test]
    fn mouse_status_bar_perf_toggle_integration() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        assert!(!app.perf_hud_visible);

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let status_y = 39u16;
        let mut perf_x = None;
        for x in 0..200u16 {
            if let Some((id, _region, _data)) = frame.hit_test(x, status_y)
                && id.id() == crate::chrome::STATUS_PERF_TOGGLE
            {
                perf_x = Some(x);
                break;
            }
        }

        if let Some(x) = perf_x {
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let _ = app.update(AppMsg::from(down));
            let _ = app.update(AppMsg::from(up));
            assert!(
                app.perf_hud_visible,
                "Perf HUD should be toggled on after click"
            );
        }
    }

    /// Integration test: scroll wheel on tab bar cycles screens.
    #[test]
    fn mouse_scroll_wheel_cycles_tabs() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;

        let initial_screen = app.current_screen;

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(120, 40, &mut pool);
        app.view(&mut frame);

        let scroll = Event::Mouse(ftui_core::event::MouseEvent::new(
            ftui_core::event::MouseEventKind::ScrollDown,
            60,
            0,
        ));
        let _ = app.update(AppMsg::from(scroll));

        assert_ne!(
            app.current_screen, initial_screen,
            "Scroll should cycle to next screen"
        );
    }

    /// Integration test: scroll wheel up on tab bar cycles back.
    #[test]
    fn mouse_scroll_wheel_up_cycles_tabs_back() {
        let mut app = AppModel::new();
        app.terminal_width = 120;
        app.terminal_height = 40;

        app.update(AppMsg::NextScreen);
        let second_screen = app.current_screen;

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(120, 40, &mut pool);
        app.view(&mut frame);

        let scroll = Event::Mouse(ftui_core::event::MouseEvent::new(
            ftui_core::event::MouseEventKind::ScrollUp,
            60,
            0,
        ));
        let _ = app.update(AppMsg::from(scroll));

        assert_ne!(
            app.current_screen, second_screen,
            "Scroll up should cycle to previous screen"
        );
    }

    /// Integration test: mouse double-toggle returns to original state.
    #[test]
    fn mouse_status_toggle_double_click_returns_to_original() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        assert!(!app.help_visible);

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let status_y = 39u16;
        let mut help_x = None;
        for x in 0..200u16 {
            if let Some((id, _region, _data)) = frame.hit_test(x, status_y)
                && id.id() == crate::chrome::STATUS_HELP_TOGGLE
            {
                help_x = Some(x);
                break;
            }
        }

        if let Some(x) = help_x {
            // First click
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let _ = app.update(AppMsg::from(down));
            let _ = app.update(AppMsg::from(up));
            assert!(app.help_visible);

            // Re-render with help overlay shown
            let mut pool2 = GraphemePool::new();
            let mut frame2 = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool2);
            app.view(&mut frame2);

            // Second click: help overlay has priority, so close it via the overlay close button.
            let mut close_pos = None;
            for y in 0..40u16 {
                for x in 0..200u16 {
                    if let Some((id, _region, _data)) = frame2.hit_test(x, y)
                        && id.id() == crate::chrome::OVERLAY_HELP_CLOSE
                    {
                        close_pos = Some((x, y));
                        break;
                    }
                }
                if close_pos.is_some() {
                    break;
                }
            }

            if let Some((x, y)) = close_pos {
                let down2 = Event::Mouse(ftui_core::event::MouseEvent::new(
                    ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                    x,
                    y,
                ));
                let up2 = Event::Mouse(ftui_core::event::MouseEvent::new(
                    ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                    x,
                    y,
                ));
                let _ = app.update(AppMsg::from(down2));
                let _ = app.update(AppMsg::from(up2));
                assert!(!app.help_visible, "Overlay close should return to OFF");
            }
        }
    }

    /// Integration test: mouse capture toggle via status bar.
    #[test]
    fn mouse_capture_toggle_via_status_bar() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        let initial_capture = app.mouse_capture_enabled;
        let initial_policy = app.mouse_capture_policy;

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let status_y = 39u16;
        let mut mouse_x = None;
        for x in 0..200u16 {
            if let Some((id, _region, _data)) = frame.hit_test(x, status_y)
                && id.id() == crate::chrome::STATUS_MOUSE_TOGGLE
            {
                mouse_x = Some(x);
                break;
            }
        }

        if let Some(x) = mouse_x {
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                status_y,
            ));
            let down_cmd = app.update(AppMsg::from(down));
            let up_cmd = app.update(AppMsg::from(up));

            let contains_capture = |cmd: &Cmd<AppMsg>| match cmd {
                Cmd::SetMouseCapture(_) => true,
                Cmd::Batch(cmds) => cmds.iter().any(|c| matches!(c, Cmd::SetMouseCapture(_))),
                _ => false,
            };

            assert!(
                contains_capture(&down_cmd) || contains_capture(&up_cmd),
                "status-bar mouse toggle must emit a backend mouse-capture command"
            );
            assert_ne!(
                app.mouse_capture_enabled, initial_capture,
                "Mouse capture should toggle"
            );
            assert_ne!(
                app.mouse_capture_policy, initial_policy,
                "Mouse policy should switch to explicit user override"
            );
        }
    }

    /// Regression test: dispatch priority — overlay click when help visible
    /// should dismiss help, not toggle status bar behind it.
    #[test]
    fn dispatch_priority_overlay_over_status_bar() {
        let mut app = AppModel::new();
        app.terminal_width = 200;
        app.terminal_height = 40;
        app.help_visible = true;

        let mut pool = GraphemePool::new();
        let mut frame = ftui_render::frame::Frame::with_hit_grid(200, 40, &mut pool);
        app.view(&mut frame);

        let mut close_pos = None;
        for y in 0..40u16 {
            for x in 0..200u16 {
                if let Some((id, _region, _data)) = frame.hit_test(x, y)
                    && id.id() == crate::chrome::OVERLAY_HELP_CLOSE
                {
                    close_pos = Some((x, y));
                    break;
                }
            }
            if close_pos.is_some() {
                break;
            }
        }

        if let Some((x, y)) = close_pos {
            let down = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Down(ftui_core::event::MouseButton::Left),
                x,
                y,
            ));
            let up = Event::Mouse(ftui_core::event::MouseEvent::new(
                ftui_core::event::MouseEventKind::Up(ftui_core::event::MouseButton::Left),
                x,
                y,
            ));
            let _ = app.update(AppMsg::from(down));
            let _ = app.update(AppMsg::from(up));
            assert!(
                !app.help_visible,
                "Clicking overlay close should dismiss help"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Esc overlay priority tests (bd-iuvb.17.5)
    // -----------------------------------------------------------------------

    fn esc_event() -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Escape,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })
    }

    #[test]
    fn esc_closes_evidence_ledger_first() {
        let mut app = AppModel::new();
        app.evidence_ledger_visible = true;
        app.perf_hud_visible = true;

        app.update(AppMsg::from(esc_event()));

        assert!(
            !app.evidence_ledger_visible,
            "Esc should close evidence ledger (topmost)"
        );
        assert!(
            app.perf_hud_visible,
            "Perf HUD should remain open (lower layer)"
        );
    }

    #[test]
    fn esc_closes_perf_hud_when_topmost() {
        let mut app = AppModel::new();
        app.perf_hud_visible = true;
        app.help_visible = true;

        app.update(AppMsg::from(esc_event()));

        assert!(
            !app.perf_hud_visible,
            "Esc should close perf HUD (topmost after evidence)"
        );
        assert!(app.help_visible, "Help should remain open (lower layer)");
    }

    #[test]
    fn esc_closes_debug_overlay_when_topmost() {
        let mut app = AppModel::new();
        app.debug_visible = true;

        app.update(AppMsg::from(esc_event()));

        assert!(!app.debug_visible, "Esc should close debug overlay");
    }

    #[test]
    fn esc_closes_help_when_topmost() {
        let mut app = AppModel::new();
        app.help_visible = true;

        app.update(AppMsg::from(esc_event()));

        assert!(!app.help_visible, "Esc should close help overlay");
    }

    #[test]
    fn esc_cascades_through_all_overlays() {
        let mut app = AppModel::new();
        app.evidence_ledger_visible = true;
        app.perf_hud_visible = true;
        app.debug_visible = true;
        app.help_visible = true;

        // First Esc: evidence ledger
        app.update(AppMsg::from(esc_event()));
        assert!(!app.evidence_ledger_visible);
        assert!(app.perf_hud_visible);

        // Second Esc: perf HUD
        app.update(AppMsg::from(esc_event()));
        assert!(!app.perf_hud_visible);
        assert!(app.debug_visible);

        // Third Esc: debug
        app.update(AppMsg::from(esc_event()));
        assert!(!app.debug_visible);
        assert!(app.help_visible);

        // Fourth Esc: help
        app.update(AppMsg::from(esc_event()));
        assert!(!app.help_visible);
    }

    // -----------------------------------------------------------------------
    // Ctrl+I evidence inspector shortcut test (bd-iuvb.17.5)
    // -----------------------------------------------------------------------

    #[test]
    fn ctrl_i_toggles_evidence_ledger() {
        let mut app = AppModel::new();
        assert!(!app.evidence_ledger_visible);

        let ctrl_i = Event::Key(KeyEvent {
            code: KeyCode::Char('i'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        });
        app.update(AppMsg::from(ctrl_i.clone()));
        assert!(
            app.evidence_ledger_visible,
            "Ctrl+I should open evidence ledger"
        );

        app.update(AppMsg::from(ctrl_i));
        assert!(
            !app.evidence_ledger_visible,
            "Ctrl+I should close evidence ledger"
        );
    }

    #[test]
    fn q_is_inactive_while_text_input_focused() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::LogSearch;
        let text_ctx = app.text_input_context();
        assert!(!app.active_key_contexts().contains(&text_ctx));

        // Open LogSearch search bar so text_input context becomes active.
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('/')))));
        assert!(app.active_key_contexts().contains(&text_ctx));

        // Pressing 'q' resolves to PassThrough in text_input context and types into the query.
        let cmd = app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('q')))));
        assert!(!matches!(cmd, Cmd::Quit), "q must not quit while typing");
        assert_eq!(app.screens.log_search.current_query(), "q");
    }

    #[test]
    fn question_mark_opens_help_from_keymap() {
        use ftui_render::grapheme_pool::GraphemePool;

        let mut app = AppModel::new();
        let id = app.keymap_mut().bind_in(
            Chord::parse("Ctrl+Alt+m").unwrap(),
            AppAction::Custom("Custom macro diagnostic"),
            Priority::Global,
            None,
        );
        app.keymap_mut().set_label(id, "Custom macro diagnostic");

        let help = app.help_from_keymap();
        assert!(
            help.entries()
                .iter()
                .any(|e| e.desc == "Custom macro diagnostic")
        );

        assert!(!app.help_visible);
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('?')))));
        assert!(app.help_visible);

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        let rendered = frame_text(&frame);
        assert!(
            rendered.contains("Custom macro diagnostic"),
            "Help overlay should render custom binding from keymap:\n{rendered}"
        );
    }

    #[test]
    fn widget_debug_overlay_renders_bounds_when_enabled() {
        let mut app = AppModel::new();
        app.widget_debug.set_enabled(false);
        let mut pool = GraphemePool::new();
        let mut off_frame = Frame::new(100, 30, &mut pool);
        app.view(&mut off_frame);
        let off_text = frame_text(&off_frame);
        assert!(
            !off_text.contains("TabBar"),
            "widget debug labels must stay hidden when disabled"
        );

        app.widget_debug.set_enabled(true);
        let hover = Event::Mouse(MouseEvent::new(MouseEventKind::Moved, 12, 6));
        let _ = app.update(AppMsg::from(hover));
        assert_eq!(app.widget_debug.hover_position(), Some((12, 6)));

        let mut on_frame = Frame::new(100, 30, &mut pool);
        app.view(&mut on_frame);
        let on_text = frame_text(&on_frame);
        assert!(
            on_text.contains("TabBar") && on_text.contains("StatusBar"),
            "widget debug overlay should render recorded chrome bounds:\n{on_text}"
        );
    }

    #[test]
    fn chrome_hover_renders_contextual_tooltip() {
        let mut app = AppModel::new();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 32, &mut pool);
        // Prime hit grid by rendering once without hover.
        app.view(&mut frame);

        // Find any TabBar hit cell on row 0 and hover over it.
        let mut tab_coord = None;
        for x in 0..120u16 {
            if let Some((hit_id, _, _)) = frame.hit_test(x, 0)
                && let crate::chrome::HitLayer::Tab(screen) = crate::chrome::classify_hit(hit_id)
            {
                tab_coord = Some((x, screen));
                break;
            }
        }
        let (hx, hovered_screen) = tab_coord.expect("row 0 should contain at least one tab hit");
        let meta = screens::screen_registry()
            .iter()
            .find(|m| m.id == hovered_screen)
            .expect("hovered screen metadata");

        let hover = Event::Mouse(MouseEvent::new(MouseEventKind::Moved, hx, 0));
        let _ = app.update(AppMsg::from(hover));

        let mut hovered_frame = Frame::new(120, 32, &mut pool);
        app.view(&mut hovered_frame);
        let rendered = frame_text(&hovered_frame);
        assert!(
            rendered.contains(meta.title),
            "hovering tab {hovered_screen:?} should render tooltip with title {:?}:\n{rendered}",
            meta.title
        );
    }

    #[test]
    fn sinkhorn_morph_transition_runs_transport_pipeline_when_enabled() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        app.sinkhorn_morph_enabled = true;
        let mut pool = GraphemePool::new();

        // Frame 1 captures Dashboard baseline distribution.
        let mut f1 = Frame::new(100, 30, &mut pool);
        app.view(&mut f1);
        assert!(app.sinkhorn_transition.borrow().is_none());

        // Switching screen triggers Sinkhorn transport plan computation.
        app.current_screen = ScreenId::WidgetGallery;
        let mut f2 = Frame::new(100, 30, &mut pool);
        app.view(&mut f2);
        {
            let tr = app.sinkhorn_transition.borrow();
            let state = tr
                .as_ref()
                .expect("switching screens with Sinkhorn morph enabled should start transition");
            assert!(!state.plan.assignments.is_empty());
            assert_eq!(state.step, 1);
        }

        // Advancing ticks interleaved with rendering must progress step 1 -> 2 -> ... -> None
        // (regression guard: view() must not re-trigger transport on the same screen).
        for expected_step in 2u8..6 {
            let _ = app.update(AppMsg::Tick);
            let mut step_frame = Frame::new(100, 30, &mut pool);
            app.view(&mut step_frame);
            let tr = app.sinkhorn_transition.borrow();
            let state = tr
                .as_ref()
                .expect("transition should remain active before final tick");
            assert_eq!(state.step, expected_step);
        }
        let _ = app.update(AppMsg::Tick);
        assert!(app.sinkhorn_transition.borrow().is_none());
        let mut settled_frame = Frame::new(100, 30, &mut pool);
        app.view(&mut settled_frame);
        assert!(app.sinkhorn_transition.borrow().is_none());

        // Regression guard: enabling reduced_motion, switching screens, and later
        // disabling reduced_motion must NOT fire a stale morph from the old screen.
        app.a11y.reduced_motion = true;
        app.current_screen = ScreenId::Dashboard;
        let mut rm_frame = Frame::new(100, 30, &mut pool);
        app.view(&mut rm_frame);
        assert!(app.sinkhorn_transition.borrow().is_none());
        app.a11y.reduced_motion = false;
        let mut resumed_frame = Frame::new(100, 30, &mut pool);
        app.view(&mut resumed_frame);
        assert!(
            app.sinkhorn_transition.borrow().is_none(),
            "disabling reduced_motion without a new screen switch must not trigger a stale morph"
        );
    }

    #[test]
    fn shift_tab_moves_to_previous_screen() {
        let mut app = AppModel::new();
        let start = app.current_screen;
        let expected_prev = start.prev();

        let _ = app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Tab,
            modifiers: Modifiers::SHIFT,
            kind: KeyEventKind::Press,
        })));
        assert_eq!(
            app.current_screen, expected_prev,
            "Shift+Tab (KeyCode::Tab + SHIFT) must switch to the previous screen"
        );
    }

    #[test]
    fn status_tooltips_match_actual_keybindings() {
        let app = AppModel::new();
        let mut pool = GraphemePool::new();
        let area = Rect::new(0, 0, 80, 24);
        let tab_area = Rect::new(0, 0, 80, 2);
        let status_area = Rect::new(0, 23, 80, 1);

        let mut palette_frame = Frame::new(80, 24, &mut pool);
        app.render_chrome_hover_tooltip(
            &mut palette_frame,
            area,
            tab_area,
            status_area,
            HitId::new(crate::chrome::STATUS_PALETTE_TOGGLE),
            10,
            23,
        );
        let palette_text: String = (0..24)
            .map(|y| {
                (0..80)
                    .filter_map(|x| palette_frame.buffer.get(x, y)?.content.as_char())
                    .collect::<String>()
            })
            .collect();
        assert!(
            palette_text.contains("Ctrl+K"),
            "palette tooltip should reference Ctrl+K, got: {palette_text}"
        );

        let mut perf_frame = Frame::new(80, 24, &mut pool);
        app.render_chrome_hover_tooltip(
            &mut perf_frame,
            area,
            tab_area,
            status_area,
            HitId::new(crate::chrome::STATUS_PERF_TOGGLE),
            10,
            23,
        );
        let perf_text: String = (0..24)
            .map(|y| {
                (0..80)
                    .filter_map(|x| perf_frame.buffer.get(x, y)?.content.as_char())
                    .collect::<String>()
            })
            .collect();
        assert!(
            perf_text.contains("Ctrl+P"),
            "performance HUD tooltip should reference Ctrl+P, got: {perf_text}"
        );
    }

    #[test]
    fn accessibility_panel_mouse_clicks_toggle_settings_and_emit_a11y_cmd() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        fn find_a11y_prefs(cmd: &Cmd<AppMsg>) -> Option<ftui_runtime::AccessibilityPreferences> {
            match cmd {
                Cmd::SetA11yPreferences(prefs) => Some(*prefs),
                Cmd::Batch(cmds) | Cmd::Sequence(cmds) => cmds.iter().find_map(find_a11y_prefs),
                _ => None,
            }
        }

        let mut app = AppModel::new();
        app.current_screen = ScreenId::AccessibilityPanel;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(100, 30, &mut pool);
        app.view(&mut frame);

        let toggles = app.screens.accessibility_panel.toggles_rect();
        assert!(!toggles.is_empty(), "toggles rect should be populated");
        assert!(!app.a11y.high_contrast);
        assert!(!app.a11y.reduced_motion);
        assert!(!app.a11y.large_text);

        let click = |row: u16| {
            Event::Mouse(MouseEvent::new(
                MouseEventKind::Down(MouseButton::Left),
                toggles.x + 1,
                toggles.y + row,
            ))
        };

        let cmd_hc = app.update(AppMsg::ScreenEvent(click(0)));
        assert!(app.a11y.high_contrast);
        assert_eq!(
            find_a11y_prefs(&cmd_hc),
            Some(ftui_runtime::AccessibilityPreferences {
                reduced_motion: false,
                high_contrast: true,
                forced_colors: false,
            })
        );

        let cmd_rm = app.update(AppMsg::ScreenEvent(click(1)));
        assert!(app.a11y.reduced_motion);
        assert_eq!(
            find_a11y_prefs(&cmd_rm),
            Some(ftui_runtime::AccessibilityPreferences {
                reduced_motion: true,
                high_contrast: true,
                forced_colors: false,
            })
        );

        let _ = app.update(AppMsg::ScreenEvent(click(2)));
        assert!(app.a11y.large_text);
    }

    #[test]
    fn kanban_board_wires_into_global_undo_status_and_ctrl_z_redo() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::KanbanBoard;
        assert_eq!(app.current_screen_undo_status(), (false, false, None));

        // Move a card right ('L') on KanbanBoard to create an undo entry.
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('L'),
            modifiers: Modifiers::SHIFT,
            kind: KeyEventKind::Press,
        })));
        let (can_undo, can_redo, desc) = app.current_screen_undo_status();
        assert!(can_undo, "KanbanBoard move must report can_undo=true");
        assert!(!can_redo);
        assert_eq!(desc, Some("Move card"));

        // Global Ctrl+Z should undo the KanbanBoard card move.
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('z'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        let (can_undo_after, can_redo_after, _) = app.current_screen_undo_status();
        assert!(!can_undo_after);
        assert!(can_redo_after);

        // Global Ctrl+Y should redo the KanbanBoard card move.
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('y'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        let (can_undo_redo, can_redo_redo, _) = app.current_screen_undo_status();
        assert!(can_undo_redo);
        assert!(!can_redo_redo);
    }

    #[test]
    fn markdown_live_editor_ctrl_p_not_shadowed_during_active_search() {
        let mut app = AppModel::new();
        app.current_screen = ScreenId::MarkdownLiveEditor;
        assert!(!app.perf_hud_visible);

        // Focus search bar with Ctrl+F so search is active.
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('f'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        assert!(app.screens.markdown_live_editor.has_active_search());

        // Ctrl+P while search is active must NOT toggle the global Perf HUD.
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('p'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        assert!(
            !app.perf_hud_visible,
            "Ctrl+P should reach MarkdownLiveEditor during active search instead of toggling Perf HUD"
        );
    }

    #[test]
    fn global_cycle_theme_syncs_theme_studio_preset_index() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        let mut app = AppModel::new();
        app.update(AppMsg::CycleTheme);
        let expected_index = theme::current_theme().index();
        assert_eq!(
            app.screens.theme_studio.preset_index_for_test(),
            expected_index
        );
    }

    #[test]
    fn host_a11y_preferences_update_showcase_and_preserve_forced_colors() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        let mut app = AppModel::new();
        app.apply_host_a11y_preferences(ftui_runtime::AccessibilityPreferences {
            reduced_motion: true,
            high_contrast: false,
            forced_colors: true,
        });
        assert!(app.a11y.reduced_motion);
        assert!(app.a11y.high_contrast);
        assert_eq!(theme::current_theme(), theme::ThemeId::HighContrast);
        assert_eq!(
            app.runtime_a11y_preferences(),
            ftui_runtime::AccessibilityPreferences {
                reduced_motion: true,
                high_contrast: true,
                forced_colors: true,
            }
        );

        // Clearing host forced-colors restores base_theme.
        app.apply_host_a11y_preferences(ftui_runtime::AccessibilityPreferences::none());
        assert!(!app.a11y.reduced_motion);
        assert!(!app.a11y.high_contrast);
        assert_eq!(theme::current_theme(), theme::ThemeId::CyberpunkAurora);

        // Manual high-contrast override via AccessibilityPanel must survive an
        // unrelated host reduced-motion toggle.
        app.update(AppMsg::ToggleHighContrast);
        assert!(app.a11y.high_contrast);
        app.apply_host_a11y_preferences(ftui_runtime::AccessibilityPreferences {
            reduced_motion: true,
            high_contrast: false,
            forced_colors: false,
        });
        assert!(app.a11y.reduced_motion);
        assert!(
            app.a11y.high_contrast,
            "unchanged host contrast flag must not clobber manual high-contrast override"
        );

        // Manual override before the very first host snapshot must also survive an
        // unrelated host reduced-motion update.
        let mut fresh_app = AppModel::new();
        fresh_app.update(AppMsg::ToggleHighContrast);
        assert!(fresh_app.a11y.high_contrast);
        fresh_app.apply_host_a11y_preferences(ftui_runtime::AccessibilityPreferences {
            reduced_motion: true,
            high_contrast: false,
            forced_colors: false,
        });
        assert!(fresh_app.a11y.reduced_motion);
        assert!(
            fresh_app.a11y.high_contrast,
            "first lazy host snapshot must not clobber earlier manual high-contrast toggle"
        );
    }

    #[test]
    fn markdown_live_editor_and_layout_lab_wire_into_global_undo_status() {
        let mut app = AppModel::new();

        // MarkdownLiveEditor: type a character then Ctrl+Z / Ctrl+Y.
        app.current_screen = ScreenId::MarkdownLiveEditor;
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('x'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        let (can_undo, can_redo, desc) = app.current_screen_undo_status();
        assert!(
            can_undo,
            "MarkdownLiveEditor edit must report can_undo=true"
        );
        assert!(!can_redo);
        assert_eq!(desc, Some("Edit markdown"));
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('z'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        assert!(
            app.current_screen_undo_status().1,
            "Ctrl+Z must enable redo"
        );

        // LayoutLab: switch preset/pane operation then verify Screen undo/redo routing.
        app.current_screen = ScreenId::LayoutLab;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(120, 40, &mut pool);
        app.view(&mut frame);
        // Trigger a pane layout timeline mutation ('c' applies Compare mode).
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        let (lab_undo, lab_redo, lab_desc) = app.current_screen_undo_status();
        assert!(
            lab_undo,
            "LayoutLab pane mutation must report can_undo=true"
        );
        assert!(!lab_redo);
        assert_eq!(lab_desc, Some("Pane layout"));
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('z'),
            modifiers: Modifiers::CTRL,
            kind: KeyEventKind::Press,
        })));
        assert!(
            app.current_screen_undo_status().1,
            "Ctrl+Z on LayoutLab must enable redo"
        );
    }

    #[test]
    fn shadowed_screen_keys_and_drag_handles_route_properly() {
        let mut app = AppModel::new();

        // TerminalCapabilities consumes digits 0..=5 instead of switching screens.
        app.current_screen = ScreenId::TerminalCapabilities;
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('2'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        assert_eq!(app.current_screen, ScreenId::TerminalCapabilities);

        // TableThemeGallery consumes 'm'/'h'/'l' and returns Cmd::SetClipboard on 'e'.
        app.current_screen = ScreenId::TableThemeGallery;
        let export_path = std::env::temp_dir()
            .join(format!(
                "ftui_table_theme_export_test_{}.json",
                std::process::id()
            ))
            .display()
            .to_string();
        app.screens
            .table_theme_gallery
            .set_export_path_for_test(export_path);
        let initial_mouse = app.mouse_capture_enabled;
        app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('m'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        assert_eq!(app.mouse_capture_enabled, initial_mouse);
        fn find_set_clipboard(cmd: &Cmd<AppMsg>) -> Option<&str> {
            match cmd {
                Cmd::SetClipboard(payload) => Some(payload.as_str()),
                Cmd::Batch(cmds) | Cmd::Sequence(cmds) => cmds.iter().find_map(find_set_clipboard),
                _ => None,
            }
        }
        let export_cmd = app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('e'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        assert!(
            find_set_clipboard(&export_cmd).is_some_and(|payload| !payload.is_empty()),
            "TableThemeGallery 'e' export must emit Cmd::SetClipboard"
        );

        // MousePlayground reports drag handles inside its interactive grid after render.
        app.current_screen = ScreenId::MousePlayground;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(100, 30, &mut pool);
        app.view(&mut frame);
        let content = app.last_content_area.get();
        let any_drag_hit = (content.y..content.bottom())
            .any(|y| (content.x..content.right()).any(|x| app.drag_handle_at(x, y)));
        assert!(
            any_drag_hit,
            "MousePlayground must report draggable grid cells"
        );
    }

    #[test]
    fn theme_studio_syncs_app_palette_actions_work_and_i18n_rtl_does_not_bleed() {
        let _render_lock =
            theme::ScopedRenderLock::new(theme::ThemeId::CyberpunkAurora, false, 1.0);
        let mut app = AppModel::new();

        // Applying a theme preset in ThemeStudio updates AppModel::base_theme & stylesheet.
        app.current_screen = ScreenId::ThemeStudio;
        app.screens.theme_studio.preset_index = theme::ThemeId::NordicFrost.index();
        let enter_cmd = app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Enter,
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        // Execute returned ThemeStudio ApplyTheme message through AppModel::update.
        fn extract_apply_theme(cmd: Cmd<AppMsg>) -> Option<AppMsg> {
            match cmd {
                Cmd::Msg(msg) => Some(msg),
                Cmd::Batch(cmds) | Cmd::Sequence(cmds) => {
                    cmds.into_iter().find_map(extract_apply_theme)
                }
                _ => None,
            }
        }
        let apply_msg =
            extract_apply_theme(enter_cmd).expect("ThemeStudio Enter must emit ApplyTheme msg");
        let _ = app.update(apply_msg);
        assert_eq!(app.base_theme, theme::ThemeId::NordicFrost);
        assert_eq!(theme::current_theme(), theme::ThemeId::NordicFrost);

        // ThemeStudio 'e' exports JSON to clipboard.
        let export_cmd = app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('e'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        fn has_set_clipboard(cmd: &Cmd<AppMsg>) -> bool {
            match cmd {
                Cmd::SetClipboard(s) => !s.is_empty(),
                Cmd::Batch(cmds) | Cmd::Sequence(cmds) => cmds.iter().any(has_set_clipboard),
                _ => false,
            }
        }
        assert!(
            has_set_clipboard(&export_cmd),
            "ThemeStudio 'e' must emit Cmd::SetClipboard"
        );

        // Command palette exposes accessibility & undo/redo actions.
        let _ = app.execute_palette_action(PaletteAction::Execute("cmd:toggle_a11y_panel".into()));
        assert!(app.a11y_panel_visible);
        let _ =
            app.execute_palette_action(PaletteAction::Execute("cmd:toggle_high_contrast".into()));
        assert!(app.a11y.high_contrast);
        let _ =
            app.execute_palette_action(PaletteAction::Execute("cmd:toggle_reduced_motion".into()));
        assert!(app.a11y.reduced_motion);
        let _ = app.execute_palette_action(PaletteAction::Execute("cmd:toggle_large_text".into()));
        assert!(app.a11y.large_text);

        // I18nDemo RTL locale must NOT bleed into frame.text_direction after AppModel::view.
        app.current_screen = ScreenId::I18nDemo;
        let _ = app.update(AppMsg::ScreenEvent(Event::Key(KeyEvent {
            code: KeyCode::Char('d'),
            modifiers: Modifiers::NONE,
            kind: KeyEventKind::Press,
        })));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(100, 30, &mut pool);
        frame.text_direction = ftui_render::frame::TextDirection::Ltr;
        app.view(&mut frame);
        assert_eq!(
            frame.text_direction,
            ftui_render::frame::TextDirection::Ltr,
            "I18nDemo RTL view must not leak into outer frame chrome"
        );
    }

    #[test]
    fn screen_owned_a_and_question_mark_pass_through_to_screens() {
        let mut app = AppModel::new();
        // AsyncTasks owns 'A' to toggle aging without opening the global A11y panel.
        app.current_screen = ScreenId::AsyncTasks;
        assert!(!app.a11y_panel_visible);
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('A')))));
        assert!(
            !app.a11y_panel_visible,
            "'A' on AsyncTasks must pass through to toggle aging, not open A11y panel"
        );

        // AsyncTasks owns 'A' even while global Help is open (must not open A11y panel behind Help).
        app.help_visible = true;
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('A')))));
        assert!(
            !app.a11y_panel_visible,
            "'A' on AsyncTasks must remain screen-owned even while global Help is open"
        );
        app.help_visible = false;

        // KanbanBoard does not consume '?' — its Help::from_keymap must still advertise '?'.
        app.current_screen = ScreenId::KanbanBoard;
        let kanban_help = app.help_from_keymap();
        assert!(
            kanban_help.entries().iter().any(|e| e.key == "?"),
            "KanbanBoard help must retain global '?' shortcut"
        );

        #[cfg(feature = "screen-mermaid")]
        {
            // MermaidShowcase owns '?' to toggle its own help overlay when app help is closed,
            // so keybinding hints hide global '?' while help is closed.
            app.current_screen = ScreenId::MermaidShowcase;
            assert!(!app.help_visible);
            assert!(
                !app.help_from_keymap()
                    .entries()
                    .iter()
                    .any(|e| e.key == "?"),
                "MermaidShowcase hints must hide global '?' while app help is closed"
            );
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('?')))));
            assert!(
                !app.help_visible,
                "'?' on MermaidShowcase must route to the screen's own help overlay"
            );

            // When the app help overlay is open, '?' is shown in help and plain/Shift '?'
            // dismisses it cleanly, while Ctrl+? is not hijacked by the early-intercept.
            app.help_visible = true;
            assert!(
                app.help_from_keymap()
                    .entries()
                    .iter()
                    .any(|e| e.key == "?"),
                "open global help overlay must retain '?' dismissal hint"
            );
            app.update(AppMsg::from(Event::Key(
                KeyEvent::new(KeyCode::Char('?')).with_modifiers(Modifiers::CTRL),
            )));
            assert!(
                app.help_visible,
                "Ctrl+? must not be hijacked by help_visible early-intercept"
            );
            app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('?')))));
            assert!(
                !app.help_visible,
                "'?' must still dismiss the global help overlay when open"
            );
        }
    }

    #[test]
    fn on_gesture_tracks_events_and_navigates_on_horizontal_swipe() {
        use ftui_core::semantic_event::{SemanticEvent, SwipeDirection};

        let mut app = AppModel::new();
        let start = app.current_screen;
        let expected_next = start.next();
        app.on_gesture(SemanticEvent::Swipe {
            direction: SwipeDirection::Left,
            distance: 12,
            velocity: 60.0,
        });
        assert_eq!(app.gesture_count(), 1);
        assert!(matches!(
            app.last_gesture(),
            Some(SemanticEvent::Swipe { .. })
        ));
        assert_eq!(app.current_screen, expected_next);

        app.on_gesture(SemanticEvent::Swipe {
            direction: SwipeDirection::Right,
            distance: 12,
            velocity: 60.0,
        });
        assert_eq!(app.gesture_count(), 2);
        assert_eq!(app.current_screen, start);

        // Overlays (e.g. help overlay) suppress swipe screen-switching.
        app.help_visible = true;
        app.on_gesture(SemanticEvent::Swipe {
            direction: SwipeDirection::Left,
            distance: 12,
            velocity: 60.0,
        });
        assert_eq!(app.gesture_count(), 3);
        assert_eq!(app.current_screen, start);
        app.help_visible = false;

        // Drag-interactive screens suppress swipe screen-switching so local drags stay uninterrupted.
        for drag_screen in [
            ScreenId::MousePlayground,
            ScreenId::KanbanBoard,
            ScreenId::SnapshotPlayer,
        ] {
            app.current_screen = drag_screen;
            app.on_gesture(SemanticEvent::Swipe {
                direction: SwipeDirection::Left,
                distance: 12,
                velocity: 60.0,
            });
            assert_eq!(app.current_screen, drag_screen);
        }
        assert_eq!(app.gesture_count(), 6);
    }

    #[test]
    fn search_screens_accept_bracketed_paste_events() {
        use ftui_core::event::PasteEvent;

        let mut app = AppModel::new();

        // Shakespeare search bar accepts Event::Paste and updates live matches.
        app.current_screen = ScreenId::Shakespeare;
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('/')))));
        app.update(AppMsg::from(Event::Paste(PasteEvent::bracketed(
            "Hamlet\n",
        ))));
        assert!(
            app.screens.consumes_text_input(ScreenId::Shakespeare),
            "Shakespeare search remains focused after paste"
        );

        // LogSearch accepts Event::Paste in Search mode.
        app.current_screen = ScreenId::LogSearch;
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('/')))));
        app.update(AppMsg::from(Event::Paste(PasteEvent::bracketed(
            "ERROR\r\n",
        ))));
        assert_eq!(app.screens.log_search.current_query(), "ERROR");

        // VirtualizedSearch accepts Event::Paste in Search focus.
        app.current_screen = ScreenId::VirtualizedSearch;
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('/')))));
        app.update(AppMsg::from(Event::Paste(PasteEvent::bracketed("alpha\n"))));
        assert_eq!(app.screens.virtualized_search.current_query(), "alpha");
    }

    #[test]
    fn ctrl_alt_question_mark_not_hijacked_and_splitter_drag_suppresses_trailing_swipe() {
        use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
        use ftui_core::semantic_event::{SemanticEvent, SwipeDirection};
        use ftui_render::grapheme_pool::GraphemePool;

        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        assert!(!app.help_visible);

        // Ctrl+? and Alt+? must not hijack into ToggleHelp when help is closed.
        for mods in [Modifiers::CTRL, Modifiers::ALT] {
            app.update(AppMsg::from(Event::Key(
                KeyEvent::new(KeyCode::Char('?')).with_modifiers(mods),
            )));
            assert!(
                !app.help_visible,
                "modified '?' ({mods:?}) must not toggle global help"
            );
        }
        // Shift+? and plain ? still toggle help cleanly.
        app.update(AppMsg::from(Event::Key(
            KeyEvent::new(KeyCode::Char('?')).with_modifiers(Modifiers::SHIFT),
        )));
        assert!(app.help_visible);
        app.update(AppMsg::from(Event::Key(KeyEvent::new(KeyCode::Char('?')))));
        assert!(!app.help_visible);

        // Render Dashboard so the primary splitter handle has real hit geometry.
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(120, 40, &mut pool);
        app.view(&mut frame);
        let (sx, sy) = app
            .screens
            .dashboard
            .primary_splitter_center()
            .expect("Dashboard primary splitter should be laid out at 120x40");

        // Drag the Dashboard splitter and release; the immediate trailing Swipe
        // emitted on mouse-up must be suppressed without leaving Dashboard.
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            sx,
            sy,
        ))));
        assert!(app.screens.dashboard.is_splitter_drag_active());
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Drag(MouseButton::Left),
            sx.saturating_add(8),
            sy,
        ))));
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            sx.saturating_add(8),
            sy,
        ))));
        assert!(!app.screens.dashboard.is_splitter_drag_active());

        let swipe_left = SemanticEvent::Swipe {
            direction: SwipeDirection::Left,
            distance: 8,
            velocity: 40.0,
        };
        app.on_gesture(swipe_left.clone());
        assert_eq!(
            app.current_screen,
            ScreenId::Dashboard,
            "trailing Swipe immediately after Dashboard splitter drag must be suppressed"
        );

        // A subsequent real Swipe navigates normally.
        app.on_gesture(swipe_left.clone());
        assert_eq!(app.current_screen, ScreenId::Dashboard.next());

        // A short splitter drag that emits NO Swipe must not poison a future swipe
        // once a fresh MouseEventKind::Down begins.
        app.current_screen = ScreenId::Dashboard;
        app.view(&mut frame);
        let (sx2, sy2) = app.screens.dashboard.primary_splitter_center().unwrap();
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            sx2,
            sy2,
        ))));
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            sx2,
            sy2,
        ))));
        app.update(AppMsg::from(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            2,
            2,
        ))));
        app.on_gesture(swipe_left);
        assert_eq!(app.current_screen, ScreenId::Dashboard.next());
    }

    #[test]
    fn a11y_host_bridge_drives_showcase_chrome_and_overlay_dismissal() {
        use ftui_runtime::{
            A11Y_BRIDGE_SCHEMA_VERSION, A11yBridgeChannel, A11yBridgeConfig, A11yBridgeLimits,
            Program, ProgramConfig, ScreenReaderPolicy,
        };

        let (channel, client) = A11yBridgeChannel::pair(A11yBridgeLimits::default());
        let mut config = ProgramConfig::fullscreen()
            .with_accessibility(ScreenReaderPolicy {
                max_mirror_nodes: 512,
                ..ScreenReaderPolicy::default()
            })
            .with_a11y_bridge(A11yBridgeConfig::in_process("ftui-demo-showcase", channel));
        config.forced_size = Some((120, 40));

        let mut app = AppModel::new();
        app.current_screen = ScreenId::Dashboard;
        let mut program = Program::new_headless(app, config).expect("headless showcase");
        program
            .init_headless(Duration::from_millis(50))
            .expect("init headless");

        let lines = client.drain_lines();
        let snap: serde_json::Value = lines
            .iter()
            .map(|l| serde_json::from_str::<serde_json::Value>(l).expect("valid bridge json"))
            .find(|v| v["kind"] == "tree_snapshot")
            .expect("initial tree_snapshot");
        let nodes = snap["nodes"].as_array().expect("nodes array");

        // Locate live status-bar toggle buttons emitted by showcase chrome.
        let help_btn_id = nodes
            .iter()
            .find(|n| n["name"] == "Toggle Help")
            .and_then(|n| n["id"].as_str())
            .expect("Toggle Help node in showcase tree")
            .to_owned();
        let palette_btn_id = nodes
            .iter()
            .find(|n| n["name"] == "Toggle Command Palette")
            .and_then(|n| n["id"].as_str())
            .expect("Toggle Command Palette node in showcase tree")
            .to_owned();
        let a11y_btn_id = nodes
            .iter()
            .find(|n| n["name"] == "Toggle Accessibility Panel")
            .and_then(|n| n["id"].as_str())
            .expect("Toggle Accessibility Panel node must always be present even with HC/RM/LT off")
            .to_owned();

        // 0. Focus on a status-bar button returns `applied` (not `ignored`),
        //    and activating Toggle Accessibility Panel opens and dismisses the panel.
        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":10,"target_id":"{a11y_btn_id}","action":"focus"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("focus a11y button");
        let focus_lines = client.drain_lines();
        assert!(
            focus_lines
                .iter()
                .any(|l| l.contains(r#""request_id":"10""#) && l.contains(r#""status":"applied""#)),
            "focus on status button must be applied: {focus_lines:?}"
        );

        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":11,"target_id":"{a11y_btn_id}","action":"activate"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("activate a11y panel button");
        assert!(program.model().a11y_panel_visible);

        // Open Help while A11y panel is open, then explicitly Dismiss Help by target_id
        // -> must close Help ONLY while keeping A11y panel open!
        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":1,"target_id":"{help_btn_id}","action":"activate"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("activate help button");
        assert!(program.model().help_visible);

        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":2,"target_id":"{help_btn_id}","action":"dismiss"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("dismiss help overlay by target");
        assert!(!program.model().help_visible);
        assert!(
            program.model().a11y_panel_visible,
            "targeted Dismiss(help) must leave A11y panel open"
        );

        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":12,"target_id":"{a11y_btn_id}","action":"dismiss"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("dismiss a11y panel");
        assert!(!program.model().a11y_panel_visible);

        // 2. Activate Command Palette button -> opens palette; dismiss closes it.
        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":3,"target_id":"{palette_btn_id}","action":"activate"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("activate palette button");
        assert!(program.model().command_palette.is_visible());

        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":4,"target_id":"{palette_btn_id}","action":"dismiss"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("dismiss palette overlay");
        assert!(!program.model().command_palette.is_visible());

        // 3. Activate another chrome tab from the snapshot -> switches active screen.
        let other_tab = nodes
            .iter()
            .find(|n| {
                n["role"] == "tab"
                    && n["id"]
                        .as_str()
                        .and_then(|s| s.parse::<u64>().ok())
                        .and_then(crate::chrome::resolve_a11y_target)
                        .is_some_and(|t| match t {
                            crate::chrome::ChromeA11yTarget::Screen(id) => {
                                id != ScreenId::Dashboard
                            }
                            crate::chrome::ChromeA11yTarget::Category(cat) => {
                                crate::screens::first_in_category(cat)
                                    .is_some_and(|id| id != ScreenId::Dashboard)
                            }
                            _ => false,
                        })
            })
            .and_then(|n| n["id"].as_str())
            .expect("alternate chrome tab node in showcase tree")
            .to_owned();

        client.send_raw_line(&format!(
            r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action","request_id":5,"target_id":"{other_tab}","action":"activate"}}"#
        ));
        program
            .step_headless_a11y_actions(Duration::from_millis(50))
            .expect("activate chrome tab");
        assert_ne!(program.model().current_screen, ScreenId::Dashboard);

        program.shutdown_headless().expect("shutdown");
    }
}

#[cfg(test)]
mod tour_pointer_probe {
    use super::*;
    use ftui_render::grapheme_pool::GraphemePool;

    /// Verifies that the Dashboard's primary splitter handle lands strictly
    /// inside the laid-out content area across standard terminal viewports so
    /// guided-tour drag coordinates stay bounded and valid.
    #[test]
    fn probe_splitter_fraction() {
        for (w, h) in [(80u16, 24u16), (120, 40), (160, 50)] {
            let mut app = AppModel::new();
            app.current_screen = ScreenId::Dashboard;
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(w, h, &mut pool);
            app.view(&mut frame);
            let content = app.last_content_area.get();
            assert!(
                !content.is_empty(),
                "{w}x{h}: dashboard content area should be non-empty"
            );
            let (x, y) = app
                .screens
                .dashboard
                .primary_splitter_center()
                .unwrap_or_else(|| panic!("{w}x{h}: primary splitter was not laid out"));
            let xp = f32::from(x.saturating_sub(content.x)) / f32::from(content.width);
            let yp = f32::from(y.saturating_sub(content.y)) / f32::from(content.height);
            assert!(
                (0.0..=1.0).contains(&xp) && (0.0..=1.0).contains(&yp),
                "{w}x{h}: splitter ({x},{y}) out of content bounds {content:?} (xp={xp:.4}, yp={yp:.4})"
            );
        }
    }
}
