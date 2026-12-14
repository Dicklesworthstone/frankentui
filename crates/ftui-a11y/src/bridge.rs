#![forbid(unsafe_code)]
#![allow(clippy::module_name_repetitions)]

//! Local Assistive-Technology (AT) host-adapter bridge (`ftui-a11y-bridge-v1`).
//!
//! # Supported Host Boundary
//!
//! A terminal application runs inside a PTY and does **not** own the terminal
//! emulator's native OS window or OS accessibility tree (AT-SPI2, UIA, or
//! NSAccessibility). This module defines the explicit local adapter boundary
//! between FrankenTUI's in-process [`A11yTree`] and an external host-owned
//! assistive-technology adapter (a terminal emulator plugin, desktop AT-SPI2 /
//! UIA / NSAccessibility helper daemon, or in-process host harness):
//!
//! - **Outbound (`Program` → AT adapter):** newline-delimited JSON (NDJSON)
//!   packets carrying `hello`, bounded `tree_snapshot`, incremental
//!   `tree_update`, `action_ack`, `action_error`, and `shutdown`.
//! - **Inbound (AT adapter → `Program`):** newline-delimited JSON requests for
//!   semantic actions (`focus`, `activate`, `set_value`, `set_selection`,
//!   `dismiss`, `increment`, `decrement`, `scroll_into_view`) and
//!   `request_snapshot`.
//! - **Channel isolation:** Accessibility labels, editable values, and live
//!   announcements travel strictly over this opt-in bridge channel — never into
//!   ordinary `TerminalWriter` logs or tracing spans.
//! - **Bounded backpressure & resilience:** Outbound and inbound queues have
//!   fixed caps, dropping stale polite updates before urgent assertive
//!   announcements and reporting `bridge_dropped_count`. A slow or disconnected
//!   AT client never blocks the TUI render loop, and a reconnecting client
//!   immediately receives `hello` plus a fresh `tree_snapshot`.
//! - **Disabled by default:** When no [`A11yBridgeConfig`] is attached to
//!   `ProgramConfig`, zero sockets are opened and zero threads spawn.

use std::collections::VecDeque;
use std::fmt::Write as _;
use std::io;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
#[cfg(unix)]
use std::time::Duration;

use crate::node::{A11yNodeInfo, A11yRole, A11yState, LiveRegion};
use crate::preferences::AccessibilityPreferences;
use crate::tree::{
    A11yTree, A11yTreeDiff, AnnouncementReason, ScreenReaderAnnouncement, ScreenReaderPolicy,
};

/// Wire schema version for the local assistive-technology host-adapter bridge.
pub const A11Y_BRIDGE_SCHEMA_VERSION: &str = "ftui-a11y-bridge-v1";

/// Default maximum outbound queued packets before backpressure eviction starts.
pub const DEFAULT_MAX_OUTBOUND_QUEUE: usize = 32;
/// Default maximum inbound queued requests before rejecting new actions.
pub const DEFAULT_MAX_INBOUND_QUEUE: usize = 64;
/// Default maximum inbound NDJSON line size in bytes.
pub const DEFAULT_MAX_LINE_BYTES: usize = 16 * 1024;
/// Default maximum Unicode scalar values allowed in an inbound `set_value` string.
pub const DEFAULT_MAX_ACTION_TEXT_CHARS: usize = 4096;

/// Bounded capacity and payload limits for an [`A11yBridgeHost`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct A11yBridgeLimits {
    /// Maximum outbound NDJSON packets buffered for the active AT client.
    pub max_outbound_queue: usize,
    /// Maximum inbound parsed requests buffered waiting for the runtime loop.
    pub max_inbound_queue: usize,
    /// Maximum byte length of a single inbound NDJSON line.
    pub max_line_bytes: usize,
    /// Maximum Unicode scalar values accepted in `A11yAction::SetValue`.
    pub max_action_text_chars: usize,
}

impl Default for A11yBridgeLimits {
    fn default() -> Self {
        Self {
            max_outbound_queue: DEFAULT_MAX_OUTBOUND_QUEUE,
            max_inbound_queue: DEFAULT_MAX_INBOUND_QUEUE,
            max_line_bytes: DEFAULT_MAX_LINE_BYTES,
            max_action_text_chars: DEFAULT_MAX_ACTION_TEXT_CHARS,
        }
    }
}

impl A11yBridgeLimits {
    /// Normalize zero/tiny fields to safe positive floors.
    #[must_use]
    pub fn normalized(self) -> Self {
        Self {
            max_outbound_queue: self.max_outbound_queue.max(2),
            max_inbound_queue: self.max_inbound_queue.max(1),
            max_line_bytes: self.max_line_bytes.max(256),
            max_action_text_chars: self.max_action_text_chars.max(1),
        }
    }
}

/// Semantic assistive-technology action targeting a node in [`A11yTree`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A11yAction {
    /// Move keyboard focus to the target node.
    Focus,
    /// Activate / press / submit / select the target control.
    Activate,
    /// Replace editable text content on a `TextInput` target.
    SetValue {
        /// New editable text content (bounded by `max_action_text_chars`).
        value: String,
    },
    /// Set character selection range (anchor and active caret offsets in chars).
    SetSelection {
        /// Selection start/anchor character index.
        anchor: usize,
        /// Selection end/caret character index.
        focus: usize,
    },
    /// Dismiss a modal, dialog, popover, or command palette and restore focus.
    Dismiss,
    /// Increment a numeric control (`Slider`, `ScrollBar`).
    Increment,
    /// Decrement a numeric control (`Slider`, `ScrollBar`).
    Decrement,
    /// Scroll the target node into the visible viewport.
    ScrollIntoView,
}

impl A11yAction {
    /// Privacy-safe wire/telemetry name for this action (never includes text values).
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Focus => "focus",
            Self::Activate => "activate",
            Self::SetValue { .. } => "set_value",
            Self::SetSelection { .. } => "set_selection",
            Self::Dismiss => "dismiss",
            Self::Increment => "increment",
            Self::Decrement => "decrement",
            Self::ScrollIntoView => "scroll_into_view",
        }
    }
}

/// Inbound action request delivered to `Model::on_accessibility_action`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yActionRequest {
    /// Caller-assigned correlation ID echoed in `action_ack` / `action_error`.
    pub request_id: u64,
    /// Target [`A11yNodeInfo::id`] in the active [`A11yTree`].
    pub target_id: u64,
    /// Semantic action requested by the assistive technology host.
    pub action: A11yAction,
}

/// Inbound bridge message decoded from an AT host adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A11yInboundMessage {
    /// Dispatch a semantic action to the application model.
    Action(A11yActionRequest),
    /// Request an immediate full `tree_snapshot` of the current accessibility tree.
    RequestSnapshot {
        /// Optional correlation ID.
        request_id: Option<u64>,
    },
}

