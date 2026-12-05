#![forbid(unsafe_code)]

//! Deterministic program simulator for testing.
//!
//! `ProgramSimulator` runs a [`Model`] without a real terminal, enabling
//! deterministic snapshot testing, event injection, and frame capture.
//!
//! # Example
//!
//! ```ignore
//! use ftui_runtime::simulator::ProgramSimulator;
//!
//! let mut sim = ProgramSimulator::new(Counter { value: 0 });
//! sim.init();
//! sim.send(Msg::Increment);
//! assert_eq!(sim.model().value, 1);
//!
//! let buf = sim.capture_frame(80, 24);
//! // Assert on buffer contents...
//! ```

use crate::locale::{Locale, LocaleContext};
use crate::program::{AccessibilityFrame, ClipboardRequest, Cmd, Model};
use crate::state_persistence::StateRegistry;
use crate::subscription::SubId;
use ftui_a11y::preferences::AccessibilityPreferences;
use ftui_a11y::tree::{
    A11yTree, A11yTreeBuilder, ScreenReaderAnnouncement, ScreenReaderAnnouncements,
    ScreenReaderMirror, ScreenReaderPolicy,
};
use ftui_core::event::Event;
use ftui_render::buffer::Buffer;
use ftui_render::frame::Frame;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_render::sanitize::{SanitizeMode, sanitize_with};
use std::sync::Arc;
use std::time::Duration;

/// Deterministic simulator operation error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SimulatorError {
    /// The simulator is no longer accepting updates.
    NotRunning,
    /// A message targeted a subscription the model does not currently declare.
    InactiveSubscription(SubId),
}

impl std::fmt::Display for SimulatorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRunning => write!(f, "simulator is not running"),
            Self::InactiveSubscription(id) => {
                write!(f, "subscription {id} is not active")
            }
        }
    }
}

impl std::error::Error for SimulatorError {}

/// Record of a command that was executed during simulation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CmdRecord {
    /// No-op command.
    None,
    /// Quit command.
    Quit,
    /// Message sent to model (not stored, just noted).
    Msg,
    /// Batch of commands.
    Batch(usize),
    /// Sequence of commands.
    Sequence(usize),
    /// Tick scheduled.
    Tick(Duration),
    /// Log message after applying its policy, without terminal line formatting.
    Log { text: String, mode: SanitizeMode },
    /// Background task executed synchronously.
    Task,
    /// Mouse capture toggle (no-op in simulator).
    MouseCapture(bool),
    /// Clipboard effect captured without accessing an external clipboard.
    Clipboard(ClipboardRequest),
    /// Widget state save requested (`Cmd::SaveState`).
    SaveState,
    /// Widget state restore requested (`Cmd::RestoreState`).
    RestoreState,
    /// Runtime tick strategy updated (`Cmd::SetTickStrategy`), carrying the strategy name.
    SetTickStrategy(String),
    /// Host accessibility preferences updated (`Cmd::SetA11yPreferences`).
    SetA11yPreferences(ftui_a11y::AccessibilityPreferences),
    /// Error delivered to `Model::on_error`.
    Error(String),
    /// One-shot model/runtime shutdown.
    Shutdown,
}

/// Deterministic simulator for [`Model`] testing.
///
/// Runs model logic without any terminal or IO dependencies. Events can be
/// injected, messages sent directly, and frames captured for snapshot testing.
pub struct ProgramSimulator<M: Model> {
    /// The application model.
    model: M,
    /// Grapheme pool for frame creation.
    pool: GraphemePool,
    /// OSC 8 hyperlink registry bound to captured frames.
    links: LinkRegistry,
    /// Captured frame buffers.
    frames: Vec<Buffer>,
    /// Record of all executed commands.
    command_log: Vec<CmdRecord>,
    /// Whether the simulated program is still running.
    running: bool,
    /// Whether `Model::init` has already run.
    initialized: bool,
    /// Whether `Model::on_shutdown` has already run.
    shutdown_complete: bool,
    /// Whether an error hook is currently executing.
    handling_error: bool,
    /// Current tick rate (if any).
    tick_rate: Option<Duration>,
    /// Deterministic monotonic simulator time.
    now: Duration,
    /// Next scheduled tick at the injected simulator clock.
    next_tick_at: Option<Duration>,
    /// Monotonic tick counter for tick-strategy dispatch.
    tick_count: u64,
    /// Optional tick strategy for selective background screen ticking.
    tick_strategy: Option<Box<dyn crate::tick_strategy::TickStrategy>>,
    /// Last active screen observed by the tick strategy dispatch path.
    last_active_screen_for_strategy: Option<String>,
    /// Declarative subscription IDs from the last reconciliation.
    active_subscriptions: Vec<SubId>,
    /// Log messages emitted via Cmd::Log.
    logs: Vec<String>,
    clipboard_requests: Vec<ClipboardRequest>,
    /// Errors delivered through `Model::on_error`.
    errors: Vec<String>,
    /// Optional state registry for persistence integration.
    state_registry: Option<Arc<StateRegistry>>,
    /// Locale context governing `frame.text_direction` (isolated `"en"` by default).
    locale_context: LocaleContext,
    /// Monotonic count of rendered frames (not reset by `clear_frames`).
    frame_idx: u64,
    /// Opt-in, local accessibility channel. No builder is allocated when off.
    accessibility: Option<ScreenReaderPolicy>,
    /// Host accessibility preferences (reduced motion, high contrast, forced colors).
    a11y_preferences: AccessibilityPreferences,
    a11y_tree: A11yTree,
    a11y_order: Vec<u64>,
    a11y_announcements: Vec<ScreenReaderAnnouncement>,
    a11y_dropped: usize,
    /// Optional deterministic gesture recognizer fed on injected events & clock advances.
    gesture_recognizer: Option<ftui_core::gesture::GestureRecognizer>,
}

impl<M: Model> ProgramSimulator<M> {
    /// Create a new simulator with the given model.
    ///
    /// The model is not initialized until [`init`](Self::init) is called.
    pub fn new(model: M) -> Self {
        Self {
            model,
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            frames: Vec::new(),
            command_log: Vec::new(),
            running: true,
            initialized: false,
            shutdown_complete: false,
            handling_error: false,
            tick_rate: None,
            now: Duration::ZERO,
            next_tick_at: None,
            tick_count: 0,
            tick_strategy: None,
            last_active_screen_for_strategy: None,
            active_subscriptions: Vec::new(),
            logs: Vec::new(),
            clipboard_requests: Vec::new(),
            errors: Vec::new(),
            state_registry: None,
            locale_context: LocaleContext::new("en"),
            frame_idx: 0,
            accessibility: None,
            a11y_preferences: AccessibilityPreferences::none(),
            a11y_tree: A11yTree::empty(),
            a11y_order: Vec::new(),
            a11y_announcements: Vec::new(),
            a11y_dropped: 0,
            gesture_recognizer: None,
        }
    }

    /// Enable deterministic gesture recognition (`Model::on_gesture`) driven by
    /// the simulator's injected events and monotonic clock.
    #[must_use]
    pub fn with_gestures(mut self, config: ftui_core::gesture::GestureConfig) -> Self {
        self.gesture_recognizer = Some(ftui_core::gesture::GestureRecognizer::new(config));
        self
    }

    /// Enable, reconfigure, or disable deterministic gesture recognition.
    pub fn set_gestures(&mut self, config: Option<ftui_core::gesture::GestureConfig>) {
        self.gesture_recognizer = config.map(ftui_core::gesture::GestureRecognizer::new);
    }

    /// Create a new simulator with the given model and persistence registry.
    ///
    /// When provided, `Cmd::SaveState`/`Cmd::RestoreState` will flush/load
    /// through the registry, mirroring runtime behavior.
    pub fn with_registry(model: M, registry: Arc<StateRegistry>) -> Self {
        let mut sim = Self::new(model);
        sim.state_registry = Some(registry);
        sim
    }

    /// Attach a [`TickStrategy`](crate::tick_strategy::TickStrategy) for selective per-screen tick dispatch.
    #[must_use]
    pub fn with_tick_strategy(
        mut self,
        strategy: impl crate::tick_strategy::TickStrategy + 'static,
    ) -> Self {
        self.tick_strategy = Some(Box::new(strategy));
        self.last_active_screen_for_strategy = None;
        self
    }

    /// Configure an explicit [`LocaleContext`] for rendered frames.
    #[must_use]
    pub fn with_locale_context(mut self, locale_context: LocaleContext) -> Self {
        self.locale_context = locale_context;
        self
    }

    /// Configure a fixed locale (setting `frame.text_direction` automatically).
    #[must_use]
    pub fn with_locale(mut self, locale: impl Into<Locale>) -> Self {
        self.locale_context = LocaleContext::new(locale);
        self
    }

    /// Update the active locale on the simulator's locale context.
    pub fn set_locale(&mut self, locale: impl Into<Locale>) {
        self.locale_context.set_locale(locale);
    }

    /// Access the simulator's [`LocaleContext`].
    #[must_use]
    pub fn locale_context(&self) -> &LocaleContext {
        &self.locale_context
    }

    /// Enable the local accessibility channel, mirroring [`crate::program::Program`] and `StepProgram`.
    #[must_use]
    pub fn with_accessibility(mut self, policy: ScreenReaderPolicy) -> Self {
        self.set_accessibility_policy(Some(policy));
        self
    }

