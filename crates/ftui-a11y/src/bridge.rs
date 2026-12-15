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
use std::sync::{Arc, Condvar, Mutex, PoisonError};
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
    /// Another assistive-technology client is already connected to this bridge.
    ClientBusy,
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
            Self::ClientBusy => "client_busy",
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
    /// Total outbound packets evicted or dropped under backpressure.
    pub outbound_dropped: u64,
    /// Total valid inbound actions admitted.
    pub inbound_actions: u64,
    /// Total malformed/overflowed inbound requests rejected.
    pub inbound_rejected: u64,
    /// Whether an AT client is currently attached.
    pub active_client: bool,
    /// Number of Unix bridge worker `poll(2)` loop iterations (diagnostics).
    pub worker_wakeups: u64,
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
    ///
    /// The socket itself is chmodded to `0o600` (owner-only). To avoid a bind
    /// permission race on shared filesystems such as `/tmp`, production callers
    /// should place `socket_path` inside an owner-only `0o700` directory (for
    /// example under `$XDG_RUNTIME_DIR`).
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

    fn projected_dropped_after(&self, _urgent: bool) -> u64 {
        if self.items.len() >= self.cap {
            self.dropped.saturating_add(1)
        } else {
            self.dropped
        }
    }

    fn push(&mut self, line: String, urgent: bool) -> bool {
        let mut evicted = false;
        if self.items.len() >= self.cap {
            if !urgent {
                if let Some(pos) = self.items.iter().position(|pkt| !pkt.urgent) {
                    self.items.remove(pos);
                    self.dropped = self.dropped.saturating_add(1);
                    evicted = true;
                } else {
                    // Priority conservation: a polite packet NEVER evicts an
                    // urgent packet (`hello`, `tree_snapshot`, `action_ack`,
                    // `action_error`, `shutdown`, or assertive alert).
                    self.dropped = self.dropped.saturating_add(1);
                    return true;
                }
            } else {
                while self.items.len() >= self.cap {
                    if let Some(pos) = self.items.iter().position(|pkt| !pkt.urgent) {
                        self.items.remove(pos);
                    } else {
                        self.items.pop_front();
                    }
                    self.dropped = self.dropped.saturating_add(1);
                    evicted = true;
                }
            }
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

fn current_pid() -> u32 {
    #[cfg(any(unix, windows))]
    {
        std::process::id()
    }
    #[cfg(not(any(unix, windows)))]
    {
        0
    }
}

#[derive(Debug, Clone)]
struct CachedSnapshot {
    frame_idx: u64,
    tree: A11yTree,
    order: Vec<u64>,
    policy: ScreenReaderPolicy,
    preferences: AccessibilityPreferences,
}

#[derive(Debug)]
struct SharedBridgeInner {
    limits: A11yBridgeLimits,
    app_name: String,
    active_client: bool,
    closed: bool,
    latest_snapshot: Option<CachedSnapshot>,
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

    fn encode_clean_snapshot(&self, cached: &CachedSnapshot) -> String {
        encode_tree_packet(
            "tree_snapshot",
            cached.frame_idx,
            &cached.tree,
            &cached.order,
            None,
            cached.policy,
            &[],
            0,
            self.outbound.dropped,
            cached.preferences,
        )
    }

    fn attach_client(&mut self) {
        if self.active_client {
            self.stats.clients_disconnected = self.stats.clients_disconnected.saturating_add(1);
        }
        self.active_client = true;
        self.stats.active_client = true;
        self.stats.clients_connected = self.stats.clients_connected.saturating_add(1);
        // Fresh client starts cleanly: discard stale outbound/inbound traffic
        // from any previous session and emit hello + latest clean tree_snapshot
        // (with empty transient announcements so one-shot speech is never replayed).
        self.outbound.clear();
        self.inbound.clear();
        let hello = encode_hello(&self.app_name, current_pid(), &self.limits);
        self.outbound.push(hello, true);
        if let Some(cached) = self.latest_snapshot.as_ref() {
            let snapshot = self.encode_clean_snapshot(cached);
            self.outbound.push(snapshot, true);
        }
    }

    fn detach_client(&mut self) {
        if self.active_client {
            self.active_client = false;
            self.stats.active_client = false;
            self.stats.clients_disconnected = self.stats.clients_disconnected.saturating_add(1);
            self.outbound.clear();
            self.inbound.clear();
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
        if raw_line.len() > self.limits.max_line_bytes.saturating_add(2) {
            self.stats.inbound_rejected = self.stats.inbound_rejected.saturating_add(1);
            let err_line = encode_action_error(
                None,
                A11yBridgeErrorCode::PayloadTooLarge,
                "inbound line exceeded max_line_bytes",
            );
            self.push_outbound(err_line, true);
            return;
        }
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
    #[cfg(unix)]
    wake_write: Option<Arc<std::fs::File>>,
}

impl SharedBridgeState {
    fn new(limits: A11yBridgeLimits) -> Self {
        Self {
            inner: Mutex::new(SharedBridgeInner::new(limits)),
            outbound_cv: Condvar::new(),
            #[cfg(unix)]
            wake_write: None,
        }
    }

    #[cfg(unix)]
    fn with_wake_pipe(limits: A11yBridgeLimits, wake_write: std::fs::File) -> Self {
        Self {
            inner: Mutex::new(SharedBridgeInner::new(limits)),
            outbound_cv: Condvar::new(),
            wake_write: Some(Arc::new(wake_write)),
        }
    }

    fn notify_outbound(&self) {
        self.outbound_cv.notify_all();
        #[cfg(unix)]
        if let Some(ref wake) = self.wake_write {
            use std::io::Write as _;
            let mut file: &std::fs::File = wake;
            let _ = file.write(&[1u8]);
        }
    }
}

/// Host-side half of an in-process [`A11yBridgeEndpoint::InProcess`] channel.
#[derive(Clone)]
pub struct A11yBridgeChannel {
    state: Arc<SharedBridgeState>,
}

impl std::fmt::Debug for A11yBridgeChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        f.debug_struct("A11yBridgeChannel")
            .field("limits", &guard.limits)
            .field("stats", &guard.stats)
            .finish()
    }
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
            .unwrap_or_else(PoisonError::into_inner)
            .limits
    }
}

/// Client-side handle for an in-process assistive-technology host adapter.
///
/// Exercises the exact same wire framing, strict inbound validation, bounded
/// backpressure, and disconnect/reconnect resync semantics as the Unix socket
/// transport, while working deterministically on all targets (including Windows
/// and WASM).
#[derive(Clone)]
pub struct A11yBridgeClientHandle {
    state: Arc<SharedBridgeState>,
}

impl std::fmt::Debug for A11yBridgeClientHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("A11yBridgeClientHandle")
            .field("stats", &self.stats())
            .finish()
    }
}