/// Machine-readable error code returned in `action_error` packets.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum A11yBridgeErrorCode {
    /// Line was not valid JSON or failed object framing.
    MalformedJson,
    /// `schema_version` was missing or unsupported.
    UnsupportedSchema,
    /// `kind` was missing or unrecognized.
    UnknownKind,
    /// `action` was missing or unrecognized.
    UnknownAction,
    /// A required field was missing, had the wrong type, or was out of range.
    InvalidField,
    /// Line or text value exceeded configured bridge limits.
    PayloadTooLarge,
    /// `target_id` does not exist in the current accessibility tree.
    UnknownTarget,
    /// Target node is marked `disabled`.
    TargetDisabled,
    /// Model rejected the action as unsupported for the target node.
    ActionUnsupported,
    /// Inbound request queue was full (backpressure).
    QueueFull,
}

impl A11yBridgeErrorCode {
    /// Wire identifier for this error code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MalformedJson => "malformed_json",
            Self::UnsupportedSchema => "unsupported_schema",
            Self::UnknownKind => "unknown_kind",
            Self::UnknownAction => "unknown_action",
            Self::InvalidField => "invalid_field",
            Self::PayloadTooLarge => "payload_too_large",
            Self::UnknownTarget => "unknown_target",
            Self::TargetDisabled => "target_disabled",
            Self::ActionUnsupported => "action_unsupported",
            Self::QueueFull => "queue_full",
        }
    }
}

/// Result returned by `Model::on_accessibility_action`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum A11yActionOutcome {
    /// The model applied the action; the runtime will mark the frame dirty.
    Applied,
    /// The model recognized no handler for this target/action.
    Ignored,
    /// The model explicitly rejected the action with a bounded error reason.
    Rejected {
        /// Machine-readable rejection code.
        code: A11yBridgeErrorCode,
        /// Bounded, privacy-safe human-readable diagnostic (never echo secrets).
        message: String,
    },
}

/// Structured parse/validation error for a malformed inbound NDJSON line.
///
/// Diagnostic messages are intentionally static/bounded and never echo raw
/// malformed input back over the wire or into tracing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct A11yBridgeParseError {
    /// Correlation ID if it could be safely decoded before rejection.
    pub request_id: Option<u64>,
    /// Machine-readable error code.
    pub code: A11yBridgeErrorCode,
    /// Bounded privacy-safe explanation.
    pub message: &'static str,
}

/// Runtime telemetry counters for an active [`A11yBridgeHost`] (metadata only).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct A11yBridgeStats {
    /// Total AT host clients accepted over the lifetime of this bridge.
    pub clients_connected: u64,
    /// Total AT host client disconnects observed.
    pub clients_disconnected: u64,
    /// Total `tree_snapshot` / `tree_update` packets submitted by the runtime.
    pub frames_published: u64,
    /// Total outbound packets evicted under backpressure.
    pub outbound_dropped: u64,
    /// Total valid inbound actions admitted.
    pub inbound_actions: u64,
    /// Total malformed/overflowed inbound requests rejected.
    pub inbound_rejected: u64,
    /// Whether an AT client is currently attached.
    pub active_client: bool,
}

/// Transport endpoint for [`A11yBridgeConfig`].
#[derive(Debug, Clone)]
pub enum A11yBridgeEndpoint {
    /// Cross-platform in-process bidirectional channel (Linux, macOS, Windows, WASM).
    InProcess(A11yBridgeChannel),
    /// Local Unix domain socket (`0o600` owner-only permissions).
    #[cfg(unix)]
    UnixSocket(PathBuf),
}

/// Configuration for attaching a local AT host-adapter bridge to `Program`.
#[derive(Debug, Clone)]
pub struct A11yBridgeConfig {
    /// Application identifier advertised in `hello` packets.
    pub app_name: String,
    /// Queue and line-size bounds.
    pub limits: A11yBridgeLimits,
    /// Transport endpoint.
    pub endpoint: A11yBridgeEndpoint,
}

impl A11yBridgeConfig {
    /// Create a bridge configuration over an in-process bidirectional channel.
    #[must_use]
    pub fn in_process(app_name: impl Into<String>, channel: A11yBridgeChannel) -> Self {
        let limits = channel.limits();
        Self {
            app_name: app_name.into(),
            limits,
            endpoint: A11yBridgeEndpoint::InProcess(channel),
        }
    }

    /// Create a bridge configuration listening on a local Unix domain socket.
    #[cfg(unix)]
    #[must_use]
    pub fn unix_socket(app_name: impl Into<String>, socket_path: impl Into<PathBuf>) -> Self {
        Self {
            app_name: app_name.into(),
            limits: A11yBridgeLimits::default(),
            endpoint: A11yBridgeEndpoint::UnixSocket(socket_path.into()),
        }
    }

    /// Override queue and line-size bounds.
    #[must_use]
    pub fn with_limits(mut self, limits: A11yBridgeLimits) -> Self {
        self.limits = limits.normalized();
        self
    }
}

// ── Bounded priority-preserving outbound queue ─────────────────────────

#[derive(Debug, Clone)]
struct OutboundPacket {
    line: String,
    urgent: bool,
}

#[derive(Debug)]
struct BoundedOutboundQueue {
    cap: usize,
    items: VecDeque<OutboundPacket>,
    dropped: u64,
}

impl BoundedOutboundQueue {
    fn new(cap: usize) -> Self {
        let cap = cap.max(1);
        Self {
            cap,
            items: VecDeque::with_capacity(cap),
            dropped: 0,
        }
    }

    fn push(&mut self, line: String, urgent: bool) -> bool {
        let mut evicted = false;
        while self.items.len() >= self.cap {
            if let Some(pos) = self.items.iter().position(|pkt| !pkt.urgent) {
                self.items.remove(pos);
            } else {
                self.items.pop_front();
            }
            self.dropped = self.dropped.saturating_add(1);
            evicted = true;
        }
        self.items.push_back(OutboundPacket { line, urgent });
        evicted
    }

    fn pop(&mut self) -> Option<String> {
        self.items.pop_front().map(|pkt| pkt.line)
    }

    fn clear(&mut self) {
        self.items.clear();
    }
}

// ── Shared channel state (used by InProcess & UnixSocket bridge host) ──

#[derive(Debug)]
struct SharedBridgeInner {
    limits: A11yBridgeLimits,
    app_name: String,
    active_client: bool,
    closed: bool,
    latest_snapshot: Option<String>,
    outbound: BoundedOutboundQueue,
    inbound: VecDeque<A11yInboundMessage>,
    stats: A11yBridgeStats,
}

impl SharedBridgeInner {
    fn new(limits: A11yBridgeLimits) -> Self {
        let limits = limits.normalized();
        Self {
            limits,
            app_name: "frankentui".to_owned(),
            active_client: false,
            closed: false,
            latest_snapshot: None,
            outbound: BoundedOutboundQueue::new(limits.max_outbound_queue),
            inbound: VecDeque::with_capacity(limits.max_inbound_queue),
            stats: A11yBridgeStats::default(),
        }
    }

    fn attach_client(&mut self) {
        if self.active_client {
            self.stats.clients_disconnected = self.stats.clients_disconnected.saturating_add(1);
        }
        self.active_client = true;
        self.stats.active_client = true;
        self.stats.clients_connected = self.stats.clients_connected.saturating_add(1);
        // Fresh client starts cleanly with hello + latest full snapshot.
        self.outbound.clear();
        let hello = encode_hello(&self.app_name, std::process::id(), &self.limits);
        self.outbound.push(hello, true);
        if let Some(snapshot) = self.latest_snapshot.clone() {
            self.outbound.push(snapshot, true);
        }
    }

