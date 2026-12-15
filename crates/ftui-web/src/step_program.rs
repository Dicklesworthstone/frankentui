#![forbid(unsafe_code)]

//! Step-based WASM program runner for FrankenTUI.
//!
//! [`StepProgram`] drives an [`ftui_runtime::program::Model`] through
//! init / event / update / view / present cycles without threads or blocking.
//! The host (JavaScript) controls the event loop:
//!
//! 1. Push events via [`StepProgram::push_event`].
//! 2. Advance time via [`StepProgram::advance_time`].
//! 3. Call [`StepProgram::step`] to process one batch of events and render.
//! 4. Read the rendered buffer via [`StepProgram::take_outputs`].
//!
//! # Accessibility
//!
//! Opt in with [`StepProgram::with_accessibility`]. Each rendered frame then
//! collects the widgets' accessibility nodes, finalizes hierarchy and focus,
//! and uses the same diff/announcement policy as the native runtime. A changed
//! tree invokes [`Model::on_accessibility`] after presentation. Mutations and
//! commands from that hook are rendered on a subsequent host step, never by
//! recursively rendering inside the callback.
//!
//! Hosts can read the current tree or bounded text mirror and drain the latest
//! frame's announcements. This local channel is separate from renderer logs:
//! labels, descriptions and input values are never implicitly logged. A host
//! must forward announcements to its accessibility bridge; this runner does
//! not itself create DOM nodes or deliver operating-system accessibility events.
//!
//! # Example
//!
//! ```ignore
//! use ftui_web::step_program::StepProgram;
//! use ftui_core::event::Event;
//! use core::time::Duration;
//!
//! let mut prog = StepProgram::new(MyModel::default(), 80, 24);
//! prog.init().unwrap();
//!
//! // Host-driven frame loop
//! prog.push_event(Event::Tick).expect("tick admission");
//! prog.advance_time(Duration::from_millis(16));
//! let result = prog.step().unwrap();
//!
//! if result.rendered {
//!     let outputs = prog.take_outputs();
//!     // Send outputs.last_buffer to the renderer...
//! }
//! ```

use core::time::Duration;
use std::sync::Arc;

pub use ftui_a11y::bridge::{
    A11Y_BRIDGE_SCHEMA_VERSION, A11yAction, A11yActionOutcome, A11yActionRequest,
    A11yBridgeChannel, A11yBridgeClientHandle, A11yBridgeConfig, A11yBridgeEndpoint,
    A11yBridgeErrorCode, A11yBridgeHost, A11yBridgeLimits, A11yBridgeStats, A11yInboundMessage,
};
pub use ftui_a11y::preferences::AccessibilityPreferences;
use ftui_a11y::tree::{
    A11yTree, A11yTreeBuilder, ScreenReaderAnnouncement, ScreenReaderAnnouncements,
    ScreenReaderMirror, ScreenReaderPolicy,
};
use ftui_backend::{BackendClock, BackendEventSource, BackendPresenter};
use ftui_core::event::Event;
use ftui_render::buffer::{Buffer, DoubleBuffer};
use ftui_render::diff::BufferDiff;
use ftui_render::frame::Frame;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_runtime::locale::{Locale, LocaleContext};
pub use ftui_runtime::program::ClipboardRequest;
use ftui_runtime::program::{AccessibilityFrame, Cmd, Model};
use ftui_runtime::state_persistence::StateRegistry;
use ftui_runtime::tick_strategy::{TickDecision, TickStrategy};

use crate::{WebBackend, WebBackendError, WebOutputs, WebPresenter};

/// Run grapheme-pool GC every N rendered frames in host-driven WASM mode.
const POOL_GC_INTERVAL_FRAMES: u64 = 256;
/// Minimum supported terminal dimension.
const MIN_TERMINAL_DIMENSION: u16 = 1;
/// Maximum queued clipboard requests retained when a host does not drain them.
const MAX_CLIPBOARD_REQUESTS: usize = 64;

#[inline]
fn clamp_terminal_dimension(value: u16) -> u16 {
    if value < MIN_TERMINAL_DIMENSION {
        MIN_TERMINAL_DIMENSION
    } else {
        value
    }
}

#[inline]
fn clamp_terminal_size(width: u16, height: u16) -> (u16, u16) {
    (
        clamp_terminal_dimension(width),
        clamp_terminal_dimension(height),
    )
}

/// Result of a single [`StepProgram::step`] call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepResult {
    /// Whether the program is still running (false after `Cmd::Quit`).
    pub running: bool,
    /// Whether a frame was rendered during this step.
    pub rendered: bool,
    /// Number of events processed during this step.
    pub events_processed: u32,
    /// Accepted events still queued, including the unprocessed tail after quit.
    pub events_pending: u32,
    /// Current frame index (monotonically increasing).
    pub frame_idx: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GeometryTransition {
    from_cols: u16,
    from_rows: u16,
    to_cols: u16,
    to_rows: u16,
}

/// Host-driven, non-blocking program runner for WASM.
///
/// Wraps a [`Model`] and a [`WebBackend`], providing a step-based execution
/// model suitable for `wasm32-unknown-unknown`. No threads, no blocking, no
/// `std::time::Instant` — all I/O and time are host-driven.
///
/// # Lifecycle
///
/// 1. [`StepProgram::new`] — create with model and initial terminal size.
/// 2. [`StepProgram::init`] — call once to initialize the model and render the first frame.
/// 3. [`StepProgram::step`] — call repeatedly from the host event loop (e.g., `requestAnimationFrame`).
/// 4. Read outputs after each step via [`StepProgram::take_outputs`].
pub struct StepProgram<M: Model, P: BackendPresenter<Error = WebBackendError> = WebPresenter> {
    model: M,
    backend: WebBackend<P>,
    running: bool,
    initialized: bool,
    shutdown_called: bool,
    handling_error: bool,
    dirty: bool,
    frame_idx: u64,
    tick_rate: Option<Duration>,
    last_tick: Duration,
    tick_count: u64,
    tick_strategy: Option<Box<dyn TickStrategy>>,
    last_active_screen_for_strategy: Option<String>,
    state_registry: Option<Arc<StateRegistry>>,
    width: u16,
    height: u16,
    /// Double-buffered render target: O(1) swap instead of O(w*h) clone.
    dbl_buf: Option<DoubleBuffer>,
    /// Pending geometry transition that must force a baseline reset + full repaint marker.
    pending_geometry_transition: Option<GeometryTransition>,
    clipboard_requests: Vec<ftui_runtime::program::ClipboardRequest>,
    /// Opt-in, local accessibility channel. No builder is allocated when off.
    accessibility: Option<ScreenReaderPolicy>,
    /// Optional local assistive-technology host-adapter bridge (`InProcess` on WASM).
    a11y_bridge: Option<A11yBridgeHost>,
    /// Tracks whether at least one accessibility snapshot has been published to the bridge.
    a11y_bridge_published_initial: bool,
    /// Host accessibility preferences (reduced motion, high contrast, forced colors).
    a11y_preferences: AccessibilityPreferences,
    a11y_tree: A11yTree,
    a11y_order: Vec<u64>,
    a11y_announcements: Vec<ScreenReaderAnnouncement>,
    a11y_dropped: usize,
    /// Locale context governing `frame.text_direction` (defaults to global).
    locale_context: LocaleContext,
    /// True when `locale_context` is still the default thread-local global handle.
    uses_default_global_locale: bool,
    /// Last observed locale context version for reactive dirty tracking.
    locale_version: u64,
    /// Optional deterministic gesture recognizer fed by events & simulated clock.
    gesture_recognizer: Option<ftui_core::gesture::GestureRecognizer>,
}

impl<M: Model> StepProgram<M, WebPresenter> {
    /// Create a new step program with the given model and initial terminal size.
    #[must_use]
    pub fn new(model: M, width: u16, height: u16) -> Self {
        let (width, height) = clamp_terminal_size(width, height);
        Self::with_backend_inner(model, WebBackend::new(width, height), false)
    }

    /// Take the captured outputs (rendered buffer, logs), leaving empty defaults.
    pub fn take_outputs(&mut self) -> WebOutputs {
        self.backend.presenter_mut().take_outputs()
    }

    /// Read the captured outputs without consuming them.
    pub fn outputs(&self) -> &WebOutputs {
        self.backend.presenter().outputs()
    }

    /// Access the grapheme pool (needed for deterministic checksumming).
    pub fn pool(&self) -> &GraphemePool {
        self.backend.presenter().pool()
    }
}

impl<M: Model, P: BackendPresenter<Error = WebBackendError>> StepProgram<M, P> {
    /// Create a new step program with a caller-supplied [`BackendPresenter`].
    #[must_use]
    pub fn with_presenter(model: M, width: u16, height: u16, presenter: P) -> Self {
        let (width, height) = clamp_terminal_size(width, height);
        Self::with_backend_inner(
            model,
            WebBackend::with_presenter(width, height, presenter),
            false,
        )
    }

    /// Create a step program with an existing [`WebBackend`].
    #[must_use]
    pub fn with_backend(model: M, backend: WebBackend<P>) -> Self {
        Self::with_backend_inner(model, backend, true)
    }

    #[must_use]
    fn with_backend_inner(model: M, mut backend: WebBackend<P>, sync_presenter: bool) -> Self {
        let (raw_width, raw_height) = backend.events_mut().size().unwrap_or((80, 24));
        let (width, height) = clamp_terminal_size(raw_width, raw_height);
        backend.events_mut().set_size(width, height);
        if sync_presenter || (width, height) != (raw_width, raw_height) {
            backend.presenter_mut().resize(width, height);
        }
        let initial_clock = backend.clock.now_mono();
        let locale_context = LocaleContext::global();
        let locale_version = locale_context.version();
        Self {
            model,
            backend,
            running: true,
            initialized: false,
            shutdown_called: false,
            handling_error: false,
            dirty: true,
            frame_idx: 0,
            tick_rate: None,
            last_tick: initial_clock,
            tick_count: 0,
            tick_strategy: None,
            last_active_screen_for_strategy: None,
            state_registry: None,
            width,
            height,
            dbl_buf: None,
            pending_geometry_transition: None,
            clipboard_requests: Vec::new(),
            accessibility: None,
            a11y_bridge: None,
            a11y_bridge_published_initial: false,
            a11y_preferences: AccessibilityPreferences::none(),
            a11y_tree: A11yTree::empty(),
            a11y_order: Vec::new(),
            a11y_announcements: Vec::new(),
            a11y_dropped: 0,
            locale_context,
            uses_default_global_locale: true,
            locale_version,
            gesture_recognizer: None,
        }
    }

    /// Configure an explicit [`LocaleContext`] for rendered frames.
    #[must_use]
    pub fn with_locale_context(mut self, locale_context: LocaleContext) -> Self {
        self.locale_version = locale_context.version();
        self.locale_context = locale_context;
        self.uses_default_global_locale = false;
        self.dirty = true;
        self
    }

    /// Configure a fixed locale (automatically setting `frame.text_direction`).
    #[must_use]
    pub fn with_locale(mut self, locale: impl Into<Locale>) -> Self {
        self.locale_context = LocaleContext::new(locale);
        self.uses_default_global_locale = false;
        self.locale_version = self.locale_context.version();
        self.dirty = true;
        self
    }

    /// Update the active locale and mark the next step dirty when changed.
    ///
    /// Detaches from the default thread-local global context on first call so
    /// updating one `StepProgram`'s locale never pollutes sibling instances on
    /// the same thread or browser page.
    pub fn set_locale(&mut self, locale: impl Into<Locale>) {
        let locale = locale.into();
        if self.uses_default_global_locale {
            let new_context = LocaleContext::new(locale);
            let changed = self.locale_context.version() != self.locale_version
                || new_context.current_locale() != self.locale_context.current_locale()
                || new_context.direction() != self.locale_context.direction();
            self.locale_context = new_context;
            self.uses_default_global_locale = false;
            self.locale_version = self.locale_context.version();
            if changed {
                self.dirty = true;
            }
        } else {
            self.locale_context.set_locale(locale);
            self.check_locale_change();
        }
    }

    /// Access the active [`LocaleContext`].
    #[must_use]
    pub fn locale_context(&self) -> &LocaleContext {
        &self.locale_context
    }

    fn check_locale_change(&mut self) {
        let version = self.locale_context.version();
        if version != self.locale_version {
            self.locale_version = version;
            self.dirty = true;
        }
    }

    /// Attach a [`StateRegistry`] for `Cmd::SaveState` and `Cmd::RestoreState` commands.
    #[must_use]
    pub fn with_registry(mut self, registry: Arc<StateRegistry>) -> Self {
        self.state_registry = Some(registry);
        self
    }