    /// Enable, update, or disable accessibility collection at runtime.
    pub fn set_accessibility_policy(&mut self, policy: Option<ScreenReaderPolicy>) {
        if self.accessibility == policy {
            return;
        }
        self.accessibility = policy;
        self.a11y_announcements.clear();
        self.a11y_dropped = 0;
        if policy.is_none() {
            self.a11y_tree = A11yTree::empty();
            self.a11y_order.clear();
        }
    }

    /// Active accessibility policy, or `None` when disabled.
    #[must_use]
    pub fn accessibility_policy(&self) -> Option<ScreenReaderPolicy> {
        self.accessibility
    }

    /// Configure host accessibility preferences (reduced motion, high contrast, forced colors).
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

    /// Latest finalized accessibility tree, absent when disabled.
    #[must_use]
    pub fn accessibility_tree(&self) -> Option<&A11yTree> {
        self.accessibility.map(|_| &self.a11y_tree)
    }

    /// Reading order from the latest captured frame.
    #[must_use]
    pub fn accessibility_order(&self) -> &[u64] {
        &self.a11y_order
    }

    /// Announcements from the latest captured frame, unless already drained.
    #[must_use]
    pub fn accessibility_announcements(&self) -> &[ScreenReaderAnnouncement] {
        &self.a11y_announcements
    }

    /// Drain the latest captured frame's bounded announcement batch.
    pub fn take_accessibility_announcements(&mut self) -> ScreenReaderAnnouncements {
        ScreenReaderAnnouncements {
            announcements: std::mem::take(&mut self.a11y_announcements),
            dropped_count: std::mem::take(&mut self.a11y_dropped),
        }
    }

    /// Bounded text mirror of the latest accessibility tree, absent when disabled.
    #[must_use]
    pub fn accessibility_mirror(&self) -> Option<ScreenReaderMirror> {
        self.accessibility
            .map(|policy| self.a11y_tree.screen_reader_mirror(policy))
    }

    /// Name of the active tick strategy, if one is configured.
    #[must_use]
    pub fn tick_strategy_name(&self) -> Option<&str> {
        self.tick_strategy
            .as_deref()
            .map(crate::tick_strategy::TickStrategy::name)
    }

    /// Initialize the model once and execute its startup commands.
    ///
    /// Should be called once before injecting events or capturing frames.
    pub fn init(&mut self) {
        if self.initialized || self.shutdown_complete {
            return;
        }
        self.initialized = true;
        let cmd = self.model.init();
        self.execute_cmd(cmd);
        self.poll_subscriptions();
        self.check_screen_transition();
    }

    /// Inject terminal events into the model.
    ///
    /// Each event is converted to a message via `From<Event>` and dispatched
    /// through `Model::update()`. Commands returned from update are executed.
    /// When gesture recognition is enabled via [`with_gestures`](Self::with_gestures),
    /// any semantic gestures produced by the event are delivered to
    /// [`Model::on_gesture`] immediately afterwards (matching native `Program`).
    pub fn inject_events(&mut self, events: &[Event]) {
        for event in events {
            if !self.running {
                break;
            }
            let gestures = self
                .gesture_recognizer
                .as_mut()
                .map(|recognizer| recognizer.process_at(event, self.now))
                .unwrap_or_default();
            let msg = M::Message::from(event.clone());
            let cmd = self.model.update(msg);
            self.execute_cmd(cmd);
            self.poll_subscriptions();
            self.check_screen_transition();
            if self.running {
                for gesture in gestures {
                    self.deliver_gesture(gesture);
                    if !self.running {
                        break;
                    }
                }
            }
        }
    }

    fn deliver_gesture(&mut self, gesture: ftui_core::semantic_event::SemanticEvent) {
        if !self.running || self.shutdown_complete {
            return;
        }
        let cmd = self.model.on_gesture(gesture);
        self.execute_cmd(cmd);
        self.poll_subscriptions();
        self.check_screen_transition();
    }

    /// Inject a single terminal event into the model.
    ///
    /// The event is converted to a message via `From<Event>` and dispatched
    /// through `Model::update()`. Commands returned from update are executed.
    pub fn inject_event(&mut self, event: Event) {
        self.inject_events(&[event]);
    }

    /// Send a specific message to the model.
    ///
    /// The message is dispatched through `Model::update()` and returned
    /// commands are executed.
    pub fn send(&mut self, msg: M::Message) {
        if !self.running {
            return;
        }
        let cmd = self.model.update(msg);
        self.execute_cmd(cmd);
        self.poll_subscriptions();
        self.check_screen_transition();
    }

    /// Current deterministic monotonic simulator time.
    #[inline]
    pub fn now(&self) -> Duration {
        self.now
    }

    /// Advance deterministic time and deliver every scheduled tick and
    /// long-press gesture deadline now due in chronological order.
    ///
    /// Positive tick intervals are delivered at their exact deadlines. A zero
    /// interval remains manually driven to avoid an unbounded loop.
    pub fn advance_time(&mut self, delta: Duration) -> usize {
        let target = self.now.saturating_add(delta);
        let mut delivered = 0_usize;

        while self.running {
            let next_tick = self.next_tick_at.filter(|&due| due <= target);
            let next_long_press = self
                .gesture_recognizer
                .as_ref()
                .and_then(ftui_core::gesture::GestureRecognizer::long_press_deadline_at)
                .filter(|&due| due <= target);

            match (next_tick, next_long_press) {
                (None, None) => break,
                (Some(tick_due), Some(lp_due)) if lp_due <= tick_due => {
                    self.now = lp_due;
                    if let Some(gesture) = self
                        .gesture_recognizer
                        .as_mut()
                        .and_then(|r| r.check_long_press_at(self.now))
                    {
                        self.deliver_gesture(gesture);
                    }
                }
                (None, Some(lp_due)) => {
                    self.now = lp_due;
                    if let Some(gesture) = self
                        .gesture_recognizer
                        .as_mut()
                        .and_then(|r| r.check_long_press_at(self.now))
                    {
                        self.deliver_gesture(gesture);
                    }
                }
                (Some(tick_due), _) => {
                    self.now = tick_due;
                    self.next_tick_at = self
                        .tick_rate
                        .filter(|rate| !rate.is_zero())
                        .and_then(|rate| tick_due.checked_add(rate));
                    self.tick();
                    delivered = delivered.saturating_add(1);
                }
            }
        }

        self.now = target;
        if self.running
            && let Some(gesture) = self
                .gesture_recognizer
                .as_mut()
                .and_then(|r| r.check_long_press_at(self.now))
        {
            self.deliver_gesture(gesture);
        }
        delivered
    }