    fn detach_client(&mut self) {
        if self.active_client {
            self.active_client = false;
            self.stats.active_client = false;
            self.stats.clients_disconnected = self.stats.clients_disconnected.saturating_add(1);
            self.outbound.clear();
        }
    }

    fn push_outbound(&mut self, line: String, urgent: bool) {
        if !self.active_client {
            return;
        }
        if self.outbound.push(line, urgent) {
            self.stats.outbound_dropped = self.outbound.dropped;
        }
    }

    fn admit_raw_line(&mut self, raw_line: &str) {
        let trimmed = raw_line.trim_end_matches(['\r', '\n']);
        match parse_inbound_line(trimmed, &self.limits) {
            Ok(msg) => {
                if self.inbound.len() >= self.limits.max_inbound_queue {
                    self.stats.inbound_rejected = self.stats.inbound_rejected.saturating_add(1);
                    let req_id = match &msg {
                        A11yInboundMessage::Action(req) => Some(req.request_id),
                        A11yInboundMessage::RequestSnapshot { request_id } => *request_id,
                    };
                    let err_line = encode_action_error(
                        req_id,
                        A11yBridgeErrorCode::QueueFull,
                        "inbound accessibility action queue full",
                    );
                    self.push_outbound(err_line, true);
                } else {
                    if matches!(msg, A11yInboundMessage::Action(_)) {
                        self.stats.inbound_actions = self.stats.inbound_actions.saturating_add(1);
                    }
                    self.inbound.push_back(msg);
                }
            }
            Err(err) => {
                self.stats.inbound_rejected = self.stats.inbound_rejected.saturating_add(1);
                let err_line = encode_action_error(err.request_id, err.code, err.message);
                self.push_outbound(err_line, true);
            }
        }
    }
}

#[derive(Debug)]
struct SharedBridgeState {
    inner: Mutex<SharedBridgeInner>,
    outbound_cv: Condvar,
}

impl SharedBridgeState {
    fn new(limits: A11yBridgeLimits) -> Self {
        Self {
            inner: Mutex::new(SharedBridgeInner::new(limits)),
            outbound_cv: Condvar::new(),
        }
    }
}

/// Host-side half of an in-process [`A11yBridgeEndpoint::InProcess`] channel.
#[derive(Debug, Clone)]
pub struct A11yBridgeChannel {
    state: Arc<SharedBridgeState>,
}

impl A11yBridgeChannel {
    /// Create a connected `(host_channel, client_handle)` pair with the given
    /// queue and payload limits.
    #[must_use]
    pub fn pair(limits: A11yBridgeLimits) -> (Self, A11yBridgeClientHandle) {
        let state = Arc::new(SharedBridgeState::new(limits));
        (
            Self {
                state: Arc::clone(&state),
            },
            A11yBridgeClientHandle { state },
        )
    }

    /// Configured bridge limits.
    #[must_use]
    pub fn limits(&self) -> A11yBridgeLimits {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .limits
    }
}

/// Client-side handle for an in-process assistive-technology host adapter.
///
/// Exercises the exact same wire framing, strict inbound validation, bounded
/// backpressure, and disconnect/reconnect resync semantics as the Unix socket
/// transport, while working deterministically on all targets (including Windows
/// and WASM).
#[derive(Debug, Clone)]
pub struct A11yBridgeClientHandle {
    state: Arc<SharedBridgeState>,
}

impl A11yBridgeClientHandle {
    /// Attach (or reconnect) this client to the bridge, triggering an immediate
    /// `hello` + fresh `tree_snapshot` if the host has already rendered a frame.
    pub fn connect(&self) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        guard.attach_client();
        self.state.outbound_cv.notify_all();
    }

    /// Simulate client disconnect; the TUI keeps running uninterrupted until a
    /// client reconnects via [`Self::connect`].
    pub fn disconnect(&self) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.detach_client();
        self.state.outbound_cv.notify_all();
    }

    /// Send a raw NDJSON line from the AT client to the runtime (validated by
    /// the same bounded parser as the Unix socket transport).
    pub fn send_raw_line(&self, line: &str) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !guard.active_client || guard.closed {
            return;
        }
        guard.admit_raw_line(line);
        self.state.outbound_cv.notify_all();
    }

    /// Pop the next outbound NDJSON packet if one is queued.
    #[must_use]
    pub fn try_recv_line(&self) -> Option<String> {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.outbound.pop()
    }

    /// Drain all currently queued outbound NDJSON packets.
    #[must_use]
    pub fn drain_lines(&self) -> Vec<String> {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while let Some(line) = guard.outbound.pop() {
            out.push(line);
        }
        out
    }

    /// Snapshot current bridge statistics (metadata only).
    #[must_use]
    pub fn stats(&self) -> A11yBridgeStats {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats
            .clone()
    }
}

/// Active runtime-side AT host-adapter bridge owned by `Program`.
pub struct A11yBridgeHost {
    state: Arc<SharedBridgeState>,
    stop: Arc<AtomicBool>,
    #[cfg(unix)]
    worker: Option<std::thread::JoinHandle<()>>,
}

impl std::fmt::Debug for A11yBridgeHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("A11yBridgeHost")
            .field("stats", &self.stats())
            .finish()
    }
}

impl A11yBridgeHost {
    /// Start an assistive-technology bridge host from `config`.
    pub fn start(config: A11yBridgeConfig) -> io::Result<Self> {
        let limits = config.limits.normalized();
        let stop = Arc::new(AtomicBool::new(false));
        match config.endpoint {
            A11yBridgeEndpoint::InProcess(channel) => {
                {
                    let mut guard = channel
                        .state
                        .inner
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    guard.limits = limits;
                    guard.outbound.cap = limits.max_outbound_queue;
                    guard.app_name = config.app_name;
                    guard.closed = false;
                    // Auto-attach the initial in-process client if not already connected.
                    if !guard.active_client {
                        guard.attach_client();
                    }
                }
                channel.state.outbound_cv.notify_all();
                Ok(Self {
                    state: channel.state,
                    stop,
                    #[cfg(unix)]
                    worker: None,
                })
            }
            #[cfg(unix)]
            A11yBridgeEndpoint::UnixSocket(socket_path) => {
                use std::os::unix::fs::PermissionsExt;
                use std::os::unix::net::UnixListener;

                let listener = UnixListener::bind(&socket_path)?;
                let perms = std::fs::Permissions::from_mode(0o600);
                std::fs::set_permissions(&socket_path, perms)?;
                listener.set_nonblocking(true)?;

                let state = Arc::new(SharedBridgeState::new(limits));
                {
                    let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.app_name = config.app_name;
                }
                let worker_state = Arc::clone(&state);
                let worker_stop = Arc::clone(&stop);
                let handle = std::thread::Builder::new()
                    .name("ftui-a11y-bridge".to_owned())
                    .spawn(move || {
                        run_unix_bridge_worker(listener, worker_state, worker_stop);
                    })?;

                Ok(Self {
                    state,
                    stop,
                    worker: Some(handle),
                })
            }
        }
    }