    /// Set or clear the [`StateRegistry`] used by `Cmd::SaveState` and `Cmd::RestoreState`.
    pub fn set_state_registry(&mut self, registry: Option<Arc<StateRegistry>>) {
        self.state_registry = registry;
    }

    /// Enable deterministic gesture recognition (`Model::on_gesture`) driven by
    /// queued events and the deterministic `StepProgram` clock.
    #[must_use]
    pub fn with_gestures(mut self, config: ftui_core::gesture::GestureConfig) -> Self {
        self.gesture_recognizer = Some(ftui_core::gesture::GestureRecognizer::new(config));
        self
    }

    /// Enable, reconfigure, or disable deterministic gesture recognition.
    pub fn set_gestures(&mut self, config: Option<ftui_core::gesture::GestureConfig>) {
        self.gesture_recognizer = config.map(ftui_core::gesture::GestureRecognizer::new);
    }

    /// Access the configured [`StateRegistry`], if any.
    #[must_use]
    pub fn state_registry(&self) -> Option<&Arc<StateRegistry>> {
        self.state_registry.as_ref()
    }

    /// Attach a [`TickStrategy`] for selective background screen ticking.
    #[must_use]
    pub fn with_tick_strategy(mut self, strategy: impl TickStrategy + 'static) -> Self {
        self.tick_strategy = Some(Box::new(strategy));
        self
    }

    /// Name of the active [`TickStrategy`], if any.
    #[must_use]
    pub fn tick_strategy_name(&self) -> Option<&str> {
        self.tick_strategy.as_ref().map(|s| s.name())
    }

    /// Enable the local accessibility channel, normally before [`init`](Self::init).
    ///
    /// A host should choose either its model callback or the drain accessor
    /// for speech delivery, not forward both copies of the same transition.
    #[must_use]
    pub fn with_accessibility(mut self, policy: ScreenReaderPolicy) -> Self {
        self.set_accessibility_policy(Some(policy));
        self
    }

    /// Attach a local assistive-technology host-adapter bridge
    /// (`ftui-a11y-bridge-v1`, typically [`A11yBridgeEndpoint::InProcess`] in
    /// browser/WASM hosts). Automatically enables accessibility collection with
    /// [`ScreenReaderPolicy::default`] if currently unset.
    ///
    /// # Errors
    ///
    /// Returns [`WebBackendError::Presenter`] if starting the bridge host fails.
    pub fn with_a11y_bridge(mut self, config: A11yBridgeConfig) -> Result<Self, WebBackendError> {
        let host = A11yBridgeHost::start(config)
            .map_err(|err| WebBackendError::Presenter(err.to_string()))?;
        if self.accessibility.is_none() {
            self.accessibility = Some(ScreenReaderPolicy::default());
        }
        self.a11y_bridge = Some(host);
        self.a11y_bridge_published_initial = false;
        Ok(self)
    }

    /// Snapshot current assistive-technology bridge statistics, if attached.
    #[must_use]
    pub fn a11y_bridge_stats(&self) -> Option<A11yBridgeStats> {
        self.a11y_bridge.as_ref().map(A11yBridgeHost::stats)
    }

    /// Configure host accessibility preferences (reduced motion, high contrast,
    /// forced colors).
    #[must_use]
    pub fn with_a11y_preferences(mut self, preferences: AccessibilityPreferences) -> Self {
        self.a11y_preferences = preferences;
        self
    }

    /// Update host accessibility preferences at runtime.
    pub fn set_a11y_preferences(&mut self, preferences: AccessibilityPreferences) {
        self.a11y_preferences = preferences;
    }

    /// Active host accessibility preferences.
    #[must_use]
    pub const fn a11y_preferences(&self) -> AccessibilityPreferences {
        self.a11y_preferences
    }

    /// Enable, update, or disable accessibility collection at runtime.
    ///
    /// Disabling immediately releases the previous tree, reading order and
    /// undrained announcements. Re-enabling builds a fresh baseline on the
    /// next rendered step. Changing limits while enabled preserves the tree
    /// baseline so it does not fabricate another focus arrival. Passing the
    /// unchanged policy is a no-op, including for undrained announcements.
    pub fn set_accessibility_policy(&mut self, policy: Option<ScreenReaderPolicy>) {
        if self.accessibility == policy {
            return;
        }
        self.accessibility = policy;
        self.a11y_announcements.clear();
        self.a11y_dropped = 0;
        if policy.is_none() {
            self.a11y_tree = A11yTree::empty();
            self.a11y_order = Vec::new();
            self.a11y_announcements = Vec::new();
        }
        self.dirty = true;
    }

    /// Schedule a repaint for the next [`step`](Self::step).
    ///
    /// Only an event, a tick or an accessibility-policy change marks the frame
    /// stale. A host that reaches the model another way — [`model_mut`] to
    /// select a screen, say — leaves nothing to render, and `step` reports
    /// `rendered: false` until something else happens to arrive.
    ///
    /// [`model_mut`]: Self::model_mut
    pub fn request_redraw(&mut self) {
        self.dirty = true;
    }

    /// The active accessibility policy, or `None` when collection is disabled.
    #[must_use]
    pub fn accessibility_policy(&self) -> Option<ScreenReaderPolicy> {
        self.accessibility
    }

    /// Latest finalized tree (empty until rendering), absent when disabled.
    #[must_use]
    pub fn accessibility_tree(&self) -> Option<&A11yTree> {
        self.accessibility.map(|_| &self.a11y_tree)
    }

    /// Reading order from the latest render, independent of hash-map order.
    #[must_use]
    pub fn accessibility_order(&self) -> &[u64] {
        &self.a11y_order
    }

    /// Announcements from the latest rendered frame, unless already drained.
    ///
    /// Rendering an unchanged tree clears this batch. An idle step that does
    /// not render leaves it alone. Use the drain accessor for at-most-once
    /// forwarding rather than replaying this slice on every animation tick.
    #[must_use]
    pub fn accessibility_announcements(&self) -> &[ScreenReaderAnnouncement] {
        &self.a11y_announcements
    }

    /// Drain the latest frame's bounded batch without consuming visual output.
    ///
    /// Call after `init` and after each rendered `step`. This is a per-frame
    /// channel, not an unbounded queue of old speech: a subsequent render
    /// replaces any undrained batch. `dropped_count` reports the current
    /// frame's policy-cap drops, not missed host reads. A second drain returns
    /// an empty batch with zero drops. The model callback sees the batch before
    /// the host can drain it; hosts must avoid forwarding both channels.
    pub fn take_accessibility_announcements(&mut self) -> ScreenReaderAnnouncements {
        ScreenReaderAnnouncements {
            announcements: std::mem::take(&mut self.a11y_announcements),
            dropped_count: std::mem::take(&mut self.a11y_dropped),
        }
    }

    /// A bounded, deterministic mirror of the latest tree for a host bridge.
    ///
    /// Mirror text is not a live-region announcement. Hosts should expose it
    /// for navigation without automatically speaking the entire tree on every
    /// update. Native semantic bridges should not replay equivalent text too.
    #[must_use]
    pub fn accessibility_mirror(&self) -> Option<ScreenReaderMirror> {
        self.accessibility
            .map(|policy| self.a11y_tree.screen_reader_mirror(policy))
    }

    /// Initialize the model and render the first frame.
    ///
    /// Must be called exactly once before [`step`](Self::step).
    /// Calls `Model::init()`, executes returned commands, and presents
    /// the initial frame.
    pub fn init(&mut self) -> Result<(), WebBackendError> {
        assert!(!self.initialized, "StepProgram::init() called twice");
        self.initialized = true;
        let cmd = self.model.init();
        if let Err(err) = self.execute_cmd(cmd) {
            self.invoke_error_hook(&err.to_string(), false);
            return Err(err);
        }
        if self.running {
            self.check_screen_transition();
            self.render_frame()?;
        } else {
            self.backend.events.set_size(self.width, self.height);
        }
        Ok(())
    }

    /// Process one batch of pending events, handle ticks, and render if dirty.
    ///
    /// This is the main entry point for the host event loop. Call this after
    /// pushing events and advancing time.
    ///
    /// Returns [`StepResult`] describing what happened during the step.
    pub fn step(&mut self) -> Result<StepResult, WebBackendError> {
        assert!(self.initialized, "StepProgram::step() called before init()");

        if !self.running {
            return Ok(StepResult {
                running: false,
                rendered: false,
                events_processed: 0,
                events_pending: self.pending_events(),
                frame_idx: self.frame_idx,
            });
        }

        // 1a. Poll stationary long-press gesture deadline BEFORE draining new events so
        // a press held past the threshold still delivers LongPress even if MouseUp was
        // queued after the clock crossed the deadline.
        if self.running {
            let now = self.backend.clock.now_mono();
            if let Some(gesture) = self
                .gesture_recognizer
                .as_mut()
                .and_then(|recognizer| recognizer.check_long_press_at(now))
                && let Err(err) = self.deliver_gesture(gesture)
            {
                self.invoke_error_hook(&err.to_string(), false);
                return Err(err);
            }
        }

        // 1b. Process all pending events (only while still running; a pre-drain
        // LongPress handler may have returned Cmd::Quit and already run on_shutdown).
        let mut events_processed: u32 = 0;
        while self.running
            && let Some(event) = self.backend.events.read_event()?
        {
            events_processed += 1;
            if let Err(err) = self.handle_event(event) {
                self.invoke_error_hook(&err.to_string(), false);
                return Err(err);
            }
        }

        // 1c. Re-poll long-press deadline (idempotent; handles zero-threshold presses
        // triggered by events drained in this step).
        if self.running {
            let now = self.backend.clock.now_mono();
            if let Some(gesture) = self
                .gesture_recognizer
                .as_mut()
                .and_then(|recognizer| recognizer.check_long_press_at(now))
                && let Err(err) = self.deliver_gesture(gesture)
            {
                self.invoke_error_hook(&err.to_string(), false);
                return Err(err);
            }
        }

        // 2. Handle tick if tick_rate is set (non-zero) and enough time has elapsed.
        if self.running
            && let Some(rate) = self.tick_rate
            && !rate.is_zero()
        {
            let now = self.backend.clock.now_mono();
            let delta = now.saturating_sub(self.last_tick);
            if delta >= rate {
                // Preserve remainder when running on high-refresh displays:
                // snapping `last_tick` to the nearest boundary avoids drift and under-ticking.
                let rem_ns = delta.as_nanos() % rate.as_nanos();
                let rem = Duration::from_nanos(rem_ns as u64);
                self.last_tick = now.saturating_sub(rem);
                self.tick_count = self.tick_count.wrapping_add(1);
                let tick_count = self.tick_count;
                let mut used_screen_dispatch = false;

                // Per-screen tick dispatch using the active TickStrategy when
                // the model implements ScreenTickDispatch.
                if let Some(strategy) = self.tick_strategy.as_mut() {
                    let dispatch_snapshot = self.model.as_screen_tick_dispatch().map(|dispatch| {
                        let active = dispatch.active_screen_id();
                        let all_screens = dispatch.screen_ids();
                        (active, all_screens)
                    });

                    if let Some((active, all_screens)) = dispatch_snapshot {
                        used_screen_dispatch = true;
                        if let Some(previous_active) =
                            self.last_active_screen_for_strategy.as_deref()
                            && previous_active != active
                        {
                            strategy.on_screen_transition(previous_active, &active);
                        }
                        self.last_active_screen_for_strategy = Some(active.clone());

                        let mut tick_targets = Vec::with_capacity(all_screens.len().max(1));
                        tick_targets.push(active.clone());
                        for screen_id in all_screens {
                            if screen_id != active
                                && strategy.should_tick(&screen_id, tick_count, &active)
                                    == TickDecision::Tick
                            {
                                tick_targets.push(screen_id);
                            }
                        }

                        if let Some(dispatch) = self.model.as_screen_tick_dispatch() {
                            for screen_id in &tick_targets {
                                dispatch.tick_screen(screen_id, tick_count);
                            }
                        }
                        strategy.maintenance_tick(tick_count);
                        self.dirty = true;
                    }
                }

                if !used_screen_dispatch {
                    self.last_active_screen_for_strategy = None;
                    let msg = M::Message::from(Event::Tick);
                    let cmd = self.model.update(msg);
                    self.dirty = true;
                    if let Err(err) = self.execute_cmd(cmd) {
                        self.invoke_error_hook(&err.to_string(), false);
                        return Err(err);
                    }
                    if self.running {
                        self.check_screen_transition();
                    }
                }
            }
        }

        // 2b. Process inbound assistive-technology bridge messages (if attached).
        let mut rendered = false;
        if self.running && self.a11y_bridge.is_some() {
            rendered |= self.process_a11y_bridge_inbound()?;
        }

        // 3. Render if dirty (or if the active locale changed).
        self.check_locale_change();
        if self.running && self.dirty {
            self.render_frame()?;
            rendered = true;
        }

        if !self.running {
            // Queued resizes after quit were accepted but never processed.
            self.backend.events.set_size(self.width, self.height);
        }

        Ok(StepResult {
            running: self.running,
            rendered,
            events_processed,
            events_pending: self.pending_events(),
            frame_idx: self.frame_idx,
        })
    }