impl A11yBridgeClientHandle {
    /// Attach (or reconnect) this client to the bridge, triggering an immediate
    /// `hello` + fresh `tree_snapshot` if the host has already rendered a frame.
    pub fn connect(&self) {
        let should_notify = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed {
                false
            } else {
                guard.attach_client();
                true
            }
        };
        if should_notify {
            self.state.outbound_cv.notify_all();
        }
    }

    /// Simulate client disconnect; the TUI keeps running uninterrupted until a
    /// client reconnects via [`Self::connect`].
    pub fn disconnect(&self) {
        {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            guard.detach_client();
        }
        self.state.outbound_cv.notify_all();
    }

    /// Send a raw NDJSON line from the AT client to the runtime (validated by
    /// the same bounded parser as the Unix socket transport).
    pub fn send_raw_line(&self, line: &str) {
        let admitted = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !guard.active_client || guard.closed {
                false
            } else {
                guard.admit_raw_line(line);
                true
            }
        };
        if admitted {
            self.state.outbound_cv.notify_all();
        }
    }

    /// Pop the next outbound NDJSON packet if one is queued.
    #[must_use]
    pub fn try_recv_line(&self) -> Option<String> {
        let mut guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard.outbound.pop()
    }

    /// Drain all currently queued outbound NDJSON packets.
    #[must_use]
    pub fn drain_lines(&self) -> Vec<String> {
        let mut guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
            .unwrap_or_else(PoisonError::into_inner)
            .stats
            .clone()
    }
}

/// RAII ownership guard for a runtime Unix domain socket created by
/// [`A11yBridgeHost::start`]. Removes the socket inode on teardown/error-unwind
/// ONLY if the path still points to the exact `(dev, ino)` Unix socket created
/// by this host instance (never unlinking symlinks or swapped inodes).
#[cfg(unix)]
#[derive(Debug)]
struct OwnedUnixSocketPath {
    path: PathBuf,
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
impl OwnedUnixSocketPath {
    fn cleanup(&self) {
        use std::os::unix::fs::{FileTypeExt, MetadataExt};
        if let Ok(meta) = std::fs::symlink_metadata(&self.path)
            && meta.file_type().is_socket()
            && meta.dev() == self.dev
            && meta.ino() == self.ino
        {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(unix)]
impl Drop for OwnedUnixSocketPath {
    fn drop(&mut self) {
        self.cleanup();
    }
}

#[cfg(unix)]
fn verify_peer_uid_matches(peer_uid: u32, expected_uid: u32) -> io::Result<()> {
    if peer_uid == expected_uid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "a11y bridge peer UID does not match host effective UID",
        ))
    }
}

#[cfg(unix)]
fn verify_peer_euid(stream: &std::os::unix::net::UnixStream) -> io::Result<()> {
    let expected_uid = nix::unistd::geteuid().as_raw();
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let creds =
            nix::sys::socket::getsockopt(stream, nix::sys::socket::sockopt::PeerCredentials)
                .map_err(|err| io::Error::from_raw_os_error(err as i32))?;
        verify_peer_uid_matches(creds.uid(), expected_uid)
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        let (peer_uid, _peer_gid) = nix::unistd::getpeereid(stream)
            .map_err(|err| io::Error::from_raw_os_error(err as i32))?;
        verify_peer_uid_matches(peer_uid.as_raw(), expected_uid)
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        let _ = (stream, expected_uid);
        Ok(())
    }
}

#[cfg(unix)]
fn set_fd_nonblocking<F: std::os::fd::AsFd>(fd: &F) -> io::Result<()> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    let current =
        fcntl(fd, FcntlArg::F_GETFL).map_err(|err| io::Error::from_raw_os_error(err as i32))?;
    let flags = OFlag::from_bits_truncate(current) | OFlag::O_NONBLOCK;
    fcntl(fd, FcntlArg::F_SETFL(flags)).map_err(|err| io::Error::from_raw_os_error(err as i32))?;
    Ok(())
}