    /// Publish an updated accessibility frame over the bridge without touching
    /// terminal logs or ordinary tracing.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_frame(
        &mut self,
        frame_idx: u64,
        tree: &A11yTree,
        order: &[u64],
        diff: Option<&A11yTreeDiff>,
        policy: ScreenReaderPolicy,
        announcements: &[ScreenReaderAnnouncement],
        policy_dropped: usize,
        preferences: AccessibilityPreferences,
    ) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        let bridge_dropped = guard.outbound.dropped;
        let snapshot_line = encode_tree_packet(
            "tree_snapshot",
            frame_idx,
            tree,
            order,
            None,
            policy,
            announcements,
            policy_dropped,
            bridge_dropped,
            preferences,
        );
        let is_first = guard.latest_snapshot.is_none();
        guard.latest_snapshot = Some(snapshot_line.clone());
        guard.stats.frames_published = guard.stats.frames_published.saturating_add(1);

        let has_assertive = announcements
            .iter()
            .any(|a| a.urgency == LiveRegion::Assertive);
        if guard.active_client {
            if is_first || diff.is_none() {
                guard.push_outbound(snapshot_line, has_assertive);
            } else {
                let update_line = encode_tree_packet(
                    "tree_update",
                    frame_idx,
                    tree,
                    order,
                    diff,
                    policy,
                    announcements,
                    policy_dropped,
                    bridge_dropped,
                    preferences,
                );
                guard.push_outbound(update_line, has_assertive);
            }
            self.state.outbound_cv.notify_all();
        }
    }

    /// Re-send the latest cached `tree_snapshot` (e.g. for `request_snapshot`).
    pub fn send_current_snapshot(&mut self) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        if let Some(snapshot) = guard.latest_snapshot.clone() {
            guard.push_outbound(snapshot, true);
            self.state.outbound_cv.notify_all();
        }
    }

    /// Send an `action_ack` packet back to the active AT client.
    pub fn send_action_ack(&mut self, request_id: u64, target_id: u64, applied: bool) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        let line = encode_action_ack(request_id, target_id, applied);
        guard.push_outbound(line, true);
        self.state.outbound_cv.notify_all();
    }

    /// Send an `action_error` packet back to the active AT client.
    pub fn send_action_error(
        &mut self,
        request_id: Option<u64>,
        code: A11yBridgeErrorCode,
        message: &str,
    ) {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.closed {
            return;
        }
        let line = encode_action_error(request_id, code, message);
        guard.push_outbound(line, true);
        self.state.outbound_cv.notify_all();
    }

    /// Whether inbound AT requests are waiting to be processed by `Program`.
    #[must_use]
    pub fn has_pending_inbound(&self) -> bool {
        !self
            .state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .inbound
            .is_empty()
    }

    /// Drain up to `max_items` validated inbound requests for `Program`.
    pub fn drain_inbound(&mut self, max_items: usize) -> Vec<A11yInboundMessage> {
        let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        let count = guard.inbound.len().min(max_items);
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            if let Some(msg) = guard.inbound.pop_front() {
                out.push(msg);
            }
        }
        out
    }

    /// Snapshot current bridge statistics (metadata only).
    #[must_use]
    pub fn stats(&self) -> A11yBridgeStats {
        self.state
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .stats
            .clone()
    }

    /// Gracefully shut down the bridge, sending a final `shutdown` packet and
    /// joining the background Unix socket worker thread (if running).
    pub fn shutdown(&mut self) {
        {
            let mut guard = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
            if guard.closed {
                return;
            }
            guard.push_outbound(encode_shutdown(), true);
            guard.closed = true;
            self.state.outbound_cv.notify_all();
        }
        self.stop.store(true, Ordering::Release);
        #[cfg(unix)]
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for A11yBridgeHost {
    fn drop(&mut self) {
        self.shutdown();
    }
}

// ── Unix Domain Socket transport worker & client ───────────────────────

#[cfg(unix)]
fn run_unix_bridge_worker(
    listener: std::os::unix::net::UnixListener,
    state: Arc<SharedBridgeState>,
    stop: Arc<AtomicBool>,
) {
    use std::io::Write;
    use std::os::unix::net::UnixStream;

    let mut active_stream: Option<UnixStream> = None;
    let mut read_buf: Vec<u8> = Vec::with_capacity(1024);
    let mut discarding_oversized = false;

    loop {
        let stopping = stop.load(Ordering::Acquire);

        // 1. Accept a pending client if no client is active (or replace a closed one).
        if !stopping && active_stream.is_none() {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let _ = stream.set_nonblocking(true);
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(50)));
                    read_buf.clear();
                    discarding_oversized = false;
                    {
                        let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.attach_client();
                    }
                    active_stream = Some(stream);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {}
            }
        }

        // 2. Service active client: flush outbound packets & read bounded inbound lines.
        let mut disconnect = false;
        if let Some(stream) = active_stream.as_mut() {
            // 2a. Drain queued outbound lines with non-blocking write + bounded retry.
            loop {
                let next_line = {
                    let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                    guard.outbound.pop()
                };
                let Some(line) = next_line else {
                    break;
                };
                let mut payload = line.into_bytes();
                payload.push(b'\n');
                if write_all_bounded(stream, &payload, Duration::from_millis(50)).is_err() {
                    disconnect = true;
                    break;
                }
            }

            // 2b. Read available inbound bytes up to max_line_bytes without unbounded growth.
            if !disconnect && !stopping {
                let max_line_bytes = state
                    .inner
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .limits
                    .max_line_bytes;
                let mut chunk = [0u8; 4096];
                loop {
                    match io::Read::read(stream, &mut chunk) {
                        Ok(0) => {
                            disconnect = true;
                            break;
                        }
                        Ok(n) => {
                            for &b in &chunk[..n] {
                                if discarding_oversized {
                                    if b == b'\n' {
                                        discarding_oversized = false;
                                        read_buf.clear();
                                    }
                                    continue;
                                }
                                if b == b'\n' {
                                    let line_str = String::from_utf8(std::mem::take(&mut read_buf));
                                    let mut guard =
                                        state.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    match line_str {
                                        Ok(s) => guard.admit_raw_line(&s),
                                        Err(_) => {
                                            guard.stats.inbound_rejected =
                                                guard.stats.inbound_rejected.saturating_add(1);
                                            let err_line = encode_action_error(
                                                None,
                                                A11yBridgeErrorCode::MalformedJson,
                                                "inbound line is not valid UTF-8",
                                            );
                                            guard.push_outbound(err_line, true);
                                        }
                                    }
                                } else if read_buf.len() >= max_line_bytes {
                                    discarding_oversized = true;
                                    read_buf.clear();
                                    let mut guard =
                                        state.inner.lock().unwrap_or_else(|e| e.into_inner());
                                    guard.stats.inbound_rejected =
                                        guard.stats.inbound_rejected.saturating_add(1);
                                    let err_line = encode_action_error(
                                        None,
                                        A11yBridgeErrorCode::PayloadTooLarge,
                                        "inbound line exceeded max_line_bytes",
                                    );
                                    guard.push_outbound(err_line, true);
                                } else {
                                    read_buf.push(b);
                                }
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            disconnect = true;
                            break;
                        }
                    }
                }
            }

            // Flush any immediate ack/error packets generated while reading.
            if !disconnect {
                loop {
                    let next_line = {
                        let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                        guard.outbound.pop()
                    };
                    let Some(line) = next_line else {
                        break;
                    };
                    let mut payload = line.into_bytes();
                    payload.push(b'\n');
                    if write_all_bounded(stream, &payload, Duration::from_millis(50)).is_err() {
                        disconnect = true;
                        break;
                    }
                }
                let _ = stream.flush();
            }
        }

        if disconnect {
            active_stream = None;
            read_buf.clear();
            discarding_oversized = false;
            let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
            guard.detach_client();
        }

        if stopping {
            break;
        }

        let guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if guard.outbound.items.is_empty() && !guard.closed {
            let _ = state
                .outbound_cv
                .wait_timeout(guard, Duration::from_millis(5));
        }
    }
}