    /// Push a terminal event into the event queue.
    ///
    /// Accepted events are processed on the next [`step`](Self::step) call.
    /// Rejection leaves the queue and backend size unchanged. Capacity errors
    /// return the event; a stopped program rejects further input as unsupported.
    pub fn push_event(&mut self, event: Event) -> Result<(), WebBackendError> {
        if !self.running {
            return Err(WebBackendError::Unsupported("program has stopped"));
        }
        let event = match event {
            Event::Resize { width, height } => {
                let (width, height) = clamp_terminal_size(width, height);
                Event::Resize { width, height }
            }
            other => other,
        };
        let resize = match &event {
            Event::Resize { width, height } => Some((*width, *height)),
            _ => None,
        };
        self.backend.events_mut().push_event(event)?;
        // Publish the requested size only after its event is admitted. The
        // model and render baseline update when `step()` processes it.
        if let Some((width, height)) = resize {
            self.backend.events_mut().set_size(width, height);
        }
        Ok(())
    }

    /// Advance the deterministic clock by `dt`.
    pub fn advance_time(&mut self, dt: Duration) {
        self.backend.clock_mut().advance(dt);
    }

    /// Set the deterministic clock to an absolute time.
    pub fn set_time(&mut self, now: Duration) {
        self.backend.clock_mut().set(now);
    }

    /// Resize the terminal.
    ///
    /// Pushes a `Resize` event and updates the backend size. The resize
    /// is processed on the next [`step`](Self::step) call.
    pub fn resize(&mut self, width: u16, height: u16) -> Result<(), WebBackendError> {
        self.push_event(Event::Resize { width, height })
    }

    /// Number of accepted events awaiting processing or explicit recovery.
    #[must_use]
    pub fn pending_events(&self) -> u32 {
        self.backend.events.queued_events() as u32
    }

    /// Recover queued events in FIFO order without executing their effects.
    ///
    /// After quit, the host can retain this tail for inspection or another
    /// session. Taking pending input cancels any queued resize request and
    /// restores the backend's requested size to the last processed geometry.
    pub fn take_pending_events(&mut self) -> Vec<Event> {
        let events = self.backend.events.drain_events().collect();
        self.backend.events.set_size(self.width, self.height);
        events
    }

    /// Current deterministic clock value, independently of recording timestamps.
    #[must_use]
    pub fn time(&self) -> Duration {
        self.backend.clock.now_mono()
    }

    /// Drain clipboard effects for the host's clipboard API.
    /// Successful reads should be returned through `push_event(Event::Clipboard(...))`.
    pub fn take_clipboard_requests(&mut self) -> Vec<ftui_runtime::program::ClipboardRequest> {
        std::mem::take(&mut self.clipboard_requests)
    }

    /// Gracefully shut down the program, invoking [`Model::on_shutdown`],
    /// executing its cleanup command, shutting down any active tick strategy,
    /// and flushing/shutting down the [`BackendPresenter`] at most once.
    ///
    /// Called automatically when `Cmd::Quit` executes and safe to call again
    /// when the host tears down the runner (e.g. `ShowcaseRunner::destroy`).
    /// Error-isolated: a failure in one teardown step does not skip later
    /// cleanup, and the first error is reported via [`Model::on_error`] and
    /// returned to the caller.
    pub fn shutdown(&mut self) -> Result<(), WebBackendError> {
        let mut shutdown_error = None;
        if !self.shutdown_called {
            self.shutdown_called = true;
            let shutdown_cmd = self.model.on_shutdown();
            // Run cleanup commands returned by `on_shutdown()` before marking
            // the program stopped so `Cmd::Batch` / `Cmd::SaveState` / `Cmd::Log`
            // execute to completion (matching native `Program::shutdown_once`).
            self.running = true;
            if let Err(err) = self.execute_cmd(shutdown_cmd) {
                shutdown_error.get_or_insert(err);
            }
            if let Some(ref mut strategy) = self.tick_strategy {
                strategy.shutdown();
            }
            if let Some(ref mut bridge) = self.a11y_bridge {
                bridge.shutdown();
            }
            if let Err(err) = self.backend.presenter_mut().flush() {
                shutdown_error.get_or_insert(err);
            }
            if let Err(err) = self.backend.presenter_mut().begin_shutdown() {
                shutdown_error.get_or_insert(err);
            }
        }
        self.running = false;
        self.backend.events.set_size(self.width, self.height);
        if let Some(err) = shutdown_error {
            self.invoke_error_hook(&err.to_string(), true);
            return Err(err);
        }
        Ok(())
    }

    /// Access the model.
    pub fn model(&self) -> &M {
        &self.model
    }

    /// Mutably access the model.
    pub fn model_mut(&mut self) -> &mut M {
        &mut self.model
    }

    /// Access the backend.
    pub fn backend(&self) -> &WebBackend<P> {
        &self.backend
    }

    /// Mutably access the backend.
    pub fn backend_mut(&mut self) -> &mut WebBackend<P> {
        &mut self.backend
    }

    /// Access the active [`BackendPresenter`].
    #[must_use]
    pub const fn presenter(&self) -> &P {
        self.backend.presenter()
    }

    /// Mutably access the active [`BackendPresenter`].
    pub fn presenter_mut(&mut self) -> &mut P {
        self.backend.presenter_mut()
    }

    /// Consume the program and return its [`BackendPresenter`].
    #[must_use]
    pub fn into_presenter(self) -> P {
        self.backend.into_presenter()
    }

    /// Whether the program is still running.
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Whether the program has been initialized.
    pub fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Current frame index.
    pub fn frame_idx(&self) -> u64 {
        self.frame_idx
    }

    /// Current terminal dimensions.
    pub fn size(&self) -> (u16, u16) {
        (self.width, self.height)
    }

    /// Current tick rate, if any.
    pub fn tick_rate(&self) -> Option<Duration> {
        self.tick_rate
    }

    // --- Private helpers ---

    fn check_screen_transition(&mut self) {
        if self.tick_strategy.is_none() || !self.running {
            return;
        }
        let current_active = match self.model.as_screen_tick_dispatch() {
            Some(dispatch) => dispatch.active_screen_id(),
            None => return,
        };
        let previous = match self.last_active_screen_for_strategy.take() {
            Some(prev) => prev,
            None => {
                self.last_active_screen_for_strategy = Some(current_active);
                return;
            }
        };
        if previous == current_active {
            self.last_active_screen_for_strategy = Some(current_active);
            return;
        }
        if let Some(strategy) = self.tick_strategy.as_mut() {
            strategy.on_screen_transition(&previous, &current_active);
        }
        if let Some(dispatch) = self.model.as_screen_tick_dispatch() {
            dispatch.tick_screen(&current_active, self.tick_count);
            self.dirty = true;
        }
        self.last_active_screen_for_strategy = Some(current_active);
    }

    fn handle_event(&mut self, mut event: Event) -> Result<(), WebBackendError> {
        if let Event::Resize { width, height } = &mut event {
            let (clamped_width, clamped_height) = clamp_terminal_size(*width, *height);
            *width = clamped_width;
            *height = clamped_height;
            let (prev_width, prev_height) = (self.width, self.height);
            self.width = clamped_width;
            self.height = clamped_height;
            self.backend
                .presenter_mut()
                .resize(clamped_width, clamped_height);
            // Invalidate diff baseline for every resize signal.
            // Host-side fit/DPR/zoom transitions can require a repaint boundary
            // even when cols/rows remain numerically unchanged.
            self.dbl_buf = None;
            self.pending_geometry_transition = Some(GeometryTransition {
                from_cols: prev_width,
                from_rows: prev_height,
                to_cols: clamped_width,
                to_rows: clamped_height,
            });
        }
        let now = self.backend.clock.now_mono();
        let gestures = self
            .gesture_recognizer
            .as_mut()
            .map(|recognizer| recognizer.process_at(&event, now))
            .unwrap_or_default();
        let msg = M::Message::from(event);
        let cmd = self.model.update(msg);
        self.dirty = true;
        self.execute_cmd(cmd)?;
        if self.running {
            self.check_screen_transition();
            for gesture in gestures {
                self.deliver_gesture(gesture)?;
                if !self.running {
                    break;
                }
            }
        }
        Ok(())
    }

    fn deliver_gesture(
        &mut self,
        gesture: ftui_core::semantic_event::SemanticEvent,
    ) -> Result<(), WebBackendError> {
        if !self.running || self.shutdown_called {
            return Ok(());
        }
        let cmd = self.model.on_gesture(gesture);
        self.dirty = true;
        self.execute_cmd(cmd)?;
        if self.running {
            self.check_screen_transition();
        }
        Ok(())
    }

    fn render_frame(&mut self) -> Result<(), WebBackendError> {
        // Ensure double buffer exists; first frame triggers allocation.
        let full_repaint = self.dbl_buf.is_none();
        let geometry_transition = if full_repaint {
            self.pending_geometry_transition.take()
        } else {
            None
        };
        if self.dbl_buf.is_none() {
            self.dbl_buf = Some(DoubleBuffer::new(self.width, self.height));
        }

        // Swap: previous current becomes the diff baseline, current is cleared.
        {
            let dbl = self.dbl_buf.as_mut().unwrap();
            dbl.swap();
            dbl.current_mut().clear();
        }

        // Take the cleared buffer out for Frame construction (avoids per-frame
        // allocation). The 1×1 placeholder is trivially cheap.
        let render_buf = std::mem::replace(
            self.dbl_buf.as_mut().unwrap().current_mut(),
            Buffer::new(1, 1),
        );
        // Retain link IDs still referenced by the previous diff baseline (no-op
        // for unmanaged registries; bounds slot reuse for managed registries).
        if full_repaint {
            self.backend
                .presenter_mut()
                .pool_and_links_mut()
                .1
                .begin_frame(&[]);
        } else {
            let prev = self.dbl_buf.as_ref().unwrap().previous();
            self.backend
                .presenter_mut()
                .pool_and_links_mut()
                .1
                .begin_frame(&[prev]);
        }
        self.locale_version = self.locale_context.version();
        let text_direction = self.locale_context.direction().into();
        let mut a11y_builder = self.accessibility.map(|_| A11yTreeBuilder::new());
        let (rendered_buffer, a11y_order) = {
            let (pool, links) = self.backend.presenter_mut().pool_and_links_mut();
            let mut frame = Frame::from_buffer(render_buf, pool);
            frame.set_links(links);
            frame.text_direction = text_direction;
            if let Some(builder) = a11y_builder.as_mut() {
                frame.set_a11y(builder);
            }
            self.model.view(&mut frame);
            frame.finish_a11y();
            let order = frame.take_a11y_order();
            (frame.buffer, order)
        };
        let a11y_tree = a11y_builder.map(A11yTreeBuilder::build);

        // Move rendered buffer back into the double buffer's current slot.
        *self.dbl_buf.as_mut().unwrap().current_mut() = rendered_buffer;

        // Compute diff and present through BackendPresenter so failures propagate.
        let dbl = self.dbl_buf.as_ref().unwrap();
        let diff = if full_repaint {
            None
        } else {
            Some(BufferDiff::compute(dbl.previous(), dbl.current()))
        };

        if let Err(err) =
            self.backend
                .presenter_mut()
                .present_ui(dbl.current(), diff.as_ref(), full_repaint)
        {
            // Keep retry state sound: do not leave an unpresented buffer as the
            // next frame's diff baseline or drop pending geometry markers.
            self.pending_geometry_transition = geometry_transition;
            self.dbl_buf = None;
            self.invoke_error_hook(&err.to_string(), false);
            return Err(err);
        }

        // The frame has been presented: commit post-present frame accounting
        // before running marker logs, GC, and accessibility hooks so a failure
        // in post-present logging cannot cause frame_idx drift or a spurious
        // duplicate frame on the next step().
        self.dirty = false;
        let rendered_frame_idx = self.frame_idx;
        self.frame_idx += 1;

        let mut post_present_error = None;
        if let Some(transition) = geometry_transition
            && let Err(err) = self.emit_geometry_transition_markers(transition, rendered_frame_idx)
        {
            self.invoke_error_hook(&err.to_string(), false);
            post_present_error.get_or_insert(err);
        }

        // Periodic grapheme-pool GC. Destructure to satisfy the borrow
        // checker: backend and dbl_buf are disjoint fields.
        if self.frame_idx.is_multiple_of(POOL_GC_INTERVAL_FRAMES) {
            let Self {
                dbl_buf, backend, ..
            } = self;
            let dbl = dbl_buf.as_ref().unwrap();
            backend
                .presenter_mut()
                .pool_mut()
                .gc(&[dbl.current(), dbl.previous()]);
        }

        if self.running
            && let (Some(tree), Some(policy)) = (a11y_tree, self.accessibility)
        {
            let diff = tree.diff(&self.a11y_tree);
            let changed = !diff.is_empty();
            let raw_batch = diff.screen_reader_announcements(&tree, policy);
            let batch = self
                .a11y_preferences
                .motion_profile()
                .filter_announcements(&raw_batch);
            self.a11y_tree = tree;
            self.a11y_order = a11y_order;
            self.a11y_announcements = batch.announcements;
            self.a11y_dropped = batch.dropped_count;
            if let Some(bridge) = self.a11y_bridge.as_mut() {
                let is_initial = !self.a11y_bridge_published_initial;
                if is_initial || changed {
                    let bridge_diff = if is_initial { None } else { Some(&diff) };
                    bridge.publish_frame(
                        rendered_frame_idx,
                        &self.a11y_tree,
                        &self.a11y_order,
                        bridge_diff,
                        policy,
                        &self.a11y_announcements,
                        self.a11y_dropped,
                        self.a11y_preferences,
                    );
                    self.a11y_bridge_published_initial = true;
                }
            }
            if changed {
                // The hook may mutate model state even when it returns None.
                // Match native Program's one-follow-up-frame contract. An
                // identical subsequent tree does not invoke the hook again.
                self.dirty = true;
                let cmd = self.model.on_accessibility(AccessibilityFrame {
                    frame_idx: rendered_frame_idx,
                    tree: &self.a11y_tree,
                    order: &self.a11y_order,
                    announcements: &self.a11y_announcements,
                    dropped: self.a11y_dropped,
                });
                if let Err(err) = self.execute_cmd(cmd) {
                    self.invoke_error_hook(&err.to_string(), false);
                    post_present_error.get_or_insert(err);
                }
                if self.running {
                    self.check_screen_transition();
                }
            }
        }
        if let Some(err) = post_present_error {
            return Err(err);
        }
        Ok(())
    }