/// Active runtime-side AT host-adapter bridge owned by `Program`.
pub struct A11yBridgeHost {
    state: Arc<SharedBridgeState>,
    #[cfg(unix)]
    worker: Option<std::thread::JoinHandle<()>>,
    #[cfg(unix)]
    socket_guard: Option<OwnedUnixSocketPath>,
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
    ///
    /// # Errors
    ///
    /// Returns an I/O error if `socket_path` is a symlink, binding the Unix
    /// domain socket, setting owner-only `0o600` permissions, configuring
    /// non-blocking mode, creating the worker wake pipe, or spawning the
    /// background bridge worker thread fails.
    pub fn start(config: A11yBridgeConfig) -> io::Result<Self> {
        let limits = config.limits.normalized();
        match config.endpoint {
            A11yBridgeEndpoint::InProcess(channel) => {
                {
                    let mut guard = channel
                        .state
                        .inner
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    guard.limits = limits;
                    guard.outbound.cap = limits.max_outbound_queue;
                    guard.app_name = config.app_name;
                    guard.closed = false;
                    // Always initialize a clean session with the configured app_name and limits.
                    guard.attach_client();
                }
                channel.state.notify_outbound();
                Ok(Self {
                    state: channel.state,
                    #[cfg(unix)]
                    worker: None,
                    #[cfg(unix)]
                    socket_guard: None,
                })
            }
            #[cfg(unix)]
            A11yBridgeEndpoint::UnixSocket(socket_path) => {
                use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
                use std::os::unix::net::UnixListener;

                if let Ok(existing) = std::fs::symlink_metadata(&socket_path)
                    && existing.file_type().is_symlink()
                {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "refusing to bind a11y bridge Unix socket on a symlink path",
                    ));
                }
                if let Some(parent) = socket_path.parent()
                    && !parent.as_os_str().is_empty()
                    && !parent.exists()
                {
                    std::fs::DirBuilder::new()
                        .recursive(true)
                        .mode(0o700)
                        .create(parent)?;
                }

                let listener = UnixListener::bind(&socket_path)?;
                let meta = std::fs::symlink_metadata(&socket_path)?;
                if meta.file_type().is_symlink() || !meta.file_type().is_socket() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "bound a11y bridge path is not a Unix domain socket",
                    ));
                }
                let socket_guard = OwnedUnixSocketPath {
                    path: socket_path.clone(),
                    dev: meta.dev(),
                    ino: meta.ino(),
                };

                let perms = std::fs::Permissions::from_mode(0o600);
                std::fs::set_permissions(&socket_path, perms)?;
                listener.set_nonblocking(true)?;

                let (wake_read_fd, wake_write_fd) =
                    nix::unistd::pipe().map_err(|err| io::Error::from_raw_os_error(err as i32))?;
                set_fd_nonblocking(&wake_read_fd)?;
                set_fd_nonblocking(&wake_write_fd)?;
                let wake_read = std::fs::File::from(wake_read_fd);
                let wake_write = std::fs::File::from(wake_write_fd);

                let state = Arc::new(SharedBridgeState::with_wake_pipe(limits, wake_write));
                {
                    let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.app_name = config.app_name;
                }
                let worker_state = Arc::clone(&state);
                let handle = std::thread::Builder::new()
                    .name("ftui-a11y-bridge".to_owned())
                    .spawn(move || {
                        run_unix_bridge_worker(listener, wake_read, worker_state);
                    })?;

                Ok(Self {
                    state,
                    worker: Some(handle),
                    socket_guard: Some(socket_guard),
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
        let has_assertive = announcements
            .iter()
            .any(|a| a.urgency == LiveRegion::Assertive);
        // Read minimal state under lock so mirror/JSON formatting runs outside
        // the mutex; re-encode under Lock 2 if `projected_dropped` raced.
        let (closed, active_client, is_first, projected_dropped) = {
            let guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let dropped = if guard.active_client {
                guard.outbound.projected_dropped_after(has_assertive)
            } else {
                guard.outbound.dropped
            };
            (
                guard.closed,
                guard.active_client,
                guard.latest_snapshot.is_none(),
                dropped,
            )
        };
        if closed {
            return;
        }

        let live_kind = if is_first || diff.is_none() {
            "tree_snapshot"
        } else {
            "tree_update"
        };
        let live_diff = if live_kind == "tree_snapshot" {
            None
        } else {
            diff
        };
        let pre_encoded = if active_client {
            Some(encode_tree_packet(
                live_kind,
                frame_idx,
                tree,
                order,
                live_diff,
                policy,
                announcements,
                policy_dropped,
                projected_dropped,
                preferences,
            ))
        } else {
            None
        };

        let cached = CachedSnapshot {
            frame_idx,
            tree: tree.clone(),
            order: order.to_vec(),
            policy,
            preferences,
        };

        let notified = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed {
                return;
            }
            guard.latest_snapshot = Some(cached);
            guard.stats.frames_published = guard.stats.frames_published.saturating_add(1);
            if guard.active_client {
                let actual_projected = guard.outbound.projected_dropped_after(has_assertive);
                let line = match pre_encoded {
                    Some(encoded) if actual_projected == projected_dropped => encoded,
                    _ => encode_tree_packet(
                        live_kind,
                        frame_idx,
                        tree,
                        order,
                        live_diff,
                        policy,
                        announcements,
                        policy_dropped,
                        actual_projected,
                        preferences,
                    ),
                };
                guard.push_outbound(line, has_assertive);
                true
            } else {
                false
            }
        };
        if notified {
            self.state.notify_outbound();
        }
    }

    /// Re-send the latest cached `tree_snapshot` (e.g. for `request_snapshot`),
    /// or an empty `tree_snapshot` if no frame has rendered yet.
    pub fn send_current_snapshot(&mut self) {
        self.send_current_snapshot_with_request_id(None);
    }

    /// Re-send the latest cached `tree_snapshot`, optionally echoing the
    /// caller's `request_id` correlation field.
    pub fn send_current_snapshot_with_request_id(&mut self, request_id: Option<u64>) {
        let (closed, active_client, cached, projected_dropped) = {
            let guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            (
                guard.closed,
                guard.active_client,
                guard.latest_snapshot.clone(),
                guard.outbound.projected_dropped_after(true),
            )
        };
        if closed || !active_client {
            return;
        }
        let encode_for = |dropped: u64, cached_ref: Option<&CachedSnapshot>| match cached_ref {
            Some(c) => encode_tree_packet_with_request_id(
                "tree_snapshot",
                request_id,
                c.frame_idx,
                &c.tree,
                &c.order,
                None,
                c.policy,
                &[],
                0,
                dropped,
                c.preferences,
            ),
            None => encode_tree_packet_with_request_id(
                "tree_snapshot",
                request_id,
                0,
                &A11yTree::empty(),
                &[],
                None,
                ScreenReaderPolicy::default(),
                &[],
                0,
                dropped,
                AccessibilityPreferences::none(),
            ),
        };
        let pre_encoded = encode_for(projected_dropped, cached.as_ref());
        let pushed = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed || !guard.active_client {
                false
            } else {
                let actual_projected = guard.outbound.projected_dropped_after(true);
                let snapshot = if actual_projected == projected_dropped {
                    pre_encoded
                } else {
                    encode_for(actual_projected, guard.latest_snapshot.as_ref())
                };
                guard.push_outbound(snapshot, true);
                true
            }
        };
        if pushed {
            self.state.notify_outbound();
        }
    }

    /// Send an `action_ack` packet back to the active AT client.
    pub fn send_action_ack(&mut self, request_id: u64, target_id: u64, applied: bool) {
        let line = encode_action_ack(request_id, target_id, applied);
        let pushed = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed || !guard.active_client {
                false
            } else {
                guard.push_outbound(line, true);
                true
            }
        };
        if pushed {
            self.state.notify_outbound();
        }
    }

    /// Send an `action_error` packet back to the active AT client.
    pub fn send_action_error(
        &mut self,
        request_id: Option<u64>,
        code: A11yBridgeErrorCode,
        message: &str,
    ) {
        let line = encode_action_error(request_id, code, message);
        let pushed = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed || !guard.active_client {
                false
            } else {
                guard.push_outbound(line, true);
                true
            }
        };
        if pushed {
            self.state.notify_outbound();
        }
    }

    /// Whether inbound AT requests are waiting to be processed by `Program`.
    #[must_use]
    pub fn has_pending_inbound(&self) -> bool {
        !self
            .state
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .inbound
            .is_empty()
    }

    /// Drain up to `max_items` validated inbound requests for `Program`.
    pub fn drain_inbound(&mut self, max_items: usize) -> Vec<A11yInboundMessage> {
        let mut guard = self
            .state
            .inner
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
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
            .unwrap_or_else(PoisonError::into_inner)
            .stats
            .clone()
    }

    /// Gracefully shut down the bridge, sending a final `shutdown` packet and
    /// joining the background Unix socket worker thread (if running).
    pub fn shutdown(&mut self) {
        let should_notify = {
            let mut guard = self
                .state
                .inner
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if guard.closed {
                false
            } else {
                guard.push_outbound(encode_shutdown(), true);
                guard.closed = true;
                true
            }
        };
        if should_notify {
            self.state.notify_outbound();
        }
        #[cfg(unix)]
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
        #[cfg(unix)]
        {
            // Worker has exited and dropped the listening socket; remove the
            // rendezvous inode if it still matches our exact `(dev, ino)`.
            drop(self.socket_guard.take());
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
enum RawInboundItem {
    Line(String),
    InvalidUtf8,
    Oversized,
}

#[cfg(unix)]
fn drain_wake_pipe(wake_read: &mut std::fs::File) {
    use std::io::Read as _;
    let mut drain = [0u8; 64];
    loop {
        match wake_read.read(&mut drain) {
            Ok(0) => break,
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
}

#[cfg(unix)]
fn run_unix_bridge_worker(
    listener: std::os::unix::net::UnixListener,
    mut wake_read: std::fs::File,
    state: Arc<SharedBridgeState>,
) {
    use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
    use std::io::Write;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream;

    const MAX_READ_BYTES_PER_TICK: usize = 16 * 1024;
    const MAX_LINES_PER_TICK: usize = 64;

    let mut active_stream: Option<UnixStream> = None;
    let mut read_buf: Vec<u8> = Vec::with_capacity(1024);
    let mut pending_rx: VecDeque<u8> = VecDeque::new();
    let mut discarding_oversized = false;

    loop {
        drain_wake_pipe(&mut wake_read);
        let (closing, max_line_bytes) = {
            let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.stats.worker_wakeups = guard.stats.worker_wakeups.saturating_add(1);
            (guard.closed, guard.limits.max_line_bytes)
        };

        // 1. Accept pending connections when open: verify peer UID via kernel
        //    credentials; attach if idle, or reject cleanly with `client_busy`
        //    so a second AT client never hangs silently in the listen backlog.
        if !closing {
            loop {
                match listener.accept() {
                    Ok((mut stream, _addr)) => {
                        let _ = stream.set_nonblocking(true);
                        if verify_peer_euid(&stream).is_err() {
                            drop(stream);
                            continue;
                        }
                        if active_stream.is_none() {
                            read_buf.clear();
                            pending_rx.clear();
                            discarding_oversized = false;
                            let attached = {
                                let mut guard =
                                    state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                                if guard.closed {
                                    false
                                } else {
                                    guard.attach_client();
                                    true
                                }
                            };
                            if attached {
                                active_stream = Some(stream);
                            }
                        } else {
                            let mut busy = encode_action_error(
                                None,
                                A11yBridgeErrorCode::ClientBusy,
                                "another assistive-technology bridge client is already connected",
                            )
                            .into_bytes();
                            busy.push(b'\n');
                            let _ =
                                write_all_bounded(&mut stream, &busy, Duration::from_millis(20));
                            let _ = stream.flush();
                            drop(stream);
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        }

        // 2. Service active client: flush outbound packets & read bounded inbound lines.
        let mut write_failed = false;
        let mut read_eof = false;
        if let Some(stream) = active_stream.as_mut() {
            // 2a. Drain queued outbound lines with non-blocking write + bounded retry.
            loop {
                let next_line = {
                    let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.outbound.pop()
                };
                let Some(line) = next_line else {
                    break;
                };
                let mut payload = line.into_bytes();
                payload.push(b'\n');
                if write_all_bounded(stream, &payload, Duration::from_millis(50)).is_err() {
                    write_failed = true;
                    break;
                }
            }

            // 2b. Read bounded inbound bytes/lines, strictly enforcing
            //     `MAX_LINES_PER_TICK` inside the per-byte loop so a 4 KiB
            //     burst of '\n' cannot flood outbound errors in one tick.
            if !write_failed && !closing {
                let mut chunk = [0u8; 4096];
                let mut bytes_read_this_tick = 0usize;
                let mut batch: Vec<RawInboundItem> = Vec::new();
                // Allow one extra byte for optional trailing '\r' before '\n'.
                let raw_cap = max_line_bytes.saturating_add(1);

                let mut consume_byte = |b: u8, batch: &mut Vec<RawInboundItem>| {
                    if discarding_oversized {
                        if b == b'\n' {
                            discarding_oversized = false;
                            read_buf.clear();
                        }
                        return;
                    }
                    if b == b'\n' {
                        match String::from_utf8(std::mem::take(&mut read_buf)) {
                            Ok(s) => batch.push(RawInboundItem::Line(s)),
                            Err(_) => batch.push(RawInboundItem::InvalidUtf8),
                        }
                    } else if read_buf.len() >= raw_cap {
                        discarding_oversized = true;
                        read_buf.clear();
                        batch.push(RawInboundItem::Oversized);
                    } else {
                        read_buf.push(b);
                    }
                };

                while batch.len() < MAX_LINES_PER_TICK
                    && let Some(b) = pending_rx.pop_front()
                {
                    consume_byte(b, &mut batch);
                }

                while bytes_read_this_tick < MAX_READ_BYTES_PER_TICK
                    && batch.len() < MAX_LINES_PER_TICK
                {
                    let to_read = chunk
                        .len()
                        .min(MAX_READ_BYTES_PER_TICK - bytes_read_this_tick);
                    match io::Read::read(stream, &mut chunk[..to_read]) {
                        Ok(0) => {
                            read_eof = true;
                            break;
                        }
                        Ok(n) => {
                            bytes_read_this_tick += n;
                            let mut idx = 0usize;
                            while idx < n && batch.len() < MAX_LINES_PER_TICK {
                                consume_byte(chunk[idx], &mut batch);
                                idx += 1;
                            }
                            if idx < n {
                                pending_rx.extend(&chunk[idx..n]);
                                break;
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                        Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => {
                            write_failed = true;
                            break;
                        }
                    }
                }

                if !batch.is_empty() {
                    let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                    if !guard.closed {
                        for item in batch {
                            match item {
                                RawInboundItem::Line(s) => guard.admit_raw_line(&s),
                                RawInboundItem::InvalidUtf8 => {
                                    guard.stats.inbound_rejected =
                                        guard.stats.inbound_rejected.saturating_add(1);
                                    let err_line = encode_action_error(
                                        None,
                                        A11yBridgeErrorCode::MalformedJson,
                                        "inbound line is not valid UTF-8",
                                    );
                                    guard.push_outbound(err_line, true);
                                }
                                RawInboundItem::Oversized => {
                                    guard.stats.inbound_rejected =
                                        guard.stats.inbound_rejected.saturating_add(1);
                                    let err_line = encode_action_error(
                                        None,
                                        A11yBridgeErrorCode::PayloadTooLarge,
                                        "inbound line exceeded max_line_bytes",
                                    );
                                    guard.push_outbound(err_line, true);
                                }
                            }
                        }
                    }
                }
            }

            // 2c. Flush any immediate ack/error/shutdown packets (including before
            //     closing a half-closed client that sent lines then SHUT_WR).
            if !write_failed {
                loop {
                    let next_line = {
                        let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.outbound.pop()
                    };
                    let Some(line) = next_line else {
                        break;
                    };
                    let mut payload = line.into_bytes();
                    payload.push(b'\n');
                    if write_all_bounded(stream, &payload, Duration::from_millis(50)).is_err() {
                        write_failed = true;
                        break;
                    }
                }
                if !write_failed {
                    let _ = stream.flush();
                }
            }
        }

        if write_failed || (read_eof && pending_rx.is_empty()) {
            active_stream = None;
            read_buf.clear();
            pending_rx.clear();
            discarding_oversized = false;
            let mut guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.detach_client();
        }

        let (closed, outbound_empty) = {
            let guard = state.inner.lock().unwrap_or_else(PoisonError::into_inner);
            (guard.closed, guard.outbound.items.is_empty())
        };
        if closed && (active_stream.is_none() || outbound_empty) {
            break;
        }
        // Sleep inside OS `poll(2)` until the wake pipe, listener socket, or
        // active client socket becomes readable — zero idle busy-polling.
        if outbound_empty && !closed && pending_rx.is_empty() {
            if let Some(ref stream) = active_stream {
                let mut fds = [
                    PollFd::new(wake_read.as_fd(), PollFlags::POLLIN),
                    PollFd::new(listener.as_fd(), PollFlags::POLLIN),
                    PollFd::new(stream.as_fd(), PollFlags::POLLIN),
                ];
                let _ = poll(&mut fds, PollTimeout::NONE);
            } else {
                let mut fds = [
                    PollFd::new(wake_read.as_fd(), PollFlags::POLLIN),
                    PollFd::new(listener.as_fd(), PollFlags::POLLIN),
                ];
                let _ = poll(&mut fds, PollTimeout::NONE);
            }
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
    ///
    /// # Errors
    ///
    /// Returns an I/O error if connecting to `path`, configuring socket
    /// timeouts, or cloning the underlying stream fails.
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
    ///
    /// # Errors
    ///
    /// Returns an I/O error if setting the underlying socket read timeout fails.
    pub fn set_read_timeout(&mut self, timeout: Option<Duration>) -> io::Result<()> {
        self.reader.get_ref().set_read_timeout(timeout)
    }

    /// Send a raw NDJSON line to the bridge host (appending `\n` if absent).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if writing or flushing the Unix socket fails.
    pub fn send_raw_line(&mut self, line: &str) -> io::Result<()> {
        use std::io::Write;
        self.writer.write_all(line.as_bytes())?;
        if !line.ends_with('\n') {
            self.writer.write_all(b"\n")?;
        }
        self.writer.flush()
    }

    /// Read the next outbound NDJSON line (trimmed of trailing newline).
    ///
    /// # Errors
    ///
    /// Returns an I/O error if reading from the Unix socket fails or times out.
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

const fn live_region_str(lr: LiveRegion) -> &'static str {
    match lr {
        LiveRegion::Polite => "polite",
        LiveRegion::Assertive => "assertive",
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
        Some(lr) => push_json_str(out, live_region_str(lr)),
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
    encode_tree_packet_with_request_id(
        kind,
        None,
        frame_idx,
        tree,
        order,
        diff,
        policy,
        announcements,
        policy_dropped,
        bridge_dropped,
        preferences,
    )
}

/// Encode a `tree_snapshot` or `tree_update` packet, optionally echoing a
/// correlated `request_id` (for responses to `request_snapshot`) and emitting
/// identical bounded node subsets in `nodes` and `mirror`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn encode_tree_packet_with_request_id(
    kind: &str,
    request_id: Option<u64>,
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
    let mut out = String::with_capacity(512);
    out.push_str(r#"{"schema_version":"#);
    push_json_str(&mut out, A11Y_BRIDGE_SCHEMA_VERSION);
    out.push_str(r#","kind":"#);
    push_json_str(&mut out, kind);
    if let Some(req_id) = request_id {
        let _ = write!(out, r#","request_id":"{req_id}""#);
    }
    let _ = write!(out, r#","frame_idx":"{frame_idx}","root_id":"#);
    push_opt_id(&mut out, tree.root_id());
    out.push_str(r#","focus_id":"#);
    push_opt_id(&mut out, tree.focused_id());
    out.push_str(r#","nodes":["#);

    let mut emitted = 0usize;
    let mut omitted = 0usize;
    let mut mirror_lines: Vec<String> = Vec::new();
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
            if let Some(line) = tree.mirror_line_for_node(id, tree.node_depth(id), policy) {
                mirror_lines.push(line);
            }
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
            if let Some(line) = tree.mirror_line_for_node(id, tree.node_depth(id), policy) {
                mirror_lines.push(line);
            }
            emitted += 1;
        } else {
            omitted += 1;
        }
    }

    let _ = write!(out, r#"],"omitted_nodes":{omitted},"mirror":["#);
    for (idx, line) in mirror_lines.iter().enumerate() {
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
        push_json_str(&mut out, live_region_str(ann.urgency));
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
    /// Valid RFC 8259 signed/fractional number, array, or nested object.
    Other,
}

const MAX_SKIP_JSON_DEPTH: usize = 8;

struct JsonCursor<'a> {
    input: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonCursor<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            input,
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
            } else if b < 0x80 {
                out.push(b as char);
                self.pos += 1;
            } else {
                // `self.pos` is always on a UTF-8 boundary because `self.input` is valid UTF-8
                // and every increment advances by full UTF-8 character lengths or ASCII bytes.
                let ch = self.input[self.pos..].chars().next()?;
                out.push(ch);
                self.pos += ch.len_utf8();
            }
        }
        None
    }

    fn parse_number(&mut self) -> Option<FlatJsonValue> {
        let start = self.pos;
        let negative = if self.peek() == Some(b'-') {
            self.pos += 1;
            true
        } else {
            false
        };
        match self.peek()? {
            b'0' => {
                self.pos += 1;
                if self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    return None;
                }
            }
            b'1'..=b'9' => {
                while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                    self.pos += 1;
                }
            }
            _ => return None,
        }
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return None;
            }
        }
        if self.peek().is_some_and(|b| matches!(b, b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if self.peek().is_some_and(|b| matches!(b, b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.peek().is_some_and(|b| b.is_ascii_digit()) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return None;
            }
        }
        if negative || is_float {
            Some(FlatJsonValue::Other)
        } else {
            let slice = &self.input[start..self.pos];
            match slice.parse::<u64>() {
                Ok(n) => Some(FlatJsonValue::Uint(n)),
                Err(_) => Some(FlatJsonValue::Other),
            }
        }
    }

    fn skip_nested_value(&mut self, depth: usize) -> Option<()> {
        if depth > MAX_SKIP_JSON_DEPTH {
            return None;
        }
        self.skip_ws();
        match self.peek()? {
            b'"' => {
                let _ = self.parse_string()?;
                Some(())
            }
            b'-' | b'0'..=b'9' => {
                let _ = self.parse_number()?;
                Some(())
            }
            b't' => {
                if self.bytes.get(self.pos..self.pos + 4) == Some(b"true") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'f' => {
                if self.bytes.get(self.pos..self.pos + 5) == Some(b"false") {
                    self.pos += 5;
                    Some(())
                } else {
                    None
                }
            }
            b'n' => {
                if self.bytes.get(self.pos..self.pos + 4) == Some(b"null") {
                    self.pos += 4;
                    Some(())
                } else {
                    None
                }
            }
            b'[' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_nested_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b']' => return Some(()),
                        _ => return None,
                    }
                }
            }
            b'{' => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Some(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    if self.next_byte()? != b':' {
                        return None;
                    }
                    self.skip_nested_value(depth + 1)?;
                    self.skip_ws();
                    match self.next_byte()? {
                        b',' => continue,
                        b'}' => return Some(()),
                        _ => return None,
                    }
                }
            }
            _ => None,
        }
    }

    fn parse_value(&mut self) -> Option<FlatJsonValue> {
        self.skip_ws();
        match self.peek()? {
            b'"' => self.parse_string().map(FlatJsonValue::Str),
            b'-' | b'0'..=b'9' => self.parse_number(),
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
            b'[' | b'{' => {
                self.skip_nested_value(1)?;
                Some(FlatJsonValue::Other)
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
///
/// # Errors
///
/// Returns an [`A11yBridgeParseError`] carrying a bounded, static diagnostic
/// (never echoing untrusted input) when the line exceeds `limits`, is not a
/// valid JSON object, uses an unsupported schema/kind/action, or fails field
/// validation.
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

        // Negative numbers and unknown nested metadata preserve request_id correlation.
        let neg_anchor = parse_inbound_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":42,"target_id":9,"action":"set_selection","anchor":-1,"focus":0,"meta":{"client":"orca","tags":[1,2]}}"#,
            &limits,
        )
        .unwrap_err();
        assert_eq!(neg_anchor.code, A11yBridgeErrorCode::InvalidField);
        assert_eq!(neg_anchor.request_id, Some(42));
    }

    #[test]
    fn reconnect_snapshot_does_not_replay_transient_announcements_or_stale_inbound() {
        let (chan, client) = A11yBridgeChannel::pair(A11yBridgeLimits::default());
        let mut host = A11yBridgeHost::start(A11yBridgeConfig::in_process("resync-test", chan))
            .expect("start bridge");

        let mut b = A11yTreeBuilder::new();
        b.add_node(
            A11yNodeInfo::new(1, A11yRole::Button, Rect::new(0, 0, 10, 1)).with_name("Save"),
        );
        b.set_root(1);
        b.set_focused(Some(1));
        let tree = b.build();

        let one_shot = vec![ScreenReaderAnnouncement {
            node_id: Some(1),
            urgency: LiveRegion::Assertive,
            reason: AnnouncementReason::LiveRegionAdded,
            text: "ONE-SHOT ALERT".to_owned(),
        }];
        host.publish_frame(
            0,
            &tree,
            &[1],
            None,
            ScreenReaderPolicy::default(),
            &one_shot,
            0,
            AccessibilityPreferences::none(),
        );
        let initial = client.drain_lines();
        assert!(initial.iter().any(|l| l.contains("ONE-SHOT ALERT")));

        // Queue an inbound action from client 1, then disconnect before runtime drains it.
        client.send_raw_line(
            r#"{"schema_version":"ftui-a11y-bridge-v1","kind":"action","request_id":99,"target_id":1,"action":"focus"}"#,
        );
        client.disconnect();
        assert!(
            !host.has_pending_inbound(),
            "disconnect must discard stale inbound actions from prior client"
        );

        // Reconnect: fresh tree_snapshot must NOT replay the transient ONE-SHOT ALERT.
        client.connect();
        let reconnected = client.drain_lines();
        assert_eq!(reconnected.len(), 2);
        assert!(reconnected[0].contains(r#""kind":"hello""#));
        assert!(reconnected[1].contains(r#""kind":"tree_snapshot""#));
        assert!(
            !reconnected[1].contains("ONE-SHOT ALERT"),
            "reconnect snapshot must not replay transient announcements: {}",
            reconnected[1]
        );
        assert!(reconnected[1].contains(r#""announcements":[]"#));

        host.shutdown();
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

        #[test]
        fn polite_packets_never_evict_urgent_packets(
            cap in 2usize..=16,
            ops in prop::collection::vec((any::<bool>(), 0u32..1000), 1..128),
        ) {
            let mut q = BoundedOutboundQueue::new(cap);
            for (idx, (urgent, tag)) in ops.into_iter().enumerate() {
                let urgent_before: Vec<String> = q
                    .items
                    .iter()
                    .filter(|p| p.urgent)
                    .map(|p| p.line.clone())
                    .collect();
                let line = format!("pkt-{idx}-{tag}");
                let _ = q.push(line, urgent);
                prop_assert!(q.items.len() <= cap);
                if !urgent {
                    let urgent_after: Vec<String> = q
                        .items
                        .iter()
                        .filter(|p| p.urgent)
                        .map(|p| p.line.clone())
                        .collect();
                    prop_assert_eq!(
                        urgent_before,
                        urgent_after,
                        "polite packet must never evict any urgent packet"
                    );
                }
            }
        }
    }

    #[test]
    fn min_cap_queue_preserves_hello_and_snapshot_under_polite_flood() {
        let limits = A11yBridgeLimits {
            max_outbound_queue: 2,
            ..A11yBridgeLimits::default()
        };
        let (chan, client) = A11yBridgeChannel::pair(limits);
        let mut host = A11yBridgeHost::start(A11yBridgeConfig::in_process("cap2-test", chan))
            .expect("start bridge");

        let mut b = A11yTreeBuilder::new();
        b.add_node(A11yNodeInfo::new(1, A11yRole::Button, Rect::new(0, 0, 10, 1)).with_name("OK"));
        b.set_root(1);
        let tree = b.build();

        // Populate cached snapshot, then reconnect so queue holds [hello (urgent), tree_snapshot (urgent)].
        host.publish_frame(
            0,
            &tree,
            &[1],
            None,
            ScreenReaderPolicy::default(),
            &[],
            0,
            AccessibilityPreferences::none(),
        );
        let _ = client.drain_lines();
        client.disconnect();
        client.connect();

        let polite_diff = A11yTreeDiff {
            added: vec![1],
            removed: Vec::new(),
            changed: Vec::new(),
            focus_changed: None,
        };
        // Flood 100 polite frames -> none may evict hello or tree_snapshot!
        for frame_idx in 1..=100 {
            host.publish_frame(
                frame_idx,
                &tree,
                &[1],
                Some(&polite_diff),
                ScreenReaderPolicy::default(),
                &[],
                0,
                AccessibilityPreferences::none(),
            );
        }

        let stats = host.stats();
        assert_eq!(stats.outbound_dropped, 100);
        let lines = client.drain_lines();
        assert_eq!(lines.len(), 2);
        assert!(
            lines[0].contains(r#""kind":"hello""#),
            "hello evicted: {lines:?}"
        );
        assert!(
            lines[1].contains(r#""kind":"tree_snapshot""#),
            "tree_snapshot evicted: {lines:?}"
        );
        host.shutdown();
    }

    #[test]
    fn request_snapshot_echoes_request_id_and_unifies_nodes_and_mirror() {
        let mut b = A11yTreeBuilder::new();
        b.add_node(
            A11yNodeInfo::new(1, A11yRole::Group, Rect::new(0, 0, 40, 10)).with_name("Root"),
        );
        b.add_node(
            A11yNodeInfo::new(2, A11yRole::Button, Rect::new(0, 1, 10, 1))
                .with_name("Alpha")
                .with_parent(1),
        );
        b.add_node(
            A11yNodeInfo::new(3, A11yRole::Button, Rect::new(0, 2, 10, 1))
                .with_name("Beta")
                .with_parent(1),
        );
        b.set_root(1);
        let tree = b.build();
        let policy = ScreenReaderPolicy {
            max_mirror_nodes: 2,
            ..ScreenReaderPolicy::default()
        };
        // Pass reading order [3, 2, 1] so Beta & Alpha are selected ahead of Root.
        let packet = encode_tree_packet_with_request_id(
            "tree_snapshot",
            Some(777),
            5,
            &tree,
            &[3, 2, 1],
            None,
            policy,
            &[],
            0,
            0,
            AccessibilityPreferences::none(),
        );
        assert!(
            packet.contains(r#""request_id":"777""#),
            "missing request_id: {packet}"
        );
        assert!(
            packet.contains(r#""omitted_nodes":1"#),
            "expected 1 omitted node: {packet}"
        );
        let mirror_idx = packet.find(r#""mirror":["#).expect("mirror array");
        let mirror_part = &packet[mirror_idx..];
        assert!(
            mirror_part.contains("Beta"),
            "mirror must contain Beta: {mirror_part}"
        );
        assert!(
            mirror_part.contains("Alpha"),
            "mirror must contain Alpha: {mirror_part}"
        );
        assert!(
            !mirror_part.contains("Root"),
            "mirror must match capped nodes: {mirror_part}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn peer_uid_helper_rejects_mismatched_uid() {
        assert!(verify_peer_uid_matches(1000, 1000).is_ok());
        let err = verify_peer_uid_matches(1001, 1000).expect_err("mismatched UID must fail");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }
}