#[cfg(unix)]
fn write_all_bounded(
    stream: &mut std::os::unix::net::UnixStream,
    mut buf: &[u8],
    timeout: Duration,
) -> io::Result<()> {
    use std::io::Write;
    let deadline = std::time::Instant::now() + timeout;
    while !buf.is_empty() {
        match stream.write(buf) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "a11y bridge client closed write pipe",
                ));
            }
            Ok(n) => buf = &buf[n..],
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "a11y bridge client write stalled",
                    ));
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(err) => return Err(err),
        }
    }
    Ok(())
}

/// Convenience local Unix domain socket client for assistive-technology
/// host adapters connecting to an [`A11yBridgeEndpoint::UnixSocket`].
#[cfg(unix)]
pub struct UnixA11yBridgeClient {
    reader: io::BufReader<std::os::unix::net::UnixStream>,
    writer: std::os::unix::net::UnixStream,
}

#[cfg(unix)]
impl UnixA11yBridgeClient {
    /// Connect to a running FrankenTUI local AT bridge Unix socket.
    pub fn connect(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        let stream = std::os::unix::net::UnixStream::connect(path)?;
        stream.set_read_timeout(Some(Duration::from_secs(5)))?;
        stream.set_write_timeout(Some(Duration::from_secs(5)))?;
        let writer = stream.try_clone()?;
        Ok(Self {
            reader: io::BufReader::new(stream),
            writer,
        })
    }

    /// Configure the client read timeout.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Send a raw NDJSON line to the bridge host (appending `\n` if absent).
    pub fn send_raw_line(&mut self, line: &str) -> io::Result<()> {
        use std::io::Write;
        self.writer.write_all(line.as_bytes())?;
        if !line.ends_with('\n') {
            self.writer.write_all(b"\n")?;
        }
        self.writer.flush()
    }

    /// Read the next outbound NDJSON line (trimmed of trailing newline).
    pub fn read_line(&mut self) -> io::Result<Option<String>> {
        use std::io::BufRead;
        let mut line = String::new();
        let n = self.reader.read_line(&mut line)?;
        if n == 0 {
            return Ok(None);
        }
        while line.ends_with(['\n', '\r']) {
            line.pop();
        }
        Ok(Some(line))
    }
}

// ── Zero-dependency RFC 8259 JSON encoding ─────────────────────────────

fn push_json_str(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn push_bounded_opt_str(out: &mut String, opt: Option<&str>, max_chars: usize) {
    match opt {
        Some(s) => {
            if s.chars().count() <= max_chars {
                push_json_str(out, s);
            } else {
                let truncated: String = s.chars().take(max_chars).collect();
                push_json_str(out, &truncated);
            }
        }
        None => out.push_str("null"),
    }
}

fn push_opt_id(out: &mut String, id: Option<u64>) {
    match id {
        Some(id) => {
            let _ = write!(out, "\"{id}\"");
        }
        None => out.push_str("null"),
    }
}

fn announcement_reason_str(reason: AnnouncementReason) -> &'static str {
    match reason {
        AnnouncementReason::FocusChanged => "focus_changed",
        AnnouncementReason::FocusedStateChanged => "focused_state_changed",
        AnnouncementReason::LiveRegionAdded => "live_region_added",
        AnnouncementReason::LiveContentChanged => "live_content_changed",
        AnnouncementReason::LiveRegionChanged => "live_region_changed",
    }
}