    fn process_a11y_bridge_inbound(&mut self) -> Result<bool, WebBackendError> {
        const MAX_BRIDGE_ACTIONS_PER_STEP: usize = 32;
        let mut rendered_any = false;
        for _ in 0..MAX_BRIDGE_ACTIONS_PER_STEP {
            if !self.running {
                break;
            }
            let Some(message) = self
                .a11y_bridge
                .as_mut()
                .and_then(|bridge| bridge.drain_inbound(1).into_iter().next())
            else {
                break;
            };
            match message {
                A11yInboundMessage::RequestSnapshot { request_id } => {
                    if let Some(bridge) = self.a11y_bridge.as_mut() {
                        bridge.send_current_snapshot_with_request_id(request_id);
                    }
                }
                A11yInboundMessage::Action(request) => {
                    let request_id = request.request_id;
                    let target_id = request.target_id;
                    let may_change_tree_topology =
                        matches!(request.action, A11yAction::Activate | A11yAction::Dismiss);
                    let target_state = self
                        .a11y_tree
                        .node(target_id)
                        .map(|node| node.state.disabled);

                    match target_state {
                        None => {
                            if let Some(bridge) = self.a11y_bridge.as_mut() {
                                bridge.send_action_error(
                                    Some(request_id),
                                    A11yBridgeErrorCode::UnknownTarget,
                                    "target node does not exist in active accessibility tree",
                                );
                            }
                        }
                        Some(true) if !matches!(request.action, A11yAction::ScrollIntoView) => {
                            if let Some(bridge) = self.a11y_bridge.as_mut() {
                                bridge.send_action_error(
                                    Some(request_id),
                                    A11yBridgeErrorCode::TargetDisabled,
                                    "target node is disabled",
                                );
                            }
                        }
                        Some(_) => {
                            let (outcome, cmd) = self.model.on_accessibility_action(request);
                            let has_cmd = !matches!(cmd, Cmd::None);
                            let mut applied_topology_change = false;
                            match outcome {
                                A11yActionOutcome::Applied => {
                                    self.dirty = true;
                                    applied_topology_change = may_change_tree_topology || has_cmd;
                                    if let Some(bridge) = self.a11y_bridge.as_mut() {
                                        bridge.send_action_ack(request_id, target_id, true);
                                    }
                                }
                                A11yActionOutcome::Ignored => {
                                    if let Some(bridge) = self.a11y_bridge.as_mut() {
                                        bridge.send_action_ack(request_id, target_id, false);
                                    }
                                }
                                A11yActionOutcome::Rejected { code, message } => {
                                    if let Some(bridge) = self.a11y_bridge.as_mut() {
                                        bridge.send_action_error(Some(request_id), code, &message);
                                    }
                                }
                            }
                            if let Err(err) = self.execute_cmd(cmd) {
                                self.invoke_error_hook(&err.to_string(), false);
                                return Err(err);
                            }
                            if self.running {
                                self.check_screen_transition();
                            }
                            if applied_topology_change && self.running && self.dirty {
                                self.render_frame()?;
                                rendered_any = true;
                            }
                        }
                    }
                }
            }
        }
        Ok(rendered_any)
    }

    fn emit_geometry_transition_markers(
        &mut self,
        transition: GeometryTransition,
        frame_idx: u64,
    ) -> Result<(), WebBackendError> {
        let reset_marker = format!(
            r#"{{"event":"diff_baseline_reset","reason":"geometry_transition","from_cols":{},"from_rows":{},"to_cols":{},"to_rows":{},"frame_idx":{}}}"#,
            transition.from_cols,
            transition.from_rows,
            transition.to_cols,
            transition.to_rows,
            frame_idx
        );
        let repaint_marker = format!(
            r#"{{"event":"full_repaint_boundary","reason":"geometry_transition","from_cols":{},"from_rows":{},"to_cols":{},"to_rows":{},"frame_idx":{},"full_repaint":true}}"#,
            transition.from_cols,
            transition.from_rows,
            transition.to_cols,
            transition.to_rows,
            frame_idx
        );
        let presenter = self.backend.presenter_mut();
        presenter.write_log(&reset_marker)?;
        presenter.write_log(&repaint_marker)?;
        Ok(())
    }

    /// Commands run depth-first from an explicit stack of batch iterators, in
    /// the order recursion gave. Running each `update` result recursively
    /// overflowed the stack for a model that takes one step per `Cmd::Msg`,
    /// which on wasm traps and kills the instance.
    fn execute_cmd(&mut self, cmd: Cmd<M::Message>) -> Result<(), WebBackendError> {
        let mut batches: Vec<std::vec::IntoIter<Cmd<M::Message>>> = Vec::new();
        let mut next = Some(cmd);
        loop {
            let cmd = match next.take() {
                Some(cmd) => cmd,
                None => {
                    // Resume the innermost batch. A batch stops after any
                    // command that ends the program.
                    let Some(rest) = batches.last_mut() else {
                        return Ok(());
                    };
                    if !self.running {
                        return Ok(());
                    }
                    match rest.next() {
                        Some(cmd) => cmd,
                        None => {
                            batches.pop();
                            continue;
                        }
                    }
                }
            };
            next = self.execute_one_cmd(cmd, &mut batches)?;
        }
    }

    fn invoke_error_hook(&mut self, msg: &str, allow_during_shutdown: bool) {
        if self.handling_error || (!allow_during_shutdown && self.shutdown_called) {
            return;
        }
        self.handling_error = true;
        let was_running = self.running;
        if allow_during_shutdown {
            // Allow `Cmd::Batch`/`Cmd::Sequence` returned by `Model::on_error`
            // during teardown to run to completion (matching native `Program`).
            self.running = true;
        }
        let cmd = self.model.on_error(msg);
        let _ = self.execute_cmd(cmd);
        if allow_during_shutdown {
            self.running = was_running && self.running;
        }
        self.handling_error = false;
    }