    /// Deliver one tick immediately without advancing deterministic time.
    pub fn tick(&mut self) {
        if !self.running {
            return;
        }
        self.tick_count = self.tick_count.wrapping_add(1);
        let tick_count = self.tick_count;
        let mut used_screen_dispatch = false;

        if let Some(strategy) = self.tick_strategy.as_mut() {
            let dispatch_snapshot = self.model.as_screen_tick_dispatch().map(|dispatch| {
                let active = dispatch.active_screen_id();
                let all_screens = dispatch.screen_ids();
                (active, all_screens)
            });

            if let Some((active, all_screens)) = dispatch_snapshot {
                used_screen_dispatch = true;
                if let Some(previous_active) = self.last_active_screen_for_strategy.as_deref()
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
                            == crate::tick_strategy::TickDecision::Tick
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
            }
        }

        if used_screen_dispatch {
            if self.running {
                self.poll_subscriptions();
            }
        } else {
            self.last_active_screen_for_strategy = None;
            self.send(M::Message::from(Event::Tick));
        }
    }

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
            if self.running {
                self.poll_subscriptions();
            }
        }
        self.last_active_screen_for_strategy = Some(current_active);
    }

    /// Reconcile the model's declarative subscriptions without starting
    /// background threads.
    ///
    /// Tests explicitly deliver subscription messages with
    /// [`deliver_subscription`](Self::deliver_subscription), keeping ordering
    /// and time fully deterministic.
    pub fn poll_subscriptions(&mut self) -> &[SubId] {
        if self.shutdown_complete {
            self.active_subscriptions.clear();
            return &self.active_subscriptions;
        }

        let mut ids: Vec<_> = self
            .model
            .subscriptions()
            .into_iter()
            .map(|subscription| subscription.id())
            .collect();
        ids.sort_unstable();
        ids.dedup();
        self.active_subscriptions = ids;
        &self.active_subscriptions
    }

    /// IDs of subscriptions active at the last deterministic reconciliation.
    #[inline]
    pub fn active_subscription_ids(&self) -> &[SubId] {
        &self.active_subscriptions
    }

    /// Deliver one message from an active declarative subscription.
    pub fn deliver_subscription(
        &mut self,
        id: SubId,
        msg: M::Message,
    ) -> Result<(), SimulatorError> {
        if !self.running {
            return Err(SimulatorError::NotRunning);
        }
        if !self.active_subscriptions.contains(&id) {
            let error = SimulatorError::InactiveSubscription(id);
            self.report_error(error.to_string());
            return Err(error);
        }

        let cmd = self.model.update(msg);
        self.execute_cmd(cmd);
        self.check_screen_transition();
        self.poll_subscriptions();
        Ok(())
    }

    /// Inject a runtime error through `Model::on_error`.
    pub fn report_error(&mut self, error: impl Into<String>) {
        let error = error.into();
        self.errors.push(error.clone());
        self.command_log.push(CmdRecord::Error(error.clone()));

        if self.handling_error || self.shutdown_complete {
            return;
        }

        self.handling_error = true;
        let cmd = self.model.on_error(&error);
        self.execute_lifecycle_cmd(cmd);
        self.handling_error = false;
        self.poll_subscriptions();
    }

    /// Cancel the simulated runtime and complete shutdown exactly once.
    pub fn cancel(&mut self) {
        self.running = false;
        self.shutdown();
    }

    /// Run `Model::on_shutdown` and clear simulated subscriptions exactly once.
    pub fn shutdown(&mut self) {
        if self.shutdown_complete {
            return;
        }
        self.shutdown_complete = true;
        self.running = false;
        self.command_log.push(CmdRecord::Shutdown);
        if let Some(ref mut strategy) = self.tick_strategy {
            strategy.shutdown();
        }
        let cmd = self.model.on_shutdown();
        self.execute_lifecycle_cmd(cmd);
        self.active_subscriptions.clear();
    }

    /// Whether the one-shot shutdown contract has completed.
    #[inline]
    pub fn is_shutdown(&self) -> bool {
        self.shutdown_complete
    }

    /// Errors delivered through `Model::on_error`.
    #[inline]
    pub fn errors(&self) -> &[String] {
        &self.errors
    }

    /// Capture the current frame at the given dimensions.
    ///
    /// Calls `Model::view()` to render into a fresh buffer and stores the
    /// result. When accessibility is enabled, finalizes the tree, filters
    /// screen-reader announcements according to [`a11y_preferences`](Self::a11y_preferences),
    /// and dispatches [`Model::on_accessibility`] when the tree changed.
    /// Returns a reference to the captured buffer.
    pub fn capture_frame(&mut self, width: u16, height: u16) -> &Buffer {
        let rendered_frame_idx = self.frame_idx;
        self.frame_idx = self.frame_idx.wrapping_add(1);
        let mut a11y_builder = self.accessibility.map(|_| A11yTreeBuilder::new());
        let (rendered_buffer, a11y_order) = {
            let mut frame = Frame::new(width, height, &mut self.pool);
            frame.set_links(&mut self.links);
            frame.text_direction = self.locale_context.direction().into();
            if let Some(builder) = a11y_builder.as_mut() {
                frame.set_a11y(builder);
            }
            self.model.view(&mut frame);
            frame.finish_a11y();
            let order = frame.take_a11y_order();
            (frame.buffer, order)
        };
        let a11y_tree = a11y_builder.map(A11yTreeBuilder::build);
        self.frames.push(rendered_buffer);

        if let (Some(tree), Some(policy)) = (a11y_tree, self.accessibility) {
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
            if changed && self.running && !self.shutdown_complete {
                let cmd = self.model.on_accessibility(AccessibilityFrame {
                    frame_idx: rendered_frame_idx,
                    tree: &self.a11y_tree,
                    order: &self.a11y_order,
                    announcements: &self.a11y_announcements,
                    dropped: self.a11y_dropped,
                });
                self.execute_cmd(cmd);
                self.poll_subscriptions();
                self.check_screen_transition();
            }
        }

        self.frames.last().expect("frame just pushed")
    }

    /// Get all captured frame buffers.
    pub fn frames(&self) -> &[Buffer] {
        &self.frames
    }

    /// Get the most recently captured frame buffer, if any.
    pub fn last_frame(&self) -> Option<&Buffer> {
        self.frames.last()
    }

    /// Get the number of captured frames.
    pub fn frame_count(&self) -> usize {
        self.frames.len()
    }

    /// Get a reference to the model.
    #[inline]
    pub fn model(&self) -> &M {
        &self.model
    }

    /// Get a mutable reference to the model.
    #[inline]
    pub fn model_mut(&mut self) -> &mut M {
        &mut self.model
    }

    /// Access the simulator grapheme pool used to render captured frames.
    #[inline]
    pub fn pool(&self) -> &GraphemePool {
        &self.pool
    }

    /// Access the simulator OSC 8 hyperlink registry bound to captured frames.
    #[inline]
    pub fn links(&self) -> &LinkRegistry {
        &self.links
    }

    /// Check if the simulated program is still running.
    ///
    /// Returns `false` after a `Cmd::Quit` has been executed.
    #[inline]
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Get the current tick rate (if any).
    #[inline]
    pub fn tick_rate(&self) -> Option<Duration> {
        self.tick_rate
    }

    /// Get all log messages emitted via `Cmd::Log`.
    #[inline]
    pub fn logs(&self) -> &[String] {
        &self.logs
    }

    /// Clipboard commands in execution order. Replies must be injected explicitly.
    pub fn clipboard_requests(&self) -> &[ClipboardRequest] {
        &self.clipboard_requests
    }

    /// Get the command execution log.
    #[inline]
    pub fn command_log(&self) -> &[CmdRecord] {
        &self.command_log
    }

    /// Clear all captured frames.
    pub fn clear_frames(&mut self) {
        self.frames.clear();
    }

    /// Clear all logs.
    pub fn clear_logs(&mut self) {
        self.logs.clear();
    }

    /// Execute a lifecycle command after normal message dispatch has stopped.
    fn execute_lifecycle_cmd(&mut self, cmd: Cmd<M::Message>) {
        let was_running = std::mem::replace(&mut self.running, true);
        self.execute_cmd(cmd);
        self.running = was_running && self.running;
    }

    /// Execute a command without IO.
    ///
    /// Cmd::Msg runs update and then its result; Cmd::Log records the text;
    /// IO-dependent operations are simulated (no real terminal writes).
    /// Save/Restore use the configured registry when present.
    ///
    /// Like `Program`, commands run depth-first from an explicit stack of
    /// batch iterators. Running each `update` result recursively overflowed
    /// the stack for a model that takes one step per `Cmd::Msg`.
    fn execute_cmd(&mut self, cmd: Cmd<M::Message>) {
        let mut batches: Vec<std::vec::IntoIter<Cmd<M::Message>>> = Vec::new();
        let mut next = Some(cmd);
        loop {
            let cmd = match next.take() {
                Some(cmd) => cmd,
                None => {
                    // Resume the innermost batch. A batch stops after any
                    // command that ends the program.
                    let Some(rest) = batches.last_mut() else {
                        return;
                    };
                    if !self.running {
                        return;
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
            next = self.execute_one_cmd(cmd, &mut batches);
        }
    }

    /// Execute `cmd` for [`Self::execute_cmd`], returning the command to run
    /// next and pushing the rest of a batch onto `batches`.
    fn execute_one_cmd(
        &mut self,
        cmd: Cmd<M::Message>,
        batches: &mut Vec<std::vec::IntoIter<Cmd<M::Message>>>,
    ) -> Option<Cmd<M::Message>> {
        match cmd {
            Cmd::None => {
                self.command_log.push(CmdRecord::None);
            }
            Cmd::Quit => {
                self.running = false;
                self.command_log.push(CmdRecord::Quit);
            }
            Cmd::Msg(m) => {
                self.command_log.push(CmdRecord::Msg);
                return Some(self.model.update(m));
            }
            Cmd::Batch(cmds) => {
                self.command_log.push(CmdRecord::Batch(cmds.len()));
                let mut rest = cmds.into_iter();
                let first = rest.next();
                batches.push(rest);
                return first;
            }
            Cmd::Sequence(cmds) => {
                self.command_log.push(CmdRecord::Sequence(cmds.len()));
                let mut rest = cmds.into_iter();
                let first = rest.next();
                batches.push(rest);
                return first;
            }
            Cmd::Tick(duration) => {
                if self.tick_rate != Some(duration) {
                    self.tick_rate = Some(duration);
                    self.next_tick_at = if duration.is_zero() {
                        None
                    } else {
                        self.now.checked_add(duration)
                    };
                }
                self.command_log.push(CmdRecord::Tick(duration));
            }
            Cmd::Log { text, mode } => {
                let text = sanitize_with(&text, mode).into_owned();
                self.command_log.push(CmdRecord::Log {
                    text: text.clone(),
                    mode,
                });
                self.logs.push(text);
            }
            Cmd::SetMouseCapture(enabled) => {
                self.command_log.push(CmdRecord::MouseCapture(enabled));
            }
            Cmd::SetClipboard(text) => {
                let request = ClipboardRequest::Set(text);
                self.command_log.push(CmdRecord::Clipboard(request.clone()));
                self.clipboard_requests.push(request);
            }
            Cmd::GetClipboard => {
                self.command_log
                    .push(CmdRecord::Clipboard(ClipboardRequest::Get));
                self.clipboard_requests.push(ClipboardRequest::Get);
            }
            Cmd::Task(_, f) => {
                self.command_log.push(CmdRecord::Task);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
                    Ok(msg) => {
                        return Some(self.model.update(msg));
                    }
                    Err(payload) => {
                        let error = if let Some(message) = payload.downcast_ref::<&str>() {
                            (*message).to_owned()
                        } else if let Some(message) = payload.downcast_ref::<String>() {
                            message.clone()
                        } else {
                            "background task panicked with a non-string payload".to_owned()
                        };
                        self.report_error(format!("background task failed: {error}"));
                    }
                }
            }
            Cmd::SaveState => {
                self.command_log.push(CmdRecord::SaveState);
                let error = self
                    .state_registry
                    .as_ref()
                    .and_then(|registry| registry.flush().err())
                    .map(|error| format!("state save failed: {error}"));
                if let Some(error) = error {
                    self.report_error(error);
                }
            }
            Cmd::RestoreState => {
                self.command_log.push(CmdRecord::RestoreState);
                let error = self
                    .state_registry
                    .as_ref()
                    .and_then(|registry| registry.load().err())
                    .map(|error| format!("state restore failed: {error}"));
                if let Some(error) = error {
                    self.report_error(error);
                }
            }
            Cmd::SetTickStrategy(strategy) => {
                let name = strategy.name().to_owned();
                self.command_log.push(CmdRecord::SetTickStrategy(name));
                if let Some(ref mut prev) = self.tick_strategy {
                    prev.shutdown();
                }
                self.tick_strategy = Some(strategy);
                self.last_active_screen_for_strategy = None;
            }
            Cmd::SetA11yPreferences(preferences) => {
                self.a11y_preferences = preferences;
                self.command_log
                    .push(CmdRecord::SetA11yPreferences(preferences));
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_core::event::{KeyCode, KeyEvent, KeyEventKind, Modifiers};
    use std::cell::RefCell;
    use std::sync::Arc;

    // ---------- Test model ----------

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
    }

    impl From<Event> for CounterMsg {
        fn from(event: Event) -> Self {
            match event {
                Event::Key(k) if k.code == KeyCode::Char('+') => CounterMsg::Increment,
                Event::Key(k) if k.code == KeyCode::Char('-') => CounterMsg::Decrement,
                Event::Key(k) if k.code == KeyCode::Char('r') => CounterMsg::Reset,
                Event::Key(k) if k.code == KeyCode::Char('q') => CounterMsg::Quit,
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
            }
        }

        fn view(&self, frame: &mut Frame) {
            // Render counter value as text in the first row
            let text = format!("Count: {}", self.value);
            for (i, c) in text.chars().enumerate() {
                if (i as u16) < frame.width() {
                    use ftui_render::cell::Cell;
                    frame.buffer.set_raw(i as u16, 0, Cell::from_char(c));
                }
            }
        }
    }

    fn key_event(c: char) -> Event {
        Event::Key(KeyEvent {
            code: KeyCode::Char(c),
            modifiers: Modifiers::empty(),
            kind: KeyEventKind::Press,
        })
    }

    fn resize_event(width: u16, height: u16) -> Event {
        Event::Resize { width, height }
    }

    #[derive(Default)]
    struct ResizeTracker {
        last: Option<(u16, u16)>,
        history: Vec<(u16, u16)>,
    }

    #[derive(Debug, Clone, Copy)]
    enum ResizeMsg {
        Resize(u16, u16),
        Quit,
        Noop,
    }

    impl From<Event> for ResizeMsg {
        fn from(event: Event) -> Self {
            match event {
                Event::Resize { width, height } => Self::Resize(width, height),
                Event::Key(k) if k.code == KeyCode::Char('q') => Self::Quit,
                _ => Self::Noop,
            }
        }
    }

    impl Model for ResizeTracker {
        type Message = ResizeMsg;

        fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
            match msg {
                ResizeMsg::Resize(width, height) => {
                    self.last = Some((width, height));
                    self.history.push((width, height));
                    Cmd::none()
                }
                ResizeMsg::Quit => Cmd::quit(),
                ResizeMsg::Noop => Cmd::none(),
            }
        }

        fn view(&self, _frame: &mut Frame) {}
    }

    #[derive(Default)]
    struct PersistModel;

    #[derive(Debug, Clone, Copy)]
    enum PersistMsg {
        Save,
        Restore,
        Noop,
    }

    impl From<Event> for PersistMsg {
        fn from(event: Event) -> Self {
            match event {
                Event::Key(k) if k.code == KeyCode::Char('s') => Self::Save,
                Event::Key(k) if k.code == KeyCode::Char('r') => Self::Restore,
                _ => Self::Noop,
            }
        }
    }

    impl Model for PersistModel {
        type Message = PersistMsg;

        fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
            match msg {
                PersistMsg::Save => Cmd::save_state(),
                PersistMsg::Restore => Cmd::restore_state(),
                PersistMsg::Noop => Cmd::none(),
            }
        }

        fn view(&self, _frame: &mut Frame) {}
    }

    // ---------- Tests ----------

    #[test]
    fn new_simulator() {
        let sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        assert!(sim.is_running());
        assert_eq!(sim.model().value, 0);
        assert!(!sim.model().initialized);
        assert_eq!(sim.frame_count(), 0);
        assert!(sim.logs().is_empty());
    }

    #[test]
    fn clipboard_requests_preserve_order_without_fabricated_replies() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();
        sim.execute_cmd(Cmd::sequence(vec![
            Cmd::set_clipboard("界"),
            Cmd::get_clipboard(),
        ]));
        assert_eq!(
            sim.clipboard_requests(),
            &[ClipboardRequest::Set("界".into()), ClipboardRequest::Get]
        );
        assert_eq!(sim.model().value, 0);
        assert!(matches!(
            sim.command_log().last(),
            Some(CmdRecord::Clipboard(ClipboardRequest::Get))
        ));
    }

    #[test]
    fn init_calls_model_init() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();
        assert!(sim.model().initialized);
    }

    #[test]
    fn inject_events_processes_all() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        let events = vec![key_event('+'), key_event('+'), key_event('+')];
        sim.inject_events(&events);

        assert_eq!(sim.model().value, 3);
    }

    #[test]
    fn inject_events_stops_on_quit() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        // Quit in the middle - subsequent events should be ignored
        let events = vec![key_event('+'), key_event('q'), key_event('+')];
        sim.inject_events(&events);

        assert_eq!(sim.model().value, 1);
        assert!(!sim.is_running());
    }

    #[test]
    fn save_state_flushes_registry() {
        use crate::state_persistence::StateRegistry;

        let registry = Arc::new(StateRegistry::in_memory());
        registry.set("viewer", 1, vec![1, 2, 3]);
        assert!(registry.is_dirty());

        let mut sim = ProgramSimulator::with_registry(PersistModel, Arc::clone(&registry));
        sim.send(PersistMsg::Save);

        assert!(!registry.is_dirty());
        let stored = registry.get("viewer").expect("entry present");
        assert_eq!(stored.version, 1);
        assert_eq!(stored.data, vec![1, 2, 3]);
    }

    #[test]
    fn restore_state_round_trips_cache() {
        use crate::state_persistence::StateRegistry;

        let registry = Arc::new(StateRegistry::in_memory());
        registry.set("viewer", 7, vec![9, 8, 7]);

        let mut sim = ProgramSimulator::with_registry(PersistModel, Arc::clone(&registry));
        sim.send(PersistMsg::Save);

        let removed = registry.remove("viewer");
        assert!(removed.is_some());
        assert!(registry.get("viewer").is_none());

        sim.send(PersistMsg::Restore);
        let restored = registry.get("viewer").expect("restored entry");
        assert_eq!(restored.version, 7);
        assert_eq!(restored.data, vec![9, 8, 7]);
    }

    #[test]
    fn resize_events_apply_in_order() {
        let mut sim = ProgramSimulator::new(ResizeTracker::default());
        sim.init();

        let events = vec![
            resize_event(80, 24),
            resize_event(100, 40),
            resize_event(120, 50),
        ];
        sim.inject_events(&events);

        assert_eq!(sim.model().history, vec![(80, 24), (100, 40), (120, 50)]);
        assert_eq!(sim.model().last, Some((120, 50)));
    }

    #[test]
    fn resize_events_after_quit_are_ignored() {
        let mut sim = ProgramSimulator::new(ResizeTracker::default());
        sim.init();

        let events = vec![resize_event(80, 24), key_event('q'), resize_event(120, 50)];
        sim.inject_events(&events);

        assert!(!sim.is_running());
        assert_eq!(sim.model().history, vec![(80, 24)]);
        assert_eq!(sim.model().last, Some((80, 24)));
    }

    #[test]
    fn send_message_directly() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::Decrement);

        assert_eq!(sim.model().value, 1);
    }

    #[test]
    fn capture_frame_renders_correctly() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 42,
            initialized: false,
        });
        sim.init();

        let buf = sim.capture_frame(80, 24);

        // "Count: 42" should be rendered
        assert_eq!(buf.get(0, 0).unwrap().content.as_char(), Some('C'));
        assert_eq!(buf.get(1, 0).unwrap().content.as_char(), Some('o'));
        assert_eq!(buf.get(7, 0).unwrap().content.as_char(), Some('4'));
        assert_eq!(buf.get(8, 0).unwrap().content.as_char(), Some('2'));
    }

    #[test]
    fn multiple_frame_captures() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.capture_frame(80, 24);
        sim.send(CounterMsg::Increment);
        sim.capture_frame(80, 24);

        assert_eq!(sim.frame_count(), 2);

        // First frame: "Count: 0"
        assert_eq!(
            sim.frames()[0].get(7, 0).unwrap().content.as_char(),
            Some('0')
        );
        // Second frame: "Count: 1"
        assert_eq!(
            sim.frames()[1].get(7, 0).unwrap().content.as_char(),
            Some('1')
        );
    }

    #[test]
    fn quit_command_stops_running() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        assert!(sim.is_running());
        sim.send(CounterMsg::Quit);
        assert!(!sim.is_running());
    }

    #[test]
    fn log_command_records_text() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 5,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::LogValue);

        assert_eq!(sim.logs(), &["value=5"]);
    }

    #[test]
    fn batch_command_executes_all() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::BatchIncrement(5));

        assert_eq!(sim.model().value, 5);
    }

    #[test]
    fn tick_command_sets_rate() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });

        assert!(sim.tick_rate().is_none());

        // Manually execute a tick command through the model
        // We'll test by checking the internal tick_rate after setting it
        // via the execute_cmd path. Since Counter doesn't emit ticks,
        // we'll test via the command log.
        sim.execute_cmd(Cmd::tick(Duration::from_millis(100)));

        assert_eq!(sim.tick_rate(), Some(Duration::from_millis(100)));
    }

    #[test]
    fn deterministic_clock_stops_when_next_deadline_would_overflow() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.execute_cmd(Cmd::tick(Duration::MAX));

        assert_eq!(sim.advance_time(Duration::MAX), 1);
        assert_eq!(sim.now(), Duration::MAX);
        assert_eq!(sim.advance_time(Duration::ZERO), 0);
    }

    #[test]
    fn command_log_records_all() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::Quit);

        // init returns Cmd::None, then Increment returns Cmd::None, then Quit returns Cmd::Quit
        assert!(sim.command_log().len() >= 3);
        assert!(matches!(sim.command_log().last(), Some(CmdRecord::Quit)));
    }

    #[test]
    fn clear_frames() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.capture_frame(10, 10);
        sim.capture_frame(10, 10);
        assert_eq!(sim.frame_count(), 2);

        sim.clear_frames();
        assert_eq!(sim.frame_count(), 0);
    }

    #[test]
    fn clear_logs() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();
        sim.send(CounterMsg::LogValue);
        assert_eq!(sim.logs().len(), 1);

        sim.clear_logs();
        assert!(sim.logs().is_empty());
    }

    #[test]
    fn model_mut_access() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });

        sim.model_mut().value = 100;
        assert_eq!(sim.model().value, 100);
    }

    #[test]
    fn last_frame() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });

        assert!(sim.last_frame().is_none());

        sim.capture_frame(10, 10);
        assert!(sim.last_frame().is_some());
    }

    #[test]
    fn send_after_quit_is_ignored() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Quit);
        assert!(!sim.is_running());

        sim.send(CounterMsg::Increment);
        // Value should not change since we quit
        assert_eq!(sim.model().value, 0);
    }

    // =========================================================================
    // DETERMINISM TESTS - ProgramSimulator determinism (bd-2nu8.10.3)
    // =========================================================================

    #[test]
    fn identical_inputs_yield_identical_outputs() {
        fn run_scenario() -> (i32, Vec<u8>) {
            let mut sim = ProgramSimulator::new(Counter {
                value: 0,
                initialized: false,
            });
            sim.init();

            sim.send(CounterMsg::Increment);
            sim.send(CounterMsg::Increment);
            sim.send(CounterMsg::Decrement);
            sim.send(CounterMsg::BatchIncrement(3));

            let buf = sim.capture_frame(20, 10);
            let mut frame_bytes = Vec::new();
            for y in 0..10 {
                for x in 0..20 {
                    if let Some(cell) = buf.get(x, y)
                        && let Some(c) = cell.content.as_char()
                    {
                        frame_bytes.push(c as u8);
                    }
                }
            }
            (sim.model().value, frame_bytes)
        }

        let (value1, frame1) = run_scenario();
        let (value2, frame2) = run_scenario();
        let (value3, frame3) = run_scenario();

        assert_eq!(value1, value2);
        assert_eq!(value2, value3);
        assert_eq!(value1, 4); // 0 + 1 + 1 - 1 + 3 = 4

        assert_eq!(frame1, frame2);
        assert_eq!(frame2, frame3);
    }

    #[test]
    fn command_log_records_in_order() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::LogValue);
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::LogValue);

        let log = sim.command_log();

        // Find Log entries and verify they're in order
        let log_entries: Vec<_> = log
            .iter()
            .filter_map(|r| {
                if let CmdRecord::Log { text: s, .. } = r {
                    Some(s.as_str())
                } else {
                    None
                }
            })
            .collect();

        assert_eq!(log_entries, vec!["value=1", "value=2"]);
    }

    #[test]
    fn log_modes_capture_policy_and_preserve_command_mode() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();
        let payload = "a\x1b[31mb\x1b[2Jc\x1b]0;secret\x07d\n";
        sim.execute_cmd(Cmd::sequence(vec![
            Cmd::log(payload),
            Cmd::log_sgr_only(payload),
            Cmd::log_raw(payload),
            Cmd::quit(),
            Cmd::log("unreachable"),
        ]));
        assert_eq!(sim.logs(), &["abcd\n", "a\x1b[31mbcd\n", payload]);
        let records: Vec<_> = sim
            .command_log()
            .iter()
            .filter_map(|record| match record {
                CmdRecord::Log { text, mode } => Some((text.as_str(), *mode)),
                _ => None,
            })
            .collect();
        assert_eq!(
            records,
            [
                ("abcd\n", SanitizeMode::Strip),
                ("a\x1b[31mbcd\n", SanitizeMode::SgrOnly),
                (payload, SanitizeMode::Raw),
            ]
        );
    }

    #[test]
    fn sequence_command_records_correctly() {
        // Model that emits a sequence command
        struct SeqModel {
            steps: Vec<i32>,
        }

        #[derive(Debug)]
        enum SeqMsg {
            Step(i32),
            TriggerSeq,
        }

        impl From<Event> for SeqMsg {
            fn from(_: Event) -> Self {
                SeqMsg::Step(0)
            }
        }

        impl Model for SeqModel {
            type Message = SeqMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    SeqMsg::Step(n) => {
                        self.steps.push(n);
                        Cmd::none()
                    }
                    SeqMsg::TriggerSeq => Cmd::sequence(vec![
                        Cmd::msg(SeqMsg::Step(1)),
                        Cmd::msg(SeqMsg::Step(2)),
                        Cmd::msg(SeqMsg::Step(3)),
                    ]),
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(SeqModel { steps: vec![] });
        sim.init();
        sim.send(SeqMsg::TriggerSeq);

        // Verify sequence is recorded
        let has_sequence = sim
            .command_log()
            .iter()
            .any(|r| matches!(r, CmdRecord::Sequence(3)));
        assert!(has_sequence, "Should record Sequence(3)");

        // Verify steps executed in order
        assert_eq!(sim.model().steps, vec![1, 2, 3]);
    }

    #[test]
    fn batch_command_records_correctly() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::BatchIncrement(5));

        // Should have Batch(5) in the log
        let has_batch = sim
            .command_log()
            .iter()
            .any(|r| matches!(r, CmdRecord::Batch(5)));
        assert!(has_batch, "Should record Batch(5)");

        assert_eq!(sim.model().value, 5);
    }

    struct OrderingModel {
        trace: RefCell<Vec<&'static str>>,
    }

    impl OrderingModel {
        fn new() -> Self {
            Self {
                trace: RefCell::new(Vec::new()),
            }
        }

        fn trace(&self) -> Vec<&'static str> {
            self.trace.borrow().clone()
        }
    }

    #[derive(Debug)]
    enum OrderingMsg {
        Step(&'static str),
        StartSequence,
        StartBatch,
    }

    impl From<Event> for OrderingMsg {
        fn from(_: Event) -> Self {
            OrderingMsg::StartSequence
        }
    }

    impl Model for OrderingModel {
        type Message = OrderingMsg;

        fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
            match msg {
                OrderingMsg::Step(tag) => {
                    self.trace.borrow_mut().push(tag);
                    Cmd::none()
                }
                OrderingMsg::StartSequence => Cmd::sequence(vec![
                    Cmd::msg(OrderingMsg::Step("seq-1")),
                    Cmd::msg(OrderingMsg::Step("seq-2")),
                    Cmd::msg(OrderingMsg::Step("seq-3")),
                ]),
                OrderingMsg::StartBatch => Cmd::batch(vec![
                    Cmd::msg(OrderingMsg::Step("batch-1")),
                    Cmd::msg(OrderingMsg::Step("batch-2")),
                    Cmd::msg(OrderingMsg::Step("batch-3")),
                ]),
            }
        }

        fn view(&self, _frame: &mut Frame) {
            self.trace.borrow_mut().push("view");
        }
    }

    #[test]
    fn long_msg_and_task_chains_run_without_recursion() {
        // One step per `Cmd::Msg` or inline task. Running each `update`
        // result recursively overflowed the stack at about 10k steps.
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

        let mut sim = ProgramSimulator::new(Walker { steps: 0 });
        sim.send(WalkMsg::Step(200_000));
        assert_eq!(sim.model().steps, 200_000);
    }

    #[test]
    fn sequence_preserves_update_order_before_view() {
        let mut sim = ProgramSimulator::new(OrderingModel::new());
        sim.init();

        sim.send(OrderingMsg::StartSequence);
        sim.capture_frame(1, 1);

        assert_eq!(sim.model().trace(), vec!["seq-1", "seq-2", "seq-3", "view"]);
    }

    #[test]
    fn batch_preserves_update_order_before_view() {
        let mut sim = ProgramSimulator::new(OrderingModel::new());
        sim.init();

        sim.send(OrderingMsg::StartBatch);
        sim.capture_frame(1, 1);

        assert_eq!(
            sim.model().trace(),
            vec!["batch-1", "batch-2", "batch-3", "view"]
        );
    }

    #[test]
    fn frame_dimensions_match_request() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 42,
            initialized: false,
        });
        sim.init();

        let buf = sim.capture_frame(100, 50);
        assert_eq!(buf.width(), 100);
        assert_eq!(buf.height(), 50);
    }

    #[test]
    fn multiple_frame_captures_are_independent() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        // Capture at value 0
        sim.capture_frame(20, 10);

        // Change value
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::Increment);

        // Capture at value 2
        sim.capture_frame(20, 10);

        let frames = sim.frames();
        assert_eq!(frames.len(), 2);

        // First frame should show "Count: 0"
        assert_eq!(frames[0].get(7, 0).unwrap().content.as_char(), Some('0'));

        // Second frame should show "Count: 2"
        assert_eq!(frames[1].get(7, 0).unwrap().content.as_char(), Some('2'));
    }

    #[test]
    fn inject_events_processes_in_order() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        // '+' increments, '-' decrements
        let events = vec![
            key_event('+'),
            key_event('+'),
            key_event('+'),
            key_event('-'),
            key_event('+'),
        ];

        sim.inject_events(&events);

        // 0 + 1 + 1 + 1 - 1 + 1 = 3
        assert_eq!(sim.model().value, 3);
    }

    #[test]
    fn task_command_records_task() {
        struct TaskModel {
            result: Option<i32>,
        }

        #[derive(Debug)]
        enum TaskMsg {
            SetResult(i32),
            SpawnTask,
        }

        impl From<Event> for TaskMsg {
            fn from(_: Event) -> Self {
                TaskMsg::SetResult(0)
            }
        }

        impl Model for TaskModel {
            type Message = TaskMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    TaskMsg::SetResult(v) => {
                        self.result = Some(v);
                        Cmd::none()
                    }
                    TaskMsg::SpawnTask => Cmd::task(|| {
                        // Simulate computation
                        TaskMsg::SetResult(42)
                    }),
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(TaskModel { result: None });
        sim.init();
        sim.send(TaskMsg::SpawnTask);

        // Task should execute synchronously in simulator
        assert_eq!(sim.model().result, Some(42));

        // Should have Task record in command log
        let has_task = sim
            .command_log()
            .iter()
            .any(|r| matches!(r, CmdRecord::Task));
        assert!(has_task);
    }

    #[test]
    fn tick_rate_is_set() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });

        assert!(sim.tick_rate().is_none());

        sim.execute_cmd(Cmd::tick(std::time::Duration::from_millis(100)));

        assert_eq!(sim.tick_rate(), Some(std::time::Duration::from_millis(100)));
    }

    #[test]
    fn logs_accumulate_across_messages() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::LogValue);
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::LogValue);
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::LogValue);

        assert_eq!(sim.logs().len(), 3);
        assert_eq!(sim.logs()[0], "value=0");
        assert_eq!(sim.logs()[1], "value=1");
        assert_eq!(sim.logs()[2], "value=2");
    }

    #[test]
    fn deterministic_frame_content_across_runs() {
        fn capture_frame_content(value: i32) -> Vec<Option<char>> {
            let mut sim = ProgramSimulator::new(Counter {
                value,
                initialized: false,
            });
            sim.init();

            let buf = sim.capture_frame(15, 1);
            (0..15)
                .map(|x| buf.get(x, 0).and_then(|c| c.content.as_char()))
                .collect()
        }

        let content1 = capture_frame_content(123);
        let content2 = capture_frame_content(123);
        let content3 = capture_frame_content(123);

        assert_eq!(content1, content2);
        assert_eq!(content2, content3);

        // Should be "Count: 123" followed by None (unwritten cells)
        let expected: Vec<Option<char>> = "Count: 123"
            .chars()
            .map(Some)
            .chain(std::iter::repeat_n(None, 5))
            .collect();
        assert_eq!(content1, expected);
    }

    #[test]
    fn complex_scenario_is_deterministic() {
        fn run_complex_scenario() -> (i32, usize, Vec<String>) {
            let mut sim = ProgramSimulator::new(Counter {
                value: 0,
                initialized: false,
            });
            sim.init();

            // Complex sequence of operations
            for _ in 0..10 {
                sim.send(CounterMsg::Increment);
            }
            sim.send(CounterMsg::LogValue);

            sim.send(CounterMsg::BatchIncrement(5));
            sim.send(CounterMsg::LogValue);

            for _ in 0..3 {
                sim.send(CounterMsg::Decrement);
            }
            sim.send(CounterMsg::LogValue);

            sim.send(CounterMsg::Reset);
            sim.send(CounterMsg::LogValue);

            sim.capture_frame(20, 10);

            (
                sim.model().value,
                sim.command_log().len(),
                sim.logs().to_vec(),
            )
        }

        let result1 = run_complex_scenario();
        let result2 = run_complex_scenario();

        assert_eq!(result1.0, result2.0);
        assert_eq!(result1.1, result2.1);
        assert_eq!(result1.2, result2.2);
    }

    #[test]
    fn model_unchanged_when_not_running() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 5,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Quit);

        let value_before = sim.model().value;
        sim.send(CounterMsg::Increment);
        sim.send(CounterMsg::BatchIncrement(10));
        let value_after = sim.model().value;

        assert_eq!(value_before, value_after);
    }

    #[test]
    fn init_produces_consistent_command_log() {
        // Model with init that returns a command
        struct InitModel {
            init_ran: bool,
        }

        #[derive(Debug)]
        enum InitMsg {
            MarkInit,
        }

        impl From<Event> for InitMsg {
            fn from(_: Event) -> Self {
                InitMsg::MarkInit
            }
        }

        impl Model for InitModel {
            type Message = InitMsg;

            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::msg(InitMsg::MarkInit)
            }

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    InitMsg::MarkInit => {
                        self.init_ran = true;
                        Cmd::none()
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim1 = ProgramSimulator::new(InitModel { init_ran: false });
        let mut sim2 = ProgramSimulator::new(InitModel { init_ran: false });

        sim1.init();
        sim2.init();

        assert_eq!(sim1.model().init_ran, sim2.model().init_ran);
        assert_eq!(sim1.command_log().len(), sim2.command_log().len());
    }

    #[test]
    fn execute_cmd_directly() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });

        // Execute commands directly without going through update
        sim.execute_cmd(Cmd::log("direct log"));
        sim.execute_cmd(Cmd::tick(std::time::Duration::from_secs(1)));

        assert_eq!(sim.logs(), &["direct log"]);
        assert_eq!(sim.tick_rate(), Some(std::time::Duration::from_secs(1)));
    }

    #[test]
    fn save_restore_are_noops_in_simulator() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 7,
            initialized: false,
        });
        sim.init();

        let log_len = sim.command_log().len();
        let tick_rate = sim.tick_rate();
        let value_before = sim.model().value;

        sim.execute_cmd(Cmd::save_state());
        sim.execute_cmd(Cmd::restore_state());

        assert_eq!(
            &sim.command_log()[log_len..],
            &[CmdRecord::SaveState, CmdRecord::RestoreState]
        );
        assert_eq!(sim.tick_rate(), tick_rate);
        assert_eq!(sim.model().value, value_before);
        assert!(sim.is_running());
    }

    #[test]
    fn set_tick_strategy_drives_selective_screen_ticks_in_simulator() {
        use crate::tick_strategy::{ActiveOnly, ScreenTickDispatch, TickDecision, Uniform};

        struct MultiScreenModel {
            active: &'static str,
            active_ticks: Vec<u64>,
            bg_ticks: Vec<u64>,
        }

        enum MultiMsg {
            Switch(&'static str),
            UseUniform(u64),
            Tick,
        }

        impl From<Event> for MultiMsg {
            fn from(_: Event) -> Self {
                Self::Tick
            }
        }

        impl Model for MultiScreenModel {
            type Message = MultiMsg;

            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::set_tick_strategy(ActiveOnly)
            }

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    MultiMsg::Switch(screen) => {
                        self.active = screen;
                        Cmd::none()
                    }
                    MultiMsg::UseUniform(divisor) => Cmd::set_tick_strategy(Uniform::new(divisor)),
                    MultiMsg::Tick => {
                        self.active_ticks.push(0);
                        Cmd::none()
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}

            fn as_screen_tick_dispatch(&mut self) -> Option<&mut dyn ScreenTickDispatch> {
                Some(self)
            }
        }

        impl ScreenTickDispatch for MultiScreenModel {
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

        let mut sim = ProgramSimulator::new(MultiScreenModel {
            active: "alpha",
            active_ticks: Vec::new(),
            bg_ticks: Vec::new(),
        });
        sim.init();
        assert_eq!(sim.tick_strategy_name(), Some("ActiveOnly"));
        assert!(
            sim.command_log()
                .contains(&CmdRecord::SetTickStrategy("ActiveOnly".to_owned()))
        );

        // Under ActiveOnly, background screen "beta" is skipped.
        sim.tick();
        sim.tick();
        assert_eq!(sim.model().active_ticks, vec![1, 2]);
        assert!(sim.model().bg_ticks.is_empty());

        // Switch to Uniform(2): background screen "beta" ticks on even tick counts.
        sim.send(MultiMsg::UseUniform(2));
        assert_eq!(sim.tick_strategy_name(), Some("Uniform"));
        sim.tick(); // tick_count = 3 (odd -> Skip)
        sim.tick(); // tick_count = 4 (even -> Tick)
        assert_eq!(sim.model().bg_ticks, vec![4]);

        // Switching active screen notifies strategy and force-ticks newly active screen.
        sim.send(MultiMsg::Switch("beta"));
        assert_eq!(sim.model().active_ticks, vec![1, 2, 3, 4, 4]);
        let _ = TickDecision::Tick;
    }

    #[test]
    fn grapheme_pool_is_reused() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        // Capture multiple frames - pool should be reused
        for i in 0..10 {
            sim.model_mut().value = i;
            sim.capture_frame(80, 24);
        }

        assert_eq!(sim.frame_count(), 10);
    }

    // =========================================================================
    // LIFECYCLE CONTRACT TESTS (bd-1dg21)
    //
    // These tests capture the observable lifecycle contract for subscriptions,
    // commands, processes, and teardown ordering. The Asupersync migration
    // MUST preserve all behaviors documented here.
    // =========================================================================

    /// CONTRACT: Model::init() is called exactly once, before any update() calls.
    /// init() return value is executed as a command.
    #[test]
    fn contract_init_called_once_before_updates() {
        use std::sync::atomic::{AtomicUsize, Ordering as AO};

        struct InitTracker {
            init_count: Arc<AtomicUsize>,
            update_count: Arc<AtomicUsize>,
            init_saw_zero_updates: bool,
        }

        #[derive(Debug)]
        enum TrackerMsg {
            FromInit,
            Manual,
        }

        impl From<Event> for TrackerMsg {
            fn from(_: Event) -> Self {
                TrackerMsg::Manual
            }
        }

        impl Model for InitTracker {
            type Message = TrackerMsg;

            fn init(&mut self) -> Cmd<Self::Message> {
                self.init_count.fetch_add(1, AO::SeqCst);
                self.init_saw_zero_updates = self.update_count.load(AO::SeqCst) == 0;
                Cmd::msg(TrackerMsg::FromInit)
            }

            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                self.update_count.fetch_add(1, AO::SeqCst);
                Cmd::none()
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let init_count = Arc::new(AtomicUsize::new(0));
        let update_count = Arc::new(AtomicUsize::new(0));

        let mut sim = ProgramSimulator::new(InitTracker {
            init_count: init_count.clone(),
            update_count: update_count.clone(),
            init_saw_zero_updates: false,
        });

        sim.init();
        assert_eq!(init_count.load(AO::SeqCst), 1, "init called exactly once");
        assert!(
            sim.model().init_saw_zero_updates,
            "init must run before any update"
        );
        // init returned Cmd::msg(FromInit) which triggered one update
        assert_eq!(
            update_count.load(AO::SeqCst),
            1,
            "init's command should trigger update"
        );
    }

    /// CONTRACT: on_shutdown() is called during program shutdown, providing
    /// the model a chance to emit final commands.
    #[test]
    fn contract_on_shutdown_called_with_final_commands() {
        struct ShutdownTracker {
            shutdown_called: bool,
            final_log: Option<String>,
        }

        #[derive(Debug)]
        enum ShutMsg {
            Quit,
            LogFinal(String),
        }

        impl From<Event> for ShutMsg {
            fn from(_: Event) -> Self {
                ShutMsg::Quit
            }
        }

        impl Model for ShutdownTracker {
            type Message = ShutMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    ShutMsg::Quit => Cmd::quit(),
                    ShutMsg::LogFinal(s) => {
                        self.final_log = Some(s);
                        Cmd::none()
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}

            fn on_shutdown(&mut self) -> Cmd<Self::Message> {
                self.shutdown_called = true;
                Cmd::msg(ShutMsg::LogFinal("shutdown-complete".into()))
            }
        }

        let mut sim = ProgramSimulator::new(ShutdownTracker {
            shutdown_called: false,
            final_log: None,
        });
        sim.init();
        sim.send(ShutMsg::Quit);
        sim.shutdown();
        sim.shutdown();

        assert!(sim.model().shutdown_called, "on_shutdown must be called");
        assert!(sim.is_shutdown(), "shutdown state must be observable");
        assert_eq!(
            sim.model().final_log.as_deref(),
            Some("shutdown-complete"),
            "on_shutdown commands must be executed"
        );
    }

    /// CONTRACT: Cmd::Batch stops executing remaining commands after Cmd::Quit.
    #[test]
    fn contract_batch_stops_on_quit() {
        struct BatchQuitModel {
            steps: Vec<&'static str>,
        }

        #[derive(Debug)]
        enum BQMsg {
            Step(&'static str),
            TriggerBatchWithQuit,
        }

        impl From<Event> for BQMsg {
            fn from(_: Event) -> Self {
                BQMsg::Step("event")
            }
        }

        impl Model for BatchQuitModel {
            type Message = BQMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    BQMsg::Step(s) => {
                        self.steps.push(s);
                        Cmd::none()
                    }
                    BQMsg::TriggerBatchWithQuit => Cmd::batch(vec![
                        Cmd::msg(BQMsg::Step("before-quit")),
                        Cmd::quit(),
                        Cmd::msg(BQMsg::Step("after-quit")),
                    ]),
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(BatchQuitModel { steps: vec![] });
        sim.init();
        sim.send(BQMsg::TriggerBatchWithQuit);

        assert!(!sim.is_running(), "should be stopped");
        assert_eq!(
            sim.model().steps,
            vec!["before-quit"],
            "commands after Quit in a Batch must not execute"
        );
    }

    /// CONTRACT: Cmd::Sequence stops executing remaining commands after Cmd::Quit.
    #[test]
    fn contract_sequence_stops_on_quit() {
        struct SeqQuitModel {
            steps: Vec<&'static str>,
        }

        #[derive(Debug)]
        enum SQMsg {
            Step(&'static str),
            TriggerSeqWithQuit,
        }

        impl From<Event> for SQMsg {
            fn from(_: Event) -> Self {
                SQMsg::Step("event")
            }
        }

        impl Model for SeqQuitModel {
            type Message = SQMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    SQMsg::Step(s) => {
                        self.steps.push(s);
                        Cmd::none()
                    }
                    SQMsg::TriggerSeqWithQuit => Cmd::sequence(vec![
                        Cmd::msg(SQMsg::Step("before-quit")),
                        Cmd::quit(),
                        Cmd::msg(SQMsg::Step("after-quit")),
                    ]),
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(SeqQuitModel { steps: vec![] });
        sim.init();
        sim.send(SQMsg::TriggerSeqWithQuit);

        assert!(!sim.is_running(), "should be stopped");
        assert_eq!(
            sim.model().steps,
            vec!["before-quit"],
            "commands after Quit in a Sequence must not execute"
        );
    }

    /// CONTRACT: Cmd::Task results are routed back through Model::update().
    /// In simulator mode, tasks execute synchronously.
    #[test]
    fn contract_task_result_routes_through_update() {
        struct TaskModel {
            trace: Vec<String>,
        }

        #[derive(Debug)]
        enum TMsg {
            Spawn,
            TaskDone(i32),
        }

        impl From<Event> for TMsg {
            fn from(_: Event) -> Self {
                TMsg::Spawn
            }
        }

        impl Model for TaskModel {
            type Message = TMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    TMsg::Spawn => {
                        self.trace.push("spawn".into());
                        Cmd::task(|| TMsg::TaskDone(42))
                    }
                    TMsg::TaskDone(v) => {
                        self.trace.push(format!("done:{v}"));
                        Cmd::none()
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(TaskModel { trace: vec![] });
        sim.init();
        sim.send(TMsg::Spawn);

        assert_eq!(
            sim.model().trace,
            vec!["spawn", "done:42"],
            "task result must route through update()"
        );
    }

    /// CONTRACT: Cmd::Msg causes recursive dispatch through update().
    /// The message is processed immediately, not deferred.
    #[test]
    fn contract_cmd_msg_dispatches_recursively() {
        struct RecursiveModel {
            trace: Vec<i32>,
        }

        #[derive(Debug)]
        enum RMsg {
            Chain(i32),
        }

        impl From<Event> for RMsg {
            fn from(_: Event) -> Self {
                RMsg::Chain(0)
            }
        }

        impl Model for RecursiveModel {
            type Message = RMsg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    RMsg::Chain(n) => {
                        self.trace.push(n);
                        if n < 3 {
                            Cmd::msg(RMsg::Chain(n + 1))
                        } else {
                            Cmd::none()
                        }
                    }
                }
            }

            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(RecursiveModel { trace: vec![] });
        sim.init();
        sim.send(RMsg::Chain(0));

        assert_eq!(
            sim.model().trace,
            vec![0, 1, 2, 3],
            "Cmd::Msg must dispatch recursively through update()"
        );
    }

    /// CONTRACT: Cmd::batch with empty vec produces Cmd::None.
    /// Cmd::batch with single element unwraps to that element.
    #[test]
    fn contract_batch_normalization() {
        let empty: Cmd<CounterMsg> = Cmd::batch(vec![]);
        assert!(matches!(empty, Cmd::None), "empty batch must be Cmd::None");

        let single: Cmd<CounterMsg> = Cmd::batch(vec![Cmd::quit()]);
        assert!(
            matches!(single, Cmd::Quit),
            "single-element batch must unwrap"
        );

        let multi: Cmd<CounterMsg> = Cmd::batch(vec![Cmd::none(), Cmd::quit()]);
        assert!(
            matches!(multi, Cmd::Batch(_)),
            "multi-element batch stays Batch"
        );
    }

    /// CONTRACT: Cmd::sequence with empty vec produces Cmd::None.
    #[test]
    fn contract_sequence_normalization() {
        let empty: Cmd<CounterMsg> = Cmd::sequence(vec![]);
        assert!(
            matches!(empty, Cmd::None),
            "empty sequence must be Cmd::None"
        );
    }

    /// CONTRACT: After Cmd::Quit, no further messages are processed.
    /// This applies to both inject_events and send.
    #[test]
    fn contract_no_processing_after_quit() {
        let mut sim = ProgramSimulator::new(Counter {
            value: 0,
            initialized: false,
        });
        sim.init();

        sim.send(CounterMsg::Increment); // value = 1
        sim.send(CounterMsg::Quit);
        sim.send(CounterMsg::Increment); // should be ignored
        sim.send(CounterMsg::Increment); // should be ignored

        assert_eq!(sim.model().value, 1, "messages after Quit must be ignored");
        assert!(!sim.is_running());

        // Also via inject_events
        sim.inject_events(&[key_event('+'), key_event('+')]);
        assert_eq!(
            sim.model().value,
            1,
            "events after Quit must also be ignored"
        );
    }

    #[test]
    fn simulator_resize_reflows_view() {
        use ftui_render::cell::Cell;

        struct WidthEchoModel;
        impl Model for WidthEchoModel {
            type Message = Event;
            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }
            fn view(&self, frame: &mut Frame) {
                let label = format!("W={}xH={}", frame.width(), frame.height());
                for (i, ch) in label.chars().enumerate() {
                    if (i as u16) < frame.width() {
                        frame.buffer.set_raw(i as u16, 0, Cell::from_char(ch));
                    }
                }
            }
        }

        let mut sim = ProgramSimulator::new(WidthEchoModel);
        sim.init();
        let buf_before = sim.capture_frame(40, 10);
        let row_before: String = (0..9)
            .filter_map(|x| buf_before.get(x, 0)?.content.as_char())
            .collect();
        assert_eq!(row_before, "W=40xH=10");

        let buf_after = sim.capture_frame(120, 32);
        let row_after: String = (0..10)
            .filter_map(|x| buf_after.get(x, 0)?.content.as_char())
            .collect();
        assert_eq!(row_after, "W=120xH=32");
    }

    #[test]
    fn simulator_capture_frame_binds_link_registry() {
        use ftui_render::cell::{Cell, CellAttrs, StyleFlags};

        struct LinkModel;
        impl Model for LinkModel {
            type Message = Event;
            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                Cmd::none()
            }
            fn view(&self, frame: &mut Frame) {
                let id = frame.register_link("https://frankentui.dev");
                frame.buffer.set_raw(
                    0,
                    0,
                    Cell::from_char('L').with_attrs(CellAttrs::new(StyleFlags::empty(), id)),
                );
            }
        }

        let mut sim = ProgramSimulator::new(LinkModel);
        sim.init();
        let buf = sim.capture_frame(20, 5);
        let link_id = buf.get(0, 0).expect("cell (0,0)").attrs.link_id();
        assert_ne!(
            link_id, 0,
            "ProgramSimulator must attach LinkRegistry to Frame"
        );
        assert_eq!(sim.links().get(link_id), Some("https://frankentui.dev"));
    }

    #[test]
    fn repeated_same_tick_cmd_does_not_starve_simulator_tick() {
        struct RepeatTickModel {
            ticks: usize,
        }
        impl Model for RepeatTickModel {
            type Message = Event;
            fn init(&mut self) -> Cmd<Self::Message> {
                Cmd::tick(Duration::from_millis(100))
            }
            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                if matches!(msg, Event::Tick) {
                    self.ticks += 1;
                }
                Cmd::tick(Duration::from_millis(100))
            }
            fn view(&self, _frame: &mut Frame) {}
        }

        let mut sim = ProgramSimulator::new(RepeatTickModel { ticks: 0 });
        sim.init();
        sim.advance_time(Duration::from_millis(60));
        sim.inject_event(Event::Focus(true));
        sim.advance_time(Duration::from_millis(60));
        assert_eq!(
            sim.model().ticks,
            1,
            "repeating Cmd::tick with the same interval must not reset next_tick_at"
        );
    }

    #[test]
    fn simulator_tracks_locale_direction_and_accessibility_lifecycle() {
        use ftui_a11y::node::{A11yNodeInfo, A11yRole, A11yState};
        use ftui_core::geometry::Rect;
        use ftui_render::frame::TextDirection;

        struct A11yLocaleModel {
            directions: RefCell<Vec<TextDirection>>,
            callbacks: usize,
            frame_indices: Vec<u64>,
            label: &'static str,
            saw_callback_msg: bool,
        }

        #[derive(Debug)]
        enum Msg {
            Event,
            AckCallback,
            SetReducedMotion,
        }

        impl From<Event> for Msg {
            fn from(_event: Event) -> Self {
                Self::Event
            }
        }

        impl Model for A11yLocaleModel {
            type Message = Msg;

            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                match msg {
                    Msg::Event => Cmd::none(),
                    Msg::AckCallback => {
                        self.saw_callback_msg = true;
                        Cmd::none()
                    }
                    Msg::SetReducedMotion => Cmd::set_a11y_preferences(AccessibilityPreferences {
                        reduced_motion: true,
                        high_contrast: false,
                        forced_colors: false,
                    }),
                }
            }

            fn view(&self, frame: &mut Frame) {
                self.directions.borrow_mut().push(frame.text_direction);
                if frame.a11y_enabled() {
                    frame.push_a11y(
                        A11yNodeInfo::new(1, A11yRole::Button, Rect::new(0, 0, 10, 1))
                            .with_name(self.label)
                            .with_state(A11yState {
                                focused: true,
                                ..A11yState::default()
                            }),
                    );
                }
            }

            fn on_accessibility(&mut self, frame: AccessibilityFrame<'_>) -> Cmd<Self::Message> {
                self.callbacks += 1;
                self.frame_indices.push(frame.frame_idx);
                assert_eq!(frame.tree.focused_id(), Some(1));
                Cmd::msg(Msg::AckCallback)
            }
        }

        let mut sim = ProgramSimulator::new(A11yLocaleModel {
            directions: RefCell::new(Vec::new()),
            callbacks: 0,
            frame_indices: Vec::new(),
            label: "Save",
            saw_callback_msg: false,
        })
        .with_locale("ar")
        .with_accessibility(ScreenReaderPolicy::default());

        sim.init();
        let _ = sim.capture_frame(20, 5);
        assert_eq!(*sim.model().directions.borrow(), vec![TextDirection::Rtl]);
        assert_eq!(sim.model().callbacks, 1);
        assert!(sim.model().saw_callback_msg);
        assert_eq!(
            sim.accessibility_tree().and_then(A11yTree::focused_id),
            Some(1)
        );
        assert!(!sim.accessibility_announcements().is_empty());

        // Switching locale to English updates frame.text_direction to LTR.
        sim.set_locale("en");
        // Updating preferences via Cmd::SetA11yPreferences persists on the simulator.
        sim.send(Msg::SetReducedMotion);
        assert!(sim.a11y_preferences().reduced_motion);
        sim.model_mut().label = "Saved";
        sim.clear_frames();
        let _ = sim.capture_frame(20, 5);
        assert_eq!(
            *sim.model().directions.borrow(),
            vec![TextDirection::Rtl, TextDirection::Ltr]
        );
        assert_eq!(sim.model().callbacks, 2);
        assert_eq!(sim.model().frame_indices, vec![0, 1]);

        // After shutdown/cancel, capturing a frame must not invoke on_accessibility.
        sim.cancel();
        sim.model_mut().label = "AfterCancel";
        let _ = sim.capture_frame(20, 5);
        assert_eq!(sim.model().callbacks, 2);
    }

    #[test]
    fn simulator_delivers_deterministic_gestures_and_long_press_without_ticks() {
        use ftui_core::event::{Modifiers, MouseButton, MouseEvent, MouseEventKind};
        use ftui_core::gesture::GestureConfig;
        use ftui_core::semantic_event::SemanticEvent;

        struct GestureModel {
            gestures: Vec<SemanticEvent>,
            raw_count: usize,
        }

        impl Model for GestureModel {
            type Message = Event;

            fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
                self.raw_count += 1;
                Cmd::none()
            }

            fn view(&self, _frame: &mut Frame) {}

            fn on_gesture(&mut self, gesture: SemanticEvent) -> Cmd<Self::Message> {
                self.gestures.push(gesture);
                Cmd::none()
            }
        }

        let config = GestureConfig {
            multi_click_timeout: Duration::from_millis(300),
            long_press_threshold: Duration::from_millis(500),
            drag_threshold: 3,
            ..GestureConfig::default()
        };
        let mut sim = ProgramSimulator::new(GestureModel {
            gestures: Vec::new(),
            raw_count: 0,
        })
        .with_gestures(config);
        sim.init();

        // Click + DoubleClick within 300ms
        let down = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            x: 5,
            y: 5,
            modifiers: Modifiers::NONE,
            pixel: None,
        });
        let up = Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            x: 5,
            y: 5,
            modifiers: Modifiers::NONE,
            pixel: None,
        });
        sim.inject_event(down.clone());
        sim.advance_time(Duration::from_millis(50));
        sim.inject_event(up.clone());
        sim.advance_time(Duration::from_millis(100));
        sim.inject_event(down);
        sim.advance_time(Duration::from_millis(50));
        sim.inject_event(up);

        assert!(matches!(
            sim.model().gestures.as_slice(),
            [
                SemanticEvent::Click { .. },
                SemanticEvent::DoubleClick { .. }
            ]
        ));

        // Stationary hold triggers LongPress via advance_time with no tick rate configured.
        sim.inject_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            x: 12,
            y: 8,
            modifiers: Modifiers::NONE,
            pixel: None,
        }));
        sim.advance_time(Duration::from_millis(600));
        assert!(matches!(
            sim.model().gestures.last(),
            Some(SemanticEvent::LongPress { .. })
        ));

        // Disabling long press via Duration::MAX must not loop infinitely when advancing time.
        sim.set_gestures(Some(GestureConfig {
            long_press_threshold: Duration::MAX,
            ..GestureConfig::default()
        }));
        sim.inject_event(Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(MouseButton::Left),
            x: 1,
            y: 1,
            modifiers: Modifiers::NONE,
            pixel: None,
        }));
        sim.advance_time(Duration::MAX);
        assert_eq!(sim.now(), Duration::MAX);
    }
}