/// Encode the bridge `hello` handshake packet.
#[must_use]
pub fn encode_hello(app_name: &str, pid: u32, limits: &A11yBridgeLimits) -> String {
    let mut out = String::with_capacity(256);
    out.push_str(r#"{"schema_version":"#);
    push_json_str(&mut out, A11Y_BRIDGE_SCHEMA_VERSION);
    out.push_str(r#","kind":"hello","app_name":"#);
    push_json_str(&mut out, app_name);
    let _ = write!(
        out,
        r#","pid":{pid},"max_line_bytes":{},"max_action_text_chars":{},"capabilities":["focus","activate","set_value","set_selection","dismiss","increment","decrement","scroll_into_view","request_snapshot"]}}"#,
        limits.max_line_bytes, limits.max_action_text_chars
    );
    out
}

fn push_node_json(out: &mut String, node: &A11yNodeInfo, max_text_chars: usize) {
    let _ = write!(
        out,
        r#"{{"id":"{}","role":"{}","name":"#,
        node.id, node.role
    );
    push_bounded_opt_str(out, node.name.as_deref(), max_text_chars);
    out.push_str(r#","description":"#);
    push_bounded_opt_str(out, node.description.as_deref(), max_text_chars);
    out.push_str(r#","shortcut":"#);
    push_bounded_opt_str(out, node.shortcut.as_deref(), max_text_chars);
    let _ = write!(
        out,
        r#","bounds":[{},{},{},{}],"parent_id":"#,
        node.bounds.x, node.bounds.y, node.bounds.width, node.bounds.height
    );
    push_opt_id(out, node.parent);
    out.push_str(r#","children":["#);
    for (idx, child_id) in node.children.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        let _ = write!(out, "\"{child_id}\"");
    }
    out.push_str(r#"],"live_region":"#);
    match node.live_region {
        Some(lr) => push_json_str(out, &lr.to_string()),
        None => out.push_str("null"),
    }
    out.push_str(r#","state":"#);
    push_state_json(out, &node.state, max_text_chars);
    out.push('}');
}

fn push_state_json(out: &mut String, state: &A11yState, max_text_chars: usize) {
    let _ = write!(
        out,
        r#"{{"focused":{},"disabled":{},"selected":{},"readonly":{},"required":{},"busy":{}"#,
        state.focused, state.disabled, state.selected, state.readonly, state.required, state.busy
    );
    if let Some(checked) = state.checked {
        let _ = write!(out, r#","checked":{checked}"#);
    }
    if let Some(expanded) = state.expanded {
        let _ = write!(out, r#","expanded":{expanded}"#);
    }
    if let Some(v) = state.value_now
        && v.is_finite()
    {
        let _ = write!(out, r#","value_now":{v}"#);
    }
    if let Some(v) = state.value_min
        && v.is_finite()
    {
        let _ = write!(out, r#","value_min":{v}"#);
    }
    if let Some(v) = state.value_max
        && v.is_finite()
    {
        let _ = write!(out, r#","value_max":{v}"#);
    }
    if state.value_text.is_some() {
        out.push_str(r#","value_text":"#);
        push_bounded_opt_str(out, state.value_text.as_deref(), max_text_chars);
    }
    out.push('}');
}

/// Encode a `tree_snapshot` or `tree_update` packet with policy-bounded nodes,
/// mirror lines, live announcements, preferences, and drop counters.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn encode_tree_packet(
    kind: &str,
    frame_idx: u64,
    tree: &A11yTree,
    order: &[u64],
    diff: Option<&A11yTreeDiff>,
    policy: ScreenReaderPolicy,
    announcements: &[ScreenReaderAnnouncement],
    policy_dropped: usize,
    bridge_dropped: u64,
    preferences: AccessibilityPreferences,
) -> String {
    let mirror = tree.screen_reader_mirror(policy);
    let mut out = String::with_capacity(512);
    out.push_str(r#"{"schema_version":"#);
    push_json_str(&mut out, A11Y_BRIDGE_SCHEMA_VERSION);
    out.push_str(r#","kind":"#);
    push_json_str(&mut out, kind);
    let _ = write!(out, r#","frame_idx":"{frame_idx}","root_id":"#);
    push_opt_id(&mut out, tree.root_id());
    out.push_str(r#","focus_id":"#);
    push_opt_id(&mut out, tree.focused_id());
    out.push_str(r#","nodes":["#);

    let mut emitted = 0usize;
    let mut omitted = 0usize;
    let mut seen = ahash::AHashSet::new();
    for &id in order {
        if !seen.insert(id) {
            continue;
        }
        let Some(node) = tree.node(id) else {
            continue;
        };
        if node.role == A11yRole::Presentation {
            continue;
        }
        if emitted < policy.max_mirror_nodes {
            if emitted > 0 {
                out.push(',');
            }
            push_node_json(&mut out, node, policy.max_text_chars);
            emitted += 1;
        } else {
            omitted += 1;
        }
    }
    // Include any tree nodes absent from `order` in deterministic sorted-ID order.
    let mut remaining_ids: Vec<u64> = tree
        .nodes()
        .map(|node| node.id)
        .filter(|id| !seen.contains(id))
        .collect();
    remaining_ids.sort_unstable();
    for id in remaining_ids {
        let Some(node) = tree.node(id) else {
            continue;
        };
        if node.role == A11yRole::Presentation {
            continue;
        }
        if emitted < policy.max_mirror_nodes {
            if emitted > 0 {
                out.push(',');
            }
            push_node_json(&mut out, node, policy.max_text_chars);
            emitted += 1;
        } else {
            omitted += 1;
        }
    }

    let _ = write!(out, r#"],"omitted_nodes":{omitted},"mirror":["#);
    for (idx, line) in mirror.lines.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        push_json_str(&mut out, line);
    }
    out.push_str(r#"],"announcements":["#);
    for (idx, ann) in announcements.iter().enumerate() {
        if idx > 0 {
            out.push(',');
        }
        out.push_str(r#"{"node_id":"#);
        push_opt_id(&mut out, ann.node_id);
        out.push_str(r#","urgency":"#);
        push_json_str(&mut out, &ann.urgency.to_string());
        out.push_str(r#","reason":"#);
        push_json_str(&mut out, announcement_reason_str(ann.reason));
        out.push_str(r#","text":"#);
        push_json_str(&mut out, &ann.text);
        out.push('}');
    }
    let _ = write!(
        out,
        r#"],"dropped_count":{policy_dropped},"bridge_dropped_count":{bridge_dropped},"preferences":{{"reduced_motion":{},"high_contrast":{},"forced_colors":{}}}"#,
        preferences.reduced_motion, preferences.high_contrast, preferences.forced_colors
    );

    if let Some(diff) = diff {
        out.push_str(r#","diff":{"added":["#);
        for (idx, id) in diff.added.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{id}\"");
        }
        out.push_str(r#"],"removed":["#);
        for (idx, id) in diff.removed.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{id}\"");
        }
        out.push_str(r#"],"changed":["#);
        for (idx, (id, _changes)) in diff.changed.iter().enumerate() {
            if idx > 0 {
                out.push(',');
            }
            let _ = write!(out, "\"{id}\"");
        }
        out.push_str(r#"],"focus_changed":"#);
        match diff.focus_changed {
            Some((from, to)) => {
                out.push_str(r#"{"from":"#);
                push_opt_id(&mut out, from);
                out.push_str(r#","to":"#);
                push_opt_id(&mut out, to);
                out.push('}');
            }
            None => out.push_str("null"),
        }
        out.push('}');
    }
    out.push('}');
    out
}

/// Encode an `action_ack` response packet.
#[must_use]
pub fn encode_action_ack(request_id: u64, target_id: u64, applied: bool) -> String {
    let status = if applied { "applied" } else { "ignored" };
    format!(
        r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"action_ack","request_id":"{request_id}","target_id":"{target_id}","status":"{status}"}}"#
    )
}

/// Encode an `action_error` response packet (never embeds raw untrusted input).
#[must_use]
pub fn encode_action_error(
    request_id: Option<u64>,
    code: A11yBridgeErrorCode,
    message: &str,
) -> String {
    let mut out = String::with_capacity(160);
    out.push_str(r#"{"schema_version":"#);
    push_json_str(&mut out, A11Y_BRIDGE_SCHEMA_VERSION);
    out.push_str(r#","kind":"action_error","request_id":"#);
    push_opt_id(&mut out, request_id);
    out.push_str(r#","code":"#);
    push_json_str(&mut out, code.as_str());
    out.push_str(r#","message":"#);
    push_bounded_opt_str(&mut out, Some(message), 240);
    out.push('}');
    out
}

/// Encode the terminal `shutdown` notification packet.
#[must_use]
pub fn encode_shutdown() -> String {
    format!(r#"{{"schema_version":"{A11Y_BRIDGE_SCHEMA_VERSION}","kind":"shutdown"}}"#)
}

// ── Strict zero-dependency JSON object parser for inbound actions ──────

#[derive(Debug, Clone, PartialEq, Eq)]
enum FlatJsonValue {
    Str(String),
    Uint(u64),
    Bool(bool),
    Null,
}

struct JsonCursor<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len()
            && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n')
        {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn next_byte(&mut self) -> Option<u8> {
        let b = self.bytes.get(self.pos).copied()?;
        self.pos += 1;
        Some(b)
    }

    fn parse_hex4(&mut self) -> Option<u16> {
        let mut val: u16 = 0;
        for _ in 0..4 {
            let b = self.next_byte()?;
            let digit = match b {
                b'0'..=b'9' => u16::from(b - b'0'),
                b'a'..=b'f' => u16::from(b - b'a' + 10),
                b'A'..=b'F' => u16::from(b - b'A' + 10),
                _ => return None,
            };
            val = (val << 4) | digit;
        }
        Some(val)
    }

    fn parse_string(&mut self) -> Option<String> {
        if self.next_byte()? != b'"' {
            return None;
        }
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                return Some(out);
            }
            if b < 0x20 {
                // RFC 8259 forbids unescaped control characters inside strings.
                return None;
            }
            if b == b'\\' {
                self.pos += 1;
                let esc = self.next_byte()?;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code) {
                            // High surrogate must be followed by \uXXXX low surrogate.
                            if self.next_byte()? != b'\\' || self.next_byte()? != b'u' {
                                return None;
                            }
                            let low = self.parse_hex4()?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return None;
                            }
                            let combined = 0x10000
                                + ((u32::from(code) - 0xD800) << 10)
                                + (u32::from(low) - 0xDC00);
                            let ch = char::from_u32(combined)?;
                            out.push(ch);
                        } else if (0xDC00..=0xDFFF).contains(&code) {
                            return None;
                        } else {
                            let ch = char::from_u32(u32::from(code))?;
                            out.push(ch);
                        }
                    }
                    _ => return None,
                }
            } else {
                // Safe UTF-8 slice: `self.bytes` originated from `&str`.
                let rest = std::str::from_utf8(&self.bytes[self.pos..]).ok()?;
                let ch = rest.chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_uint(&mut self) -> Option<u64> {
        let start = self.pos;
        if self.peek()? == b'0' {
            self.pos += 1;
            if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                return None;
            }
            return Some(0);
        }
        while self.peek().is_some_and(|b| b.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        // Reject floats/exponents where unsigned integer fields are required.
        if self.peek().is_some_and(|b| matches!(b, b'.' | b'e' | b'E')) {
            return None;
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos]).ok()?;
        slice.parse::<u64>().ok()
    }

    fn parse_value(&mut self) -> Option<FlatJsonValue> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_string().map(FlatJsonValue::Str),
            b'0'..=b'9' => self.parse_uint().map(FlatJsonValue::Uint),
            b't' => {
                if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") {
                    self.pos += 4;
                    Some(FlatJsonValue::Bool(true))
                } else {
                    None
                }
            }
            b'f' => {
                if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") {
                    self.pos += 5;
                    Some(FlatJsonValue::Bool(false))
                } else {
                    None
                }
            }
            b'n' => {
                if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") {
                    self.pos += 4;
                    Some(FlatJsonValue::Null)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn parse_flat_object(&mut self) -> Option<Vec<(String, FlatJsonValue)>> {
        self.skip_ws();
        if self.next_byte()? != b'{' {
            return None;
        }
        let mut fields = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.skip_ws();
            return (self.pos == self.bytes.len()).then_some(fields);
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if fields
                .iter()
                .any(|(k, _): &(String, FlatJsonValue)| k == &key)
            {
                // Reject duplicate keys to prevent request smuggling.
                return None;
            }
            self.skip_ws();
            if self.next_byte()? != b':' {
                return None;
            }
            let value = self.parse_value()?;
            fields.push((key, value));
            self.skip_ws();
            match self.next_byte()? {
                b',' => continue,
                b'}' => break,
                _ => return None,
            }
        }
        self.skip_ws();
        (self.pos == self.bytes.len()).then_some(fields)
    }
}

fn get_field<'a>(fields: &'a [(String, FlatJsonValue)], key: &str) -> Option<&'a FlatJsonValue> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn parse_u64_field(val: &FlatJsonValue) -> Option<u64> {
    match val {
        FlatJsonValue::Uint(n) => Some(*n),
        FlatJsonValue::Str(s) if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
            s.parse::<u64>().ok()
        }
        _ => None,
    }
}

/// Strictly parse and validate a single inbound NDJSON request line from an AT
/// host adapter under `limits`.
pub fn parse_inbound_line(
    line: &str,
    limits: &A11yBridgeLimits,
) -> Result<A11yInboundMessage, A11yBridgeParseError> {
    let limits = limits.normalized();
    if line.len() > limits.max_line_bytes {
        return Err(A11yBridgeParseError {
            request_id: None,
            code: A11yBridgeErrorCode::PayloadTooLarge,
            message: "inbound line exceeded max_line_bytes",
        });
    }
    let mut cursor = JsonCursor::new(line);
    let Some(fields) = cursor.parse_flat_object() else {
        return Err(A11yBridgeParseError {
            request_id: None,
            code: A11yBridgeErrorCode::MalformedJson,
            message: "malformed JSON object",
        });
    };

    let request_id = get_field(&fields, "request_id").and_then(parse_u64_field);
    if get_field(&fields, "request_id").is_some_and(|v| !matches!(v, FlatJsonValue::Null))
        && request_id.is_none()
    {
        return Err(A11yBridgeParseError {
            request_id: None,
            code: A11yBridgeErrorCode::InvalidField,
            message: "request_id must be an unsigned integer or decimal string",
        });
    }

    match get_field(&fields, "schema_version") {
        Some(FlatJsonValue::Str(v)) if v == A11Y_BRIDGE_SCHEMA_VERSION => {}
        _ => {
            return Err(A11yBridgeParseError {
                request_id,
                code: A11yBridgeErrorCode::UnsupportedSchema,
                message: "schema_version must equal ftui-a11y-bridge-v1",
            });
        }
    }

    let kind = match get_field(&fields, "kind") {
        Some(FlatJsonValue::Str(k)) => k.as_str(),
        _ => {
            return Err(A11yBridgeParseError {
                request_id,
                code: A11yBridgeErrorCode::UnknownKind,
                message: "kind must be a supported string",
            });
        }
    };

    match kind {
        "request_snapshot" => Ok(A11yInboundMessage::RequestSnapshot { request_id }),
        "action" => {
            let Some(request_id) = request_id else {
                return Err(A11yBridgeParseError {
                    request_id: None,
                    code: A11yBridgeErrorCode::InvalidField,
                    message: "action requires request_id",
                });
            };
            let Some(target_id) = get_field(&fields, "target_id").and_then(parse_u64_field) else {
                return Err(A11yBridgeParseError {
                    request_id: Some(request_id),
                    code: A11yBridgeErrorCode::InvalidField,
                    message: "action requires target_id",
                });
            };
            let action_name = match get_field(&fields, "action") {
                Some(FlatJsonValue::Str(a)) => a.as_str(),
                _ => {
                    return Err(A11yBridgeParseError {
                        request_id: Some(request_id),
                        code: A11yBridgeErrorCode::UnknownAction,
                        message: "action field must be a string",
                    });
                }
            };
            let action = match action_name {
                "focus" => A11yAction::Focus,
                "activate" => A11yAction::Activate,
                "dismiss" => A11yAction::Dismiss,
                "increment" => A11yAction::Increment,
                "decrement" => A11yAction::Decrement,
                "scroll_into_view" => A11yAction::ScrollIntoView,
                "set_value" => {
                    let Some(FlatJsonValue::Str(value)) = get_field(&fields, "value") else {
                        return Err(A11yBridgeParseError {
                            request_id: Some(request_id),
                            code: A11yBridgeErrorCode::InvalidField,
                            message: "set_value requires string value field",
                        });
                    };
                    if value.chars().count() > limits.max_action_text_chars {
                        return Err(A11yBridgeParseError {
                            request_id: Some(request_id),
                            code: A11yBridgeErrorCode::PayloadTooLarge,
                            message: "set_value exceeded max_action_text_chars",
                        });
                    }
                    A11yAction::SetValue {
                        value: value.clone(),
                    }
                }
                "set_selection" => {
                    let Some(anchor) = get_field(&fields, "anchor")
                        .and_then(parse_u64_field)
                        .and_then(|n| usize::try_from(n).ok())
                    else {
                        return Err(A11yBridgeParseError {
                            request_id: Some(request_id),
                            code: A11yBridgeErrorCode::InvalidField,
                            message: "set_selection requires unsigned anchor",
                        });
                    };
                    let Some(focus) = get_field(&fields, "focus")
                        .and_then(parse_u64_field)
                        .and_then(|n| usize::try_from(n).ok())
                    else {
                        return Err(A11yBridgeParseError {
                            request_id: Some(request_id),
                            code: A11yBridgeErrorCode::InvalidField,
                            message: "set_selection requires unsigned focus",
                        });
                    };
                    A11yAction::SetSelection { anchor, focus }
                }
                _ => {
                    return Err(A11yBridgeParseError {
                        request_id: Some(request_id),
                        code: A11yBridgeErrorCode::UnknownAction,
                        message: "unsupported accessibility action",
                    });
                }
            };
            Ok(A11yInboundMessage::Action(A11yActionRequest {
                request_id,
                target_id,
                action,
            }))
        }
        _ => Err(A11yBridgeParseError {
            request_id,
            code: A11yBridgeErrorCode::UnknownKind,
            message: "unsupported inbound message kind",
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::A11yTreeBuilder;
    use ftui_core::geometry::Rect;
    use proptest::prelude::*;

    #[test]
    fn parse_valid_actions_and_snapshot_requests() {
        let limits = A11yBridgeLimits::default();
        let focus = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":1,"target_id":"42","action":"focus"}"#,
            &limits,
        )
        .unwrap();
        assert_eq!(
            focus,
            A11yInboundMessage::Action(A11yActionRequest {
                request_id: 1,
                target_id: 42,
                action: A11yAction::Focus,
            })
        );

        let edit = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":"2","target_id":9,"action":"set_value","value":"hello \u0041 \ud83d\ude00"}"#,
            &limits,
        )
        .unwrap();
        assert_eq!(
            edit,
            A11yInboundMessage::Action(A11yActionRequest {
                request_id: 2,
                target_id: 9,
                action: A11yAction::SetValue {
                    value: "hello A 😀".to_owned()
                },
            })
        );

        let sel = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":3,"target_id":9,"action":"set_selection","anchor":2,"focus":7}"#,
            &limits,
        )
        .unwrap();
        assert_eq!(
            sel,
            A11yInboundMessage::Action(A11yActionRequest {
                request_id: 3,
                target_id: 9,
                action: A11yAction::SetSelection {
                    anchor: 2,
                    focus: 7
                },
            })
        );

        let snap = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"request_snapshot","request_id":4}"#,
            &limits,
        )
        .unwrap();
        assert_eq!(
            snap,
            A11yInboundMessage::RequestSnapshot {
                request_id: Some(4)
            }
        );
    }

    #[test]
    fn parse_rejects_malformed_and_oversized_without_echoing_payload() {
        let limits = A11yBridgeLimits {
            max_line_bytes: 256,
            max_action_text_chars: 8,
            ..A11yBridgeLimits::default()
        };

        let secret = "SECRET-PAYLOAD-999";
        let bad_json = parse_inbound_line(&format!("not json {secret}"), &limits).unwrap_err();
        assert_eq!(bad_json.code, A11yBridgeErrorCode::MalformedJson);
        assert!(!bad_json.message.contains(secret));

        let bad_schema = parse_inbound_line(
            r#"{"schema_version":"v0","kind":"request_snapshot","request_id":7}"#,
            &limits,
        )
        .unwrap_err();
        assert_eq!(bad_schema.code, A11yBridgeErrorCode::UnsupportedSchema);
        assert_eq!(bad_schema.request_id, Some(7));

        let dup_keys = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"request_snapshot","kind":"action"}"#,
            &limits,
        )
        .unwrap_err();
        assert_eq!(dup_keys.code, A11yBridgeErrorCode::MalformedJson);

        let too_long_val = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":9,"target_id":1,"action":"set_value","value":"123456789"}"#,
            &limits,
        )
        .unwrap_err();
        assert_eq!(too_long_val.code, A11yBridgeErrorCode::PayloadTooLarge);
        assert_eq!(too_long_val.request_id, Some(9));

        let huge_line = "x".repeat(300);
        let too_large = parse_inbound_line(&huge_line, &limits).unwrap_err();
        assert_eq!(too_large.code, A11yBridgeErrorCode::PayloadTooLarge);
    }

    #[test]
    fn in_process_bridge_handles_backpressure_and_reconnect_resync() {
        let limits = A11yBridgeLimits {
            max_outbound_queue: 3,
            ..A11yBridgeLimits::default()
        };
        let (chan, client) = A11yBridgeChannel::pair(limits);
        let mut host = A11yBridgeHost::start(A11yBridgeConfig::in_process("test-app", chan))
            .expect("start in-process bridge");

        let mut b = A11yTreeBuilder::new();
        b.add_node(
            A11yNodeInfo::new(1, A11yRole::Button, Rect::new(0, 0, 10, 1)).with_name("Submit"),
        );
        b.set_root(1);
        b.set_focused(Some(1));
        let tree = b.build();

        // Flood 10 polite frames while client is not draining -> bounded queue evicts oldest polite.
        for frame_idx in 0..10 {
            host.publish_frame(
                frame_idx,
                &tree,
                &[1],
                None,
                ScreenReaderPolicy::default(),
                &[],
                0,
                AccessibilityPreferences::none(),
            );
        }
        let stats = host.stats();
        assert!(stats.outbound_dropped > 0);
        let drained = client.drain_lines();
        assert!(drained.len() <= 3);

        // Disconnect and reconnect -> fresh client receives hello + latest tree_snapshot.
        client.disconnect();
        assert!(!host.stats().active_client);
        client.connect();
        let reconnected = client.drain_lines();
        assert_eq!(reconnected.len(), 2);
        assert!(reconnected[0].contains(r#""kind":"hello""#));
        assert!(reconnected[1].contains(r#""kind":"tree_snapshot""#));
        assert!(reconnected[1].contains(r#""frame_idx":"9""#));

        host.shutdown();
    }

    proptest! {
        #[test]
        fn json_string_round_trips_through_set_value_parser(s in "\\PC{0,128}") {
            let mut line = String::from(
                r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":1,"target_id":2,"action":"set_value","value":"#
            );
            push_json_str(&mut line, &s);
            line.push('}');
            let parsed = parse_inbound_line(&line, &A11yBridgeLimits::default())
                .expect("escaped string must parse cleanly");
            prop_assert_eq!(
                parsed,
                A11yInboundMessage::Action(A11yActionRequest {
                    request_id: 1,
                    target_id: 2,
                    action: A11yAction::SetValue { value: s },
                })
            );
        }

        #[test]
        fn arbitrary_inbound_lines_never_panic(raw in ".*") {
            let _ = parse_inbound_line(&raw, &A11yBridgeLimits::default());
        }
    }
}