    /// Execute `cmd` for [`Self::execute_cmd`], returning the command to run
    /// next and pushing the rest of a batch onto `batches`.
    fn execute_one_cmd(
        &mut self,
        cmd: Cmd<M::Message>,
        batches: &mut Vec<std::vec::IntoIter<Cmd<M::Message>>>,
    ) -> Result<Option<Cmd<M::Message>>, WebBackendError> {
        match cmd {
            Cmd::None => {}
            Cmd::Quit => {
                self.shutdown()?;
            }
            Cmd::Msg(m) => {
                return Ok(Some(self.model.update(m)));
            }
            Cmd::Batch(cmds) | Cmd::Sequence(cmds) => {
                let mut rest = cmds.into_iter();
                let first = rest.next();
                batches.push(rest);
                return Ok(first);
            }
            Cmd::Tick(duration) => {
                if duration.is_zero() {
                    self.tick_rate = None;
                } else if self.tick_rate != Some(duration) {
                    self.tick_rate = Some(duration);
                    self.last_tick = self.backend.clock.now_mono();
                }
            }
            Cmd::Log { text, mode } => {
                self.backend
                    .presenter_mut()
                    .write_log_line_with_mode(&text, mode)?;
            }
            Cmd::Task(_spec, f) => {
                // WASM has no threads — execute tasks synchronously.
                let msg = f();
                return Ok(Some(self.model.update(msg)));
            }
            Cmd::SetMouseCapture(enabled) => {
                let mut features = self.backend.events_mut().features();
                features.mouse_capture = enabled;
                let _ = self.backend.events_mut().set_features(features);
            }
            Cmd::SetClipboard(text) => {
                if self.clipboard_requests.len() >= MAX_CLIPBOARD_REQUESTS {
                    self.clipboard_requests.remove(0);
                }
                self.clipboard_requests
                    .push(ftui_runtime::program::ClipboardRequest::Set(text));
            }
            Cmd::GetClipboard => {
                if self.clipboard_requests.len() >= MAX_CLIPBOARD_REQUESTS {
                    self.clipboard_requests.remove(0);
                }
                self.clipboard_requests
                    .push(ftui_runtime::program::ClipboardRequest::Get);
            }
            Cmd::SaveState => {
                if let Some(ref registry) = self.state_registry
                    && let Err(error) = registry.flush()
                {
                    let msg = format!("state save failed: {error}");
                    let log_res = self.backend.presenter_mut().write_log(&msg);
                    self.invoke_error_hook(&msg, false);
                    log_res?;
                }
            }
            Cmd::RestoreState => {
                if let Some(ref registry) = self.state_registry {
                    match registry.load() {
                        Ok(_) => {
                            self.dirty = true;
                        }
                        Err(error) => {
                            let msg = format!("state restore failed: {error}");
                            let log_res = self.backend.presenter_mut().write_log(&msg);
                            self.invoke_error_hook(&msg, false);
                            log_res?;
                        }
                    }
                }
            }
            Cmd::SetTickStrategy(strategy) => {
                if let Some(ref mut prev) = self.tick_strategy {
                    prev.shutdown();
                }
                self.tick_strategy = Some(strategy);
                self.last_active_screen_for_strategy = None;
            }
            Cmd::SetA11yPreferences(preferences) => {
                self.set_a11y_preferences(preferences);
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_core::event::{KeyCode, KeyEvent, KeyEventKind, Modifiers};
    use ftui_render::cell::Cell;
    use ftui_render::drawing::Draw;
    use pretty_assertions::assert_eq;

    // ---- Test model ----

    #[test]
    fn clipboard_requests_are_drained_for_host_delivery() {
        use ftui_runtime::program::ClipboardRequest;
        let mut program = StepProgram::new(new_counter(0), 10, 5);
        program.init().unwrap();
        program
            .execute_cmd(Cmd::sequence(vec![
                Cmd::set_clipboard("界"),
                Cmd::get_clipboard(),
            ]))
            .unwrap();
        assert_eq!(
            program.take_clipboard_requests(),
            [ClipboardRequest::Set("界".into()), ClipboardRequest::Get]
        );
        assert!(program.take_clipboard_requests().is_empty());
        assert_eq!(program.model.value, 0);
    }

    #[test]
    fn long_msg_and_task_chains_run_without_recursion() {
        // One step per `Cmd::Msg` or inline task. Running each `update`
        // result recursively overflowed the stack at a few thousand steps.
        struct Walker {
            steps: u32,
        }

        enum WalkMsg {
            Step(u32),
            Event,
        }

        impl From<Event> for WalkMsg {
            fn from(_: Event) -> Self {
                WalkMsg::Event
            }
        }

        impl Model for Walker {
            type Message = WalkMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    WalkMsg::Step(0) | WalkMsg::Event => Cmd::none(),
                    WalkMsg::Step(n) if n % 2 == 0 => {
                        self.steps += 1;
                        Cmd::msg(WalkMsg::Step(n - 1))
                    }
                    WalkMsg::Step(n) => {
                        self.steps += 1;
                        Cmd::task(move || WalkMsg::Step(n - 1))
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut program = StepProgram::new(Walker { steps: 0 }, 10, 5);
        program.init().unwrap();
        program
            .execute_cmd(Cmd::msg(WalkMsg::Step(200_000)))
            .unwrap();
        assert_eq!(program.model.steps, 200_000);
    }

    /// The runtime keeps several command executors — `ProgramSimulator`,
    /// this `StepProgram`, `Program` and the experimental `WasmRunner` — and a
    /// fix to one has repeatedly had to be made in all of them. Nothing held
    /// them to the same answer, so this walks random command trees through two
    /// of them and compares what the model saw.
    #[test]
    fn the_simulator_and_the_step_program_run_a_command_tree_the_same_way() {
        use ftui_runtime::ProgramSimulator;
        use std::cell::RefCell;
        use std::rc::Rc;

        /// A command tree in a form that can be replayed into both runtimes:
        /// `Cmd` holds closures and cannot be cloned.
        #[derive(Clone, Debug)]
        enum Plan {
            None,
            Msg(u32),
            Quit,
            Log(String),
            Batch(Vec<Plan>),
            Sequence(Vec<Plan>),
        }

        fn build(plan: &Plan) -> Cmd<Step> {
            match plan {
                Plan::None => Cmd::none(),
                Plan::Msg(n) => Cmd::msg(Step::Seen(*n)),
                Plan::Quit => Cmd::quit(),
                Plan::Log(text) => Cmd::log(text.clone()),
                Plan::Batch(children) => Cmd::batch(children.iter().map(build).collect::<Vec<_>>()),
                Plan::Sequence(children) => {
                    Cmd::sequence(children.iter().map(build).collect::<Vec<_>>())
                }
            }
        }

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum Step {
            Seen(u32),
            Ignored,
        }
        impl From<Event> for Step {
            fn from(_: Event) -> Self {
                Step::Ignored
            }
        }

        struct Recorder {
            plan: Plan,
            seen: Rc<RefCell<Vec<u32>>>,
        }
        impl Model for Recorder {
            type Message = Step;
            fn init(&mut self) -> Cmd<Step> {
                build(&self.plan)
            }
            fn update(&mut self, msg: Step) -> Cmd<Step> {
                if let Step::Seen(n) = msg {
                    self.seen.borrow_mut().push(n);
                }
                Cmd::none()
            }
            fn view(&self, _frame: &mut Frame) {}
        }

        // Deterministic: the same trees on every machine and every run.
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let plan = |depth: u32, id: &mut u32, rng: &mut dyn FnMut() -> u64| -> Plan {
            fn go(depth: u32, id: &mut u32, rng: &mut dyn FnMut() -> u64) -> Plan {
                match rng() % if depth == 0 { 4 } else { 6 } {
                    0 => Plan::None,
                    1 | 2 => {
                        *id += 1;
                        Plan::Msg(*id)
                    }
                    3 => {
                        if rng().is_multiple_of(6) {
                            Plan::Quit
                        } else {
                            Plan::Log(format!("log{}", rng() % 100))
                        }
                    }
                    4 => Plan::Batch((0..rng() % 4).map(|_| go(depth - 1, id, rng)).collect()),
                    _ => Plan::Sequence((0..rng() % 4).map(|_| go(depth - 1, id, rng)).collect()),
                }
            }
            go(depth, id, rng)
        };

        let (mut with_messages, mut that_quit) = (0u32, 0u32);
        for trial in 0..2_000 {
            let mut id = 0;
            let tree = plan(3, &mut id, &mut next);

            let simulator_seen = Rc::new(RefCell::new(Vec::new()));
            let mut simulator = ProgramSimulator::new(Recorder {
                plan: tree.clone(),
                seen: Rc::clone(&simulator_seen),
            });
            simulator.init();

            let step_seen = Rc::new(RefCell::new(Vec::new()));
            let mut program = StepProgram::new(
                Recorder {
                    plan: tree.clone(),
                    seen: Rc::clone(&step_seen),
                },
                80,
                24,
            );
            program.init().expect("init the step program");

            let (from_simulator, from_step) =
                (simulator_seen.borrow().clone(), step_seen.borrow().clone());
            if !from_simulator.is_empty() {
                with_messages += 1;
            }
            if !simulator.is_running() {
                that_quit += 1;
            }
            assert_eq!(
                from_simulator, from_step,
                "trial {trial}: the two runtimes delivered different messages for {tree:?}"
            );
            assert_eq!(
                simulator.is_running(),
                program.is_running(),
                "trial {trial}: the two runtimes disagreed about quitting for {tree:?}"
            );
        }

        // An equal pair of empty vectors would prove nothing.
        assert!(
            with_messages > 500 && that_quit > 50,
            "the trees were too dull to compare: {with_messages} delivered a message \
             and {that_quit} quit"
        );
    }

    struct Counter {
        value: i32,
        initialized: bool,
    }

    #[derive(Debug)]
    enum CounterMsg {
        Increment,
        Decrement,
        Reset,
        Quit,
        LogValue,
        BatchIncrement(usize),
        SpawnTask,
    }

    impl From<Event> for CounterMsg {
        fn from(event: Event) -> Self {
            match event {
                Event::Key(k) if k.code == KeyCode::Char('+') => CounterMsg::Increment,
                Event::Key(k) if k.code == KeyCode::Char('-') => CounterMsg::Decrement,
                Event::Key(k) if k.code == KeyCode::Char('r') => CounterMsg::Reset,
                Event::Key(k) if k.code == KeyCode::Char('q') => CounterMsg::Quit,
                Event::Tick => CounterMsg::Increment,
                _ => CounterMsg::Increment,
            }
        }
    }

    impl Model for Counter {
        type Message = CounterMsg;

        fn init(&mut self) -> Cmd<Self::Message> {
            self.initialized = true;
            Cmd::none()
        }

        fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
            match msg {
                CounterMsg::Increment => {
                    self.value += 1;
                    Cmd::none()
                }
                CounterMsg::Decrement => {
                    self.value -= 1;
                    Cmd::none()
                }
                CounterMsg::Reset => {
                    self.value = 0;
                    Cmd::none()
                }
                CounterMsg::Quit => Cmd::quit(),
                CounterMsg::LogValue => Cmd::log(format!("value={}", self.value)),
                CounterMsg::BatchIncrement(n) => {
                    let cmds: Vec<_> = (0..n).map(|_| Cmd::msg(CounterMsg::Increment)).collect();
                    Cmd::batch(cmds)
                }
                CounterMsg::SpawnTask => Cmd::task(|| CounterMsg::Increment),
            }
        }

        fn view(&self, frame: &mut Frame) {
            let text = format!("Count: {}", self.value);
            for (i, c) in text.chars().enumerate() {
                if (i as u16) < frame.width() {
                    frame.buffer.set_raw(i as u16, 0, Cell::from_char(c));
                }
            }
        }
    }

    /// Test model that emits a new combining-mark grapheme each frame.
    ///
    /// Used to verify periodic grapheme-pool GC in `StepProgram`.
    struct GraphemeChurn {
        value: u32,
    }

    impl Model for GraphemeChurn {
        type Message = CounterMsg;

        fn init(&mut self) -> Cmd<Self::Message> {
            Cmd::none()
        }

        fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
            if let CounterMsg::Increment = msg {
                self.value = self.value.wrapping_add(1);
            }
            Cmd::none()
        }

        fn view(&self, frame: &mut Frame) {
            let base = char::from_u32(0x4e00 + (self.value % 2048)).unwrap_or('字');
            let text = format!("{base}\u{0301}");
            frame.print_text(0, 0, &text, Cell::default());
        }
    }

    fn key_event(c: char) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(c),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        })
    }

    fn new_counter(value: i32) -> Counter {
        Counter {
            value,
            initialized: false,
        }
    }

    fn new_grapheme_churn() -> GraphemeChurn {
        GraphemeChurn { value: 0 }
    }

    // ---- Construction and lifecycle ----

    #[test]
    fn new_creates_uninitialized_program() {
        let prog = StepProgram::new(new_counter(0), 80, 24);
        assert!(!prog.is_initialized());
        assert!(prog.is_running());
        assert_eq!(prog.size(), (80, 24));
        assert_eq!(prog.frame_idx(), 0);
        assert!(prog.tick_rate().is_none());
    }

    #[test]
    fn new_clamps_zero_dimensions_to_minimum() {
        let prog = StepProgram::new(new_counter(0), 0, 0);
        assert_eq!(prog.size(), (1, 1));
    }

    #[test]
    fn with_backend_clamps_zero_dimensions_to_minimum() {
        let backend = WebBackend::new(0, 0);
        let prog = StepProgram::with_backend(new_counter(0), backend);
        assert_eq!(prog.size(), (1, 1));
    }

    #[test]
    fn init_initializes_model_and_renders_first_frame() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        assert!(prog.is_initialized());
        assert!(prog.model().initialized);
        assert_eq!(prog.frame_idx(), 1); // First frame rendered.

        let outputs = prog.outputs();
        assert!(outputs.last_buffer.is_some());
        assert!(outputs.last_full_repaint_hint); // First frame is full repaint.
        assert_eq!(outputs.last_patches.len(), 1);
        let stats = outputs
            .last_patch_stats
            .expect("patch stats should be captured");
        assert_eq!(stats.patch_count, 1);
        assert_eq!(stats.dirty_cells, 80 * 24);
    }

    #[test]
    #[should_panic(expected = "init() called twice")]
    fn double_init_panics() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        prog.init().unwrap();
    }

    #[test]
    #[should_panic(expected = "step() called before init()")]
    fn step_before_init_panics() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        let _ = prog.step();
    }

    // ---- Event processing ----

    #[test]
    fn step_processes_pushed_events() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.push_event(key_event('+')).expect("key admission");
        prog.push_event(key_event('+')).expect("key admission");
        prog.push_event(key_event('+')).expect("key admission");
        let result = prog.step().unwrap();

        assert!(result.running);
        assert!(result.rendered);
        assert_eq!(result.events_processed, 3);
        assert_eq!(prog.model().value, 3);
    }

    #[test]
    fn step_with_no_events_does_not_render() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        // Take initial outputs.
        prog.take_outputs();

        let result = prog.step().unwrap();
        assert!(result.running);
        assert!(!result.rendered);
        assert_eq!(result.events_processed, 0);
    }

    #[test]
    fn quit_event_stops_program() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.push_event(key_event('+')).expect("key admission");
        prog.push_event(key_event('q')).expect("quit admission");
        prog.push_event(key_event('+')).expect("key admission"); // Should not be processed.
        let paste = Event::Paste(ftui_core::event::PasteEvent::bracketed("尾巴 🦀"));
        prog.push_event(paste.clone()).unwrap();
        prog.resize(120, 40).unwrap();
        let result = prog.step().unwrap();

        assert!(!result.running);
        assert!(!result.rendered);
        assert_eq!(result.events_processed, 2);
        assert_eq!(result.events_pending, 3);
        assert!(!prog.is_running());
        assert_eq!(prog.model().value, 1); // Only first '+' processed.
        assert_eq!(prog.size(), (80, 24));
        assert_eq!(prog.backend.events_mut().size().unwrap(), (80, 24));
        assert_eq!(prog.step().unwrap().events_pending, 3);
        assert_eq!(
            prog.take_pending_events(),
            vec![
                key_event('+'),
                paste,
                Event::Resize {
                    width: 120,
                    height: 40
                }
            ]
        );
        assert_eq!(prog.pending_events(), 0);
        assert_eq!(prog.backend.events.queued_payload_bytes(), 0);
        assert!(prog.take_pending_events().is_empty());
        assert_eq!(prog.model().value, 1);
    }

    #[test]
    fn step_after_quit_returns_immediately() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.push_event(key_event('q')).expect("quit admission");
        prog.step().unwrap();

        // Stopped programs reject new input and geometry changes.
        assert_eq!(
            prog.push_event(key_event('+')),
            Err(WebBackendError::Unsupported("program has stopped"))
        );
        assert_eq!(
            prog.resize(120, 40),
            Err(WebBackendError::Unsupported("program has stopped"))
        );
        assert_eq!(prog.size(), (80, 24));
        let result = prog.step().unwrap();
        assert!(!result.running);
        assert!(!result.rendered);
        assert_eq!(result.events_processed, 0);
        assert_eq!(prog.model().value, 0);
    }

    // ---- Resize ----

    #[test]
    fn rejected_resize_preserves_geometry_and_accepted_input_until_recovery() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        for _ in 0..crate::WebEventSource::MAX_EVENTS {
            prog.push_event(key_event('+')).unwrap();
        }
        assert!(matches!(
            prog.resize(120, 40),
            Err(WebBackendError::InputQueueFull {
                limit: crate::WebInputLimit::Events,
                event: Event::Resize {
                    width: 120,
                    height: 40
                },
            })
        ));
        assert_eq!(prog.backend.events_mut().size().unwrap(), (80, 24));
        assert_eq!(prog.size(), (80, 24));
        let result = prog.step().unwrap();
        assert_eq!(
            result.events_processed as usize,
            crate::WebEventSource::MAX_EVENTS
        );
        assert_eq!(
            prog.model().value as usize,
            crate::WebEventSource::MAX_EVENTS
        );
        assert_eq!(prog.size(), (80, 24));
        prog.resize(120, 40).unwrap();
        assert_eq!(prog.step().unwrap().events_processed, 1);
        assert_eq!(prog.size(), (120, 40));
        assert_eq!(prog.backend.events_mut().size().unwrap(), (120, 40));
    }

    #[test]
    fn resize_updates_dimensions() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.resize(120, 40).expect("resize admission");
        prog.step().unwrap();

        assert_eq!(prog.size(), (120, 40));
    }

    #[test]
    fn resize_clamps_zero_dimensions_to_minimum() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.resize(0, 0).expect("resize admission");
        prog.step().unwrap();

        assert_eq!(prog.size(), (1, 1));
        let outputs = prog.outputs();
        let buf = outputs.last_buffer.as_ref().expect("resize should render");
        assert_eq!(buf.width(), 1);
        assert_eq!(buf.height(), 1);
    }

    #[test]
    fn resize_produces_correctly_sized_buffer() {
        let mut prog = StepProgram::new(new_counter(42), 80, 24);
        prog.init().unwrap();

        prog.resize(40, 10).expect("resize admission");
        prog.step().unwrap();

        let outputs = prog.outputs();
        let buf = outputs.last_buffer.as_ref().unwrap();
        assert_eq!(buf.width(), 40);
        assert_eq!(buf.height(), 10);
    }

    #[test]
    fn resize_emits_baseline_reset_and_full_repaint_markers() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        let _ = prog.take_outputs(); // discard init frame

        prog.resize(120, 40).expect("resize admission");
        prog.step().unwrap();

        let outputs = prog.outputs();
        assert!(
            outputs
                .logs
                .iter()
                .any(|line| line.contains(r#""event":"diff_baseline_reset""#))
        );
        assert!(
            outputs
                .logs
                .iter()
                .any(|line| line.contains(r#""event":"full_repaint_boundary""#))
        );
        assert!(
            outputs
                .logs
                .iter()
                .any(|line| line.contains(r#""from_cols":80"#) && line.contains(r#""to_cols":120"#))
        );
    }

    #[test]
    fn same_size_resize_still_forces_repaint_boundary() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        let _ = prog.take_outputs(); // discard init frame

        prog.resize(80, 24).expect("resize admission");
        prog.step().unwrap();

        let outputs = prog.take_outputs();
        assert!(outputs.last_full_repaint_hint);
        assert_eq!(outputs.last_patches.len(), 1);
        assert_eq!(outputs.last_patches[0].offset, 0);
        assert_eq!(outputs.last_patches[0].cells.len(), 80usize * 24usize);
        assert!(outputs.logs.iter().any(|line| {
            line.contains(r#""event":"diff_baseline_reset""#)
                && line.contains(r#""from_cols":80"#)
                && line.contains(r#""to_cols":80"#)
        }));
        assert!(outputs.logs.iter().any(|line| {
            line.contains(r#""event":"full_repaint_boundary""#)
                && line.contains(r#""from_rows":24"#)
                && line.contains(r#""to_rows":24"#)
        }));
    }

    #[test]
    fn resize_oscillation_forces_full_repaint_without_stale_patch_offsets() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        let _ = prog.take_outputs();

        for (w, h) in [(120, 40), (80, 24), (120, 40), (80, 24)] {
            prog.resize(w, h).expect("resize admission");
            prog.step().unwrap();

            let outputs = prog.take_outputs();
            assert!(outputs.last_full_repaint_hint);

            let buf = outputs
                .last_buffer
                .expect("resize render should produce a buffer");
            assert_eq!(buf.width(), w);
            assert_eq!(buf.height(), h);

            let max_cells = usize::from(w) * usize::from(h);
            assert_eq!(outputs.last_patches.len(), 1);
            let run = &outputs.last_patches[0];
            assert_eq!(run.offset, 0);
            assert_eq!(run.cells.len(), max_cells);
            assert!(run.offset as usize + run.cells.len() <= max_cells);
        }
    }

    #[test]
    fn resize_boundary_full_repaint_then_incremental_diff_resume() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        let _ = prog.take_outputs();

        prog.resize(100, 30).expect("resize admission");
        prog.step().unwrap();
        let after_resize = prog.take_outputs();
        assert!(after_resize.last_full_repaint_hint);

        prog.push_event(key_event('+')).expect("key admission");
        prog.step().unwrap();
        let after_increment = prog.take_outputs();
        assert!(!after_increment.last_full_repaint_hint);
        assert!(!after_increment.last_patches.is_empty());
    }

    // ---- Tick handling ----

    #[test]
    fn tick_fires_when_rate_elapsed() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        // Schedule tick at 100ms intervals.
        // Will map to Increment, but we use send for ScheduleTick.
        prog.push_event(key_event('+')).expect("key admission");
        prog.step().unwrap();

        // Manually set tick rate (since our test model doesn't emit ScheduleTick from events).
        prog.model_mut().value = 0;
        // Directly use the Cmd to schedule ticks through a dedicated message.
        prog.execute_cmd(Cmd::tick(Duration::from_millis(100)))
            .unwrap();
        prog.dirty = false; // Reset dirty so we can detect tick-triggered renders.

        // Advance less than tick rate — no tick.
        prog.advance_time(Duration::from_millis(50));
        let result = prog.step().unwrap();
        assert_eq!(prog.model().value, 0);
        assert!(!result.rendered);

        // Advance past tick rate — tick fires.
        prog.advance_time(Duration::from_millis(60));
        let result = prog.step().unwrap();
        assert_eq!(prog.model().value, 1); // Tick -> Increment.
        assert!(result.rendered);
    }

    #[test]
    fn tick_uses_deterministic_clock() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        prog.execute_cmd(Cmd::tick(Duration::from_millis(100)))
            .unwrap();

        // Set absolute time to trigger tick.
        prog.set_time(Duration::from_millis(200));
        prog.step().unwrap();
        assert_eq!(prog.model().value, 1);

        // Advance to next tick boundary.
        prog.set_time(Duration::from_millis(350));
        prog.step().unwrap();
        assert_eq!(prog.model().value, 2);
    }

    // ---- Command execution ----

    #[test]
    fn log_command_captures_to_presenter() {
        let mut prog = StepProgram::new(new_counter(5), 80, 24);
        prog.init().unwrap();

        // LogValue emits Cmd::log("value=5").
        prog.execute_cmd(Cmd::msg(CounterMsg::LogValue)).unwrap();

        let outputs = prog.outputs();
        assert_eq!(outputs.logs, vec!["value=5"]);
    }

    #[test]
    fn log_modes_capture_policy_text_without_terminal_formatting() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();
        let payload = "a\x1b[31mb\x1b[2Jc\x1b]0;secret\x07d\n";
        prog.execute_cmd(Cmd::sequence(vec![
            Cmd::log(payload),
            Cmd::log_sgr_only(payload),
            Cmd::log_raw(payload),
            Cmd::quit(),
            Cmd::log("unreachable"),
        ]))
        .unwrap();
        assert!(!prog.is_running());
        assert_eq!(prog.outputs().logs, ["abcd\n", "a\x1b[31mbcd\n", payload]);
    }

    #[test]
    fn batch_command_executes_all() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.execute_cmd(Cmd::msg(CounterMsg::BatchIncrement(5)))
            .unwrap();
        assert_eq!(prog.model().value, 5);
    }

    #[test]
    fn task_executes_synchronously() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.execute_cmd(Cmd::msg(CounterMsg::SpawnTask)).unwrap();
        assert_eq!(prog.model().value, 1); // Task returns Increment.
    }

    #[test]
    fn set_mouse_capture_updates_features() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        prog.execute_cmd(Cmd::set_mouse_capture(true)).unwrap();
        assert!(prog.backend().events.features().mouse_capture);

        prog.execute_cmd(Cmd::set_mouse_capture(false)).unwrap();
        assert!(!prog.backend().events.features().mouse_capture);
    }

    // ---- Rendering ----

    #[test]
    fn rendered_buffer_reflects_model_state() {
        let mut prog = StepProgram::new(new_counter(42), 80, 24);
        prog.init().unwrap();

        let outputs = prog.outputs();
        let buf = outputs.last_buffer.as_ref().unwrap();

        // "Count: 42"
        assert_eq!(buf.get(0, 0).unwrap().content.as_char(), Some('C'));
        assert_eq!(buf.get(7, 0).unwrap().content.as_char(), Some('4'));
        assert_eq!(buf.get(8, 0).unwrap().content.as_char(), Some('2'));
    }

    #[test]
    fn subsequent_renders_produce_diffs() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        // First frame is full repaint.
        let outputs = prog.take_outputs();
        assert!(outputs.last_full_repaint_hint);

        // Second frame after an event should not be full repaint.
        prog.push_event(key_event('+')).expect("key admission");
        prog.step().unwrap();

        let outputs = prog.outputs();
        assert!(!outputs.last_full_repaint_hint);
        assert!(!outputs.last_patches.is_empty());
        let stats = outputs
            .last_patch_stats
            .expect("patch stats should be captured");
        assert!(stats.patch_count >= 1);
        assert!(stats.dirty_cells >= 1);
    }

    #[test]
    fn take_outputs_clears_state() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        let outputs = prog.take_outputs();
        assert!(outputs.last_buffer.is_some());

        // After take, outputs should be empty.
        let outputs = prog.outputs();
        assert!(outputs.last_buffer.is_none());
        assert!(outputs.logs.is_empty());
    }

    // ---- Determinism ----

    #[test]
    fn identical_inputs_produce_identical_outputs() {
        fn run_scenario() -> (i32, u64, Vec<Option<char>>) {
            let mut prog = StepProgram::new(new_counter(0), 20, 1);
            prog.init().unwrap();

            prog.push_event(key_event('+')).expect("key admission");
            prog.push_event(key_event('+')).expect("key admission");
            prog.push_event(key_event('-')).expect("key admission");
            prog.push_event(key_event('+')).expect("key admission");
            prog.step().unwrap();

            let outputs = prog.outputs();
            let buf = outputs.last_buffer.as_ref().unwrap();
            let chars: Vec<Option<char>> = (0..20)
                .map(|x| buf.get(x, 0).and_then(|c| c.content.as_char()))
                .collect();

            (prog.model().value, prog.frame_idx(), chars)
        }

        let (v1, f1, c1) = run_scenario();
        let (v2, f2, c2) = run_scenario();
        let (v3, f3, c3) = run_scenario();

        assert_eq!(v1, v2);
        assert_eq!(v2, v3);
        assert_eq!(v1, 2); // +1+1-1+1 = 2
        assert_eq!(f1, f2);
        assert_eq!(f2, f3);
        assert_eq!(c1, c2);
        assert_eq!(c2, c3);
    }

    // ---- with_backend constructor ----

    #[test]
    fn with_backend_uses_provided_backend() {
        let mut backend = WebBackend::new(100, 50);
        backend.clock_mut().set(Duration::from_secs(10));

        let prog = StepProgram::with_backend(new_counter(0), backend);
        assert_eq!(prog.size(), (100, 50));
    }

    // ---- Multi-step scenario ----

    #[test]
    fn multi_step_interaction() {
        let mut prog = StepProgram::new(new_counter(0), 80, 24);
        prog.init().unwrap();

        // Frame 1: increment twice.
        prog.push_event(key_event('+')).expect("key admission");
        prog.push_event(key_event('+')).expect("key admission");
        let r1 = prog.step().unwrap();
        assert_eq!(r1.events_processed, 2);
        assert!(r1.rendered);
        assert_eq!(prog.model().value, 2);

        // Frame 2: decrement once.
        prog.push_event(key_event('-')).expect("key admission");
        let r2 = prog.step().unwrap();
        assert_eq!(r2.events_processed, 1);
        assert_eq!(prog.model().value, 1);

        // Frame 3: no events.
        let r3 = prog.step().unwrap();
        assert_eq!(r3.events_processed, 0);
        assert!(!r3.rendered);

        // Frame indices are monotonic.
        assert!(r2.frame_idx > r1.frame_idx);
        assert_eq!(r3.frame_idx, r2.frame_idx); // No render, same index.
    }

    #[test]
    fn periodic_pool_gc_bounds_grapheme_growth() {
        let mut prog = StepProgram::new(new_grapheme_churn(), 8, 1);
        prog.init().unwrap();
        prog.execute_cmd(Cmd::tick(Duration::from_millis(1)))
            .unwrap();

        let mut peak_pool_len = prog.pool().len();
        for _ in 0..2000 {
            prog.advance_time(Duration::from_millis(1));
            let _ = prog.step().unwrap();
            peak_pool_len = peak_pool_len.max(prog.pool().len());
        }

        let final_pool_len = prog.pool().len();
        assert!(
            peak_pool_len <= (POOL_GC_INTERVAL_FRAMES as usize).saturating_add(2),
            "peak grapheme pool length should stay bounded by GC interval (peak={peak_pool_len})"
        );
        assert!(
            final_pool_len <= (POOL_GC_INTERVAL_FRAMES as usize).saturating_add(2),
            "final grapheme pool length should stay bounded by GC interval (final={final_pool_len})"
        );
    }

    #[test]
    fn save_restore_and_tick_strategy_work_in_step_program() {
        use ftui_runtime::tick_strategy::{ActiveOnly, ScreenTickDispatch, Uniform};

        let registry = Arc::new(StateRegistry::in_memory());
        registry.set("viewer", 3, vec![4, 5, 6]);
        assert!(registry.is_dirty());

        struct WebMultiScreenModel {
            active: &'static str,
            active_ticks: Vec<u64>,
            bg_ticks: Vec<u64>,
        }

        enum WebMultiMsg {
            Tick,
        }

        impl From<Event> for WebMultiMsg {
            fn from(_: Event) -> Self {
                Self::Tick
            }
        }

        impl Model for WebMultiScreenModel {
            type Message = WebMultiMsg;

            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::batch(vec![
                    Cmd::tick(Duration::from_millis(10)),
                    Cmd::set_tick_strategy(ActiveOnly),
                    Cmd::save_state(),
                ])
            }

            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }

            fn view(&self, _frame: &mut Frame) {}

            fn as_screen_tick_dispatch(&mut self) -> Option<&mut dyn ScreenTickDispatch> {
                Some(self)
            }
        }

        impl ScreenTickDispatch for WebMultiScreenModel {
            fn active_screen_id(&self) -> String {
                self.active.to_owned()
            }

            fn screen_ids(&self) -> Vec<String> {
                vec!["alpha".to_owned(), "beta".to_owned()]
            }

            fn tick_screen(&mut self, screen_id: &str, tick_count: u64) {
                if screen_id == self.active {
                    self.active_ticks.push(tick_count);
                } else {
                    self.bg_ticks.push(tick_count);
                }
            }
        }

        let mut prog = StepProgram::new(
            WebMultiScreenModel {
                active: "alpha",
                active_ticks: Vec::new(),
                bg_ticks: Vec::new(),
            },
            40,
            10,
        )
        .with_registry(Arc::clone(&registry));

        prog.init().unwrap();
        assert!(!registry.is_dirty(), "init SaveState should flush registry");
        assert_eq!(prog.tick_strategy_name(), Some("ActiveOnly"));

        // Remove entry from in-memory cache and restore from backing storage via Cmd::RestoreState.
        assert!(registry.remove("viewer").is_some());
        assert!(registry.get("viewer").is_none());
        prog.execute_cmd(Cmd::restore_state()).unwrap();
        let restored = registry
            .get("viewer")
            .expect("entry restored by Cmd::RestoreState");
        assert_eq!(restored.version, 3);
        assert_eq!(restored.data, vec![4, 5, 6]);

        // Under ActiveOnly, background screen "beta" is skipped on ticks.
        prog.advance_time(Duration::from_millis(10));
        prog.step().unwrap();
        assert_eq!(prog.model().active_ticks, vec![1]);
        assert!(prog.model().bg_ticks.is_empty());

        // Switch strategy to Uniform(2): tick_count=2 (even) ticks background screen "beta".
        prog.execute_cmd(Cmd::set_tick_strategy(Uniform::new(2)))
            .unwrap();
        assert_eq!(prog.tick_strategy_name(), Some("Uniform"));
        prog.advance_time(Duration::from_millis(10));
        prog.step().unwrap();
        assert_eq!(prog.model().active_ticks, vec![1, 2]);
        assert_eq!(prog.model().bg_ticks, vec![2]);
    }

    #[test]
    fn shutdown_invokes_on_shutdown_once_and_clipboard_queue_is_bounded() {
        struct ShutdownModel {
            shutdown_calls: usize,
        }
        impl Model for ShutdownModel {
            type Message = Event;
            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    Event::Key(k) if k.code == KeyCode::Char('q') => Cmd::quit(),
                    Event::Key(k) if k.code == KeyCode::Char('c') => Cmd::set_clipboard("clip"),
                    _ => Cmd::none(),
                }
            }
            fn view(&self, _frame: &mut Frame) {}
            fn on_shutdown(&mut self) -> Cmd<Self::Message> {
                self.shutdown_calls += 1;
                Cmd::log("shutdown-cleanup-ran")
            }
        }

        let mut prog = StepProgram::new(ShutdownModel { shutdown_calls: 0 }, 20, 5);
        prog.init().unwrap();
        for i in 0..80 {
            prog.execute_cmd(Cmd::set_clipboard(format!("clip-{i}")))
                .unwrap();
        }
        let reqs = prog.take_clipboard_requests();
        assert_eq!(reqs.len(), MAX_CLIPBOARD_REQUESTS);

        // Cmd::Quit triggers on_shutdown once and executes its cleanup command;
        // explicit shutdown() afterwards is idempotent.
        prog.execute_cmd(Cmd::quit()).unwrap();
        assert!(!prog.is_running());
        assert_eq!(prog.model().shutdown_calls, 1);
        assert!(
            prog.outputs()
                .logs
                .iter()
                .any(|line| line.contains("shutdown-cleanup-ran")),
            "expected on_shutdown cleanup command to execute, logs={:?}",
            prog.outputs().logs
        );
        prog.shutdown().unwrap();
        assert_eq!(prog.model().shutdown_calls, 1);
    }

    #[test]
    fn presenter_pool_links_and_dimensions_are_wired_through_step_program() {
        struct LinkAndGraphemeModel {
            registered_id: std::cell::Cell<u32>,
        }

        impl Model for LinkAndGraphemeModel {
            type Message = Event;

            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }

            fn view(&self, frame: &mut Frame) {
                let id = frame.register_link("https://frankentui.dev");
                self.registered_id.set(id);
                let gid = frame.intern_with_width("👨‍👩‍👧‍👦", 2);
                frame.buffer.set_raw(
                    0,
                    0,
                    Cell::new(ftui_render::cell::CellContent::from_grapheme(gid)).with_attrs(
                        ftui_render::cell::CellAttrs::new(
                            ftui_render::cell::StyleFlags::empty(),
                            id,
                        ),
                    ),
                );
            }
        }

        // Start with mismatched backend presenter/event sizes to verify with_backend syncs them.
        let mut backend = WebBackend::new(80, 24);
        backend.events_mut().set_size(12, 4);
        let mut prog = StepProgram::with_backend(
            LinkAndGraphemeModel {
                registered_id: std::cell::Cell::new(0),
            },
            backend,
        );
        assert_eq!(prog.backend().presenter().width(), 12);
        assert_eq!(prog.backend().presenter().height(), 4);

        prog.init().unwrap();
        let link_id = prog.model().registered_id.get();
        assert_ne!(
            link_id, 0,
            "Frame::register_link must bind to WebPresenter::links"
        );
        assert_eq!(
            prog.backend().presenter().links().get(link_id),
            Some("https://frankentui.dev")
        );
        // The interned grapheme lives in WebPresenter's pool and matches StepProgram::pool().
        let cell = prog
            .outputs()
            .last_buffer
            .as_ref()
            .unwrap()
            .get(0, 0)
            .unwrap();
        let gid = cell.content.grapheme_id().expect("grapheme cell");
        assert_eq!(prog.pool().get(gid), Some("👨‍👩‍👧‍👦"));
        assert_eq!(prog.backend().presenter().pool().get(gid), Some("👨‍👩‍👧‍👦"));
        // Encoded patch attrs also carry the non-zero link_id in bits 8..31.
        let patch_cell = &prog.outputs().last_patches[0].cells[0];
        assert_eq!(patch_cell.attrs >> 8, link_id);

        // Resizing updates WebPresenter's recorded dimensions too.
        prog.resize(30, 9).unwrap();
        prog.step().unwrap();
        assert_eq!(prog.backend().presenter().width(), 30);
        assert_eq!(prog.backend().presenter().height(), 9);
    }

    #[test]
    fn cmd_tick_enabled_mid_session_waits_full_interval() {
        struct LateTickModel {
            ticks: u32,
        }

        impl Model for LateTickModel {
            type Message = Event;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    Event::Key(k) if k.code == KeyCode::Char('t') => {
                        Cmd::tick(Duration::from_millis(100))
                    }
                    Event::Tick => {
                        self.ticks += 1;
                        Cmd::none()
                    }
                    _ => Cmd::none(),
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut prog = StepProgram::new(LateTickModel { ticks: 0 }, 20, 5);
        prog.init().unwrap();

        // Advance time well past 100ms before ticks are ever enabled.
        prog.advance_time(Duration::from_millis(500));
        prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('t'))))
            .unwrap();
        prog.step().unwrap();
        assert_eq!(
            prog.model().ticks,
            0,
            "enabling Cmd::Tick at t=500ms must not fire an immediate retroactive tick"
        );

        // 50ms later is still before the first 100ms tick interval.
        prog.advance_time(Duration::from_millis(50));
        prog.step().unwrap();
        assert_eq!(prog.model().ticks, 0);

        // Another 50ms reaches t=600ms (100ms after enabling) and fires once.
        prog.advance_time(Duration::from_millis(50));
        prog.step().unwrap();
        assert_eq!(prog.model().ticks, 1);
    }

    #[test]
    fn shutdown_calls_tick_strategy_shutdown_at_most_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        struct CountingStrategy {
            shutdowns: Arc<AtomicUsize>,
        }

        impl TickStrategy for CountingStrategy {
            fn should_tick(
                &mut self,
                _screen_id: &str,
                _tick_count: u64,
                _active_screen: &str,
            ) -> TickDecision {
                TickDecision::Skip
            }

            fn shutdown(&mut self) {
                self.shutdowns.fetch_add(1, Ordering::Relaxed);
            }

            fn name(&self) -> &str {
                "Counting"
            }
        }

        let shutdowns = Arc::new(AtomicUsize::new(0));
        let mut prog =
            StepProgram::new(new_counter(0), 20, 5).with_tick_strategy(CountingStrategy {
                shutdowns: Arc::clone(&shutdowns),
            });
        prog.init().unwrap();
        prog.execute_cmd(Cmd::quit()).unwrap();
        assert_eq!(shutdowns.load(Ordering::Relaxed), 1);

        // Second explicit shutdown (e.g. host destroy) must not re-invoke strategy.shutdown().
        prog.shutdown().unwrap();
        prog.shutdown().unwrap();
        assert_eq!(shutdowns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a11y_preferences_reduced_motion_downgrades_assertive_live_updates() {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole, LiveRegion};
        use ftui_core::geometry::Rect;

        struct LiveStatusModel {
            status: String,
        }

        impl Model for LiveStatusModel {
            type Message = Event;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                if let Event::Key(k) = msg
                    && k.code == KeyCode::Char('u')
                {
                    self.status = "99%".to_string();
                }
                Cmd::none()
            }

            fn view(&self, frame: &mut Frame) {
                frame.push_a11y(
                    A11yNodeInfo::new(1, A11yRole::Label, Rect::new(0, 0, 10, 1))
                        .with_name(self.status.clone())
                        .with_live_region(LiveRegion::Assertive),
                );
            }
        }

        let mut prog = StepProgram::new(
            LiveStatusModel {
                status: "10%".to_string(),
            },
            20,
            5,
        )
        .with_accessibility(ScreenReaderPolicy::default())
        .with_a11y_preferences(AccessibilityPreferences {
            reduced_motion: true,
            high_contrast: false,
            forced_colors: false,
        });
        assert!(prog.a11y_preferences().reduced_motion);
        prog.init().unwrap();
        let init_batch = prog.take_accessibility_announcements();
        assert_eq!(init_batch.announcements.len(), 1);
        assert_eq!(
            init_batch.announcements[0].urgency,
            LiveRegion::Polite,
            "reduced_motion must downgrade assertive live-region announcements to polite"
        );

        prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('u'))))
            .unwrap();
        prog.step().unwrap();
        let update_batch = prog.take_accessibility_announcements();
        assert_eq!(update_batch.announcements.len(), 1);
        assert_eq!(update_batch.announcements[0].urgency, LiveRegion::Polite);
    }

    #[test]
    fn repeated_same_duration_cmd_tick_does_not_starve_ticks() {
        struct ReEmitTickModel {
            ticks: u32,
            rate: Duration,
        }

        impl Model for ReEmitTickModel {
            type Message = Event;

            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::tick(self.rate)
            }

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                if matches!(msg, Event::Tick) {
                    self.ticks += 1;
                }
                // Re-emit the same Cmd::Tick on every event (as AppModel does).
                Cmd::tick(self.rate)
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut prog = StepProgram::new(
            ReEmitTickModel {
                ticks: 0,
                rate: Duration::from_millis(100),
            },
            20,
            5,
        );
        prog.init().unwrap();

        // Simulate 50ms-spaced user events that each re-emit Cmd::Tick(100ms).
        // Previously, resetting last_tick on every Cmd::Tick starved Event::Tick forever.
        for _ in 0..4 {
            prog.advance_time(Duration::from_millis(50));
            prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('a'))))
                .unwrap();
            prog.step().unwrap();
        }
        assert_eq!(
            prog.model().ticks,
            2,
            "200ms elapsed with 100ms tick rate must deliver 2 ticks despite intermediate Cmd::Tick(100ms)"
        );
    }

    #[test]
    fn cmd_set_a11y_preferences_updates_step_program_preferences() {
        struct PrefModel;

        impl Model for PrefModel {
            type Message = Event;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                if matches!(msg, Event::Key(_)) {
                    Cmd::set_a11y_preferences(AccessibilityPreferences {
                        reduced_motion: true,
                        high_contrast: true,
                        forced_colors: false,
                    })
                } else {
                    Cmd::none()
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut prog = StepProgram::new(PrefModel, 20, 5);
        prog.init().unwrap();
        assert_eq!(prog.a11y_preferences(), AccessibilityPreferences::none());

        prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('h'))))
            .unwrap();
        prog.step().unwrap();
        assert!(prog.a11y_preferences().reduced_motion);
        assert!(prog.a11y_preferences().high_contrast);
    }

    #[test]
    fn step_program_propagates_locale_text_direction_and_redraws_on_change() {
        use ftui_render::frame::TextDirection;
        use std::cell::RefCell;

        struct DirModel {
            directions: RefCell<Vec<TextDirection>>,
        }

        impl Model for DirModel {
            type Message = Event;
            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }
            fn view(&self, frame: &mut Frame) {
                self.directions.borrow_mut().push(frame.text_direction);
            }
        }

        let mut prog = StepProgram::new(
            DirModel {
                directions: RefCell::new(Vec::new()),
            },
            20,
            5,
        )
        .with_locale("he");
        prog.init().unwrap();
        assert_eq!(*prog.model().directions.borrow(), vec![TextDirection::Rtl]);

        // Unchanged step does not re-render.
        let idle = prog.step().unwrap();
        assert!(!idle.rendered);

        // Changing locale marks dirty and switches frame.text_direction to LTR.
        prog.set_locale("en");
        let after = prog.step().unwrap();
        assert!(after.rendered);
        assert_eq!(
            *prog.model().directions.borrow(),
            vec![TextDirection::Rtl, TextDirection::Ltr]
        );

        // Calling set_locale on a default StepProgram detaches from global
        // locale so sibling instances on the same thread are unaffected.
        let mut prog_a = StepProgram::new(
            DirModel {
                directions: RefCell::new(Vec::new()),
            },
            20,
            5,
        );
        let mut prog_b = StepProgram::new(
            DirModel {
                directions: RefCell::new(Vec::new()),
            },
            20,
            5,
        );
        prog_a.init().unwrap();
        prog_b.init().unwrap();
        let b_initial_dir = *prog_b.model().directions.borrow().last().unwrap();
        prog_a.set_locale("ar");
        assert!(prog_a.step().unwrap().rendered);
        assert_eq!(
            *prog_a.model().directions.borrow().last().unwrap(),
            TextDirection::Rtl
        );
        assert!(
            !prog_b.step().unwrap().rendered,
            "sibling StepProgram must not be dirtied by prog_a.set_locale"
        );
        assert_eq!(
            *prog_b.model().directions.borrow().last().unwrap(),
            b_initial_dir
        );
    }

    #[test]
    fn step_program_on_error_is_non_reentrant_on_failing_state_save() {
        use ftui_runtime::state_persistence::{
            StateRegistry, StorageBackend, StorageError, StorageResult, StoredEntry,
        };
        use std::collections::HashMap;
        use std::sync::Arc;

        struct FailingBackend;
        impl StorageBackend for FailingBackend {
            fn name(&self) -> &'static str {
                "failing"
            }
            fn load_all(&self) -> StorageResult<HashMap<String, StoredEntry>> {
                Err(StorageError::Io(std::io::Error::other(
                    "simulated load failure",
                )))
            }
            fn save_all(&self, _entries: &HashMap<String, StoredEntry>) -> StorageResult<()> {
                Err(StorageError::Io(std::io::Error::other(
                    "simulated save failure",
                )))
            }
            fn clear(&self) -> StorageResult<()> {
                Ok(())
            }
            fn is_available(&self) -> bool {
                true
            }
        }

        struct RetryOnErrorModel {
            error_calls: usize,
        }

        impl Model for RetryOnErrorModel {
            type Message = Event;
            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::restore_state()
            }
            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }
            fn view(&self, _frame: &mut Frame) {}
            fn on_error(&mut self, _error: &str) -> Cmd<Self::Message> {
                self.error_calls += 1;
                // Returning Cmd::restore_state() again must NOT re-enter on_error.
                Cmd::restore_state()
            }
        }

        let registry = Arc::new(StateRegistry::new(Box::new(FailingBackend)));
        let mut prog =
            StepProgram::new(RetryOnErrorModel { error_calls: 0 }, 20, 5).with_registry(registry);
        prog.init().unwrap();
        assert_eq!(
            prog.model().error_calls,
            1,
            "re-entrant error during on_error must not cause infinite recursion"
        );
    }

    #[test]
    fn step_program_delivers_deterministic_gestures_and_long_press() {
        use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
        use ftui_core::gesture::GestureConfig;
        use ftui_core::semantic_event::SemanticEvent;

        struct GestureModel {
            gestures: Vec<SemanticEvent>,
        }

        impl Model for GestureModel {
            type Message = Event;

            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }

            fn view(&self, _frame: &mut Frame) {}

            fn on_gesture(&mut self, gesture: SemanticEvent) -> Cmd<Self::Message> {
                self.gestures.push(gesture);
                Cmd::none()
            }
        }

        let mut prog = StepProgram::new(
            GestureModel {
                gestures: Vec::new(),
            },
            40,
            12,
        )
        .with_gestures(GestureConfig {
            multi_click_timeout: Duration::from_millis(300),
            long_press_threshold: Duration::from_millis(500),
            drag_threshold: 3,
            ..GestureConfig::default()
        });
        prog.init().unwrap();

        // Click then fast double-click
        let down = Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            4,
            4,
        ));
        let up = Event::Mouse(MouseEvent::new(MouseEventKind::Up(MouseButton::Left), 4, 4));
        prog.push_event(down.clone()).unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(40));
        prog.push_event(up.clone()).unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(80));
        prog.push_event(down).unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(40));
        prog.push_event(up).unwrap();
        prog.step().unwrap();

        assert!(matches!(
            prog.model().gestures.as_slice(),
            [
                SemanticEvent::Click { .. },
                SemanticEvent::DoubleClick { .. }
            ]
        ));

        // Stationary mouse down + advance_time past threshold delivers LongPress on step().
        prog.push_event(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            10,
            6,
        )))
        .unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(550));
        let step = prog.step().unwrap();
        assert!(step.rendered, "LongPress delivery must mark frame dirty");
        assert!(matches!(
            prog.model().gestures.last(),
            Some(SemanticEvent::LongPress { .. })
        ));

        // Release, start a new stationary press, advance past threshold, and queue MouseUp
        // BEFORE calling step(): LongPress must still fire before MouseUp clears it.
        prog.push_event(Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            10,
            6,
        )))
        .unwrap();
        prog.step().unwrap();
        let before_count = prog.model().gestures.len();
        prog.push_event(Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            12,
            7,
        )))
        .unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(550));
        prog.push_event(Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            12,
            7,
        )))
        .unwrap();
        prog.step().unwrap();
        assert!(
            prog.model().gestures[before_count..]
                .iter()
                .any(|g| matches!(g, SemanticEvent::LongPress { .. })),
            "LongPress due before queued MouseUp must still be delivered: {:?}",
            &prog.model().gestures[before_count..]
        );

        // If a pre-drain LongPress returns Cmd::Quit, queued events must NOT be
        // dispatched after on_shutdown() and must remain in pending_events().
        struct QuitOnLongPress {
            updates_after_shutdown: usize,
            shutdown: bool,
        }
        impl Model for QuitOnLongPress {
            type Message = Event;
            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                if self.shutdown {
                    self.updates_after_shutdown += 1;
                }
                Cmd::none()
            }
            fn view(&self, _frame: &mut Frame) {}
            fn on_gesture(&mut self, gesture: SemanticEvent) -> Cmd<Self::Message> {
                if matches!(gesture, SemanticEvent::LongPress { .. }) {
                    Cmd::quit()
                } else {
                    Cmd::none()
                }
            }
            fn on_shutdown(&mut self) -> Cmd<Self::Message> {
                self.shutdown = true;
                Cmd::none()
            }
        }
        let mut quit_prog = StepProgram::new(
            QuitOnLongPress {
                updates_after_shutdown: 0,
                shutdown: false,
            },
            40,
            12,
        )
        .with_gestures(GestureConfig {
            long_press_threshold: Duration::from_millis(200),
            ..GestureConfig::default()
        });
        quit_prog.init().unwrap();
        quit_prog
            .push_event(Event::Mouse(MouseEvent::new(
                MouseEventKind::Down(MouseButton::Left),
                2,
                2,
            )))
            .unwrap();
        quit_prog.step().unwrap();
        quit_prog.advance_time(Duration::from_millis(250));
        quit_prog
            .push_event(Event::Mouse(MouseEvent::new(
                MouseEventKind::Up(MouseButton::Left),
                2,
                2,
            )))
            .unwrap();
        let step_res = quit_prog.step().unwrap();
        assert!(!step_res.running);
        assert_eq!(step_res.events_processed, 0);
        assert_eq!(quit_prog.model().updates_after_shutdown, 0);
        assert_eq!(quit_prog.take_pending_events().len(), 1);
    }

    #[test]
    fn zero_duration_cmd_tick_disables_step_program_ticking() {
        struct ToggleTickModel {
            ticks: usize,
        }
        impl Model for ToggleTickModel {
            type Message = Event;
            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::tick(Duration::from_millis(50))
            }
            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    Event::Tick => {
                        self.ticks += 1;
                        Cmd::none()
                    }
                    Event::Focus(false) => Cmd::tick(Duration::ZERO),
                    _ => Cmd::none(),
                }
            }
            fn view(&self, _frame: &mut Frame) {}
        }

        let mut prog = StepProgram::new(ToggleTickModel { ticks: 0 }, 20, 5);
        prog.init().unwrap();
        prog.advance_time(Duration::from_millis(50));
        prog.step().unwrap();
        assert_eq!(prog.model().ticks, 1);

        prog.push_event(Event::Focus(false)).unwrap();
        prog.step().unwrap();
        prog.advance_time(Duration::from_millis(500));
        prog.step().unwrap();
        assert_eq!(
            prog.model().ticks,
            1,
            "Cmd::Tick(Duration::ZERO) must stop ticking in StepProgram"
        );
    }
}
