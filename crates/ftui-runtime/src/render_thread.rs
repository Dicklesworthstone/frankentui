#![forbid(unsafe_code)]

//! Optional dedicated render/output thread (Mode B).
//!
//! When the `render-thread` feature is enabled, this module provides a
//! [`RenderThread`] that moves all terminal output onto a dedicated thread.
//! This solves the interleaving problem where background task logs and
//! tick-driven UI updates could collide, breaking inline mode invariants.
//!
//! The render thread enforces the **one-writer rule** by construction:
//! it is the only place bytes reach the terminal.
//!
//! # Coalescing Rules
//!
//! - **Render** messages are coalesced: if multiple buffers arrive before the
//!   thread processes them, only the latest buffer is presented.
//! - **Log** messages are never dropped, but are chunked to avoid starving
//!   the UI (at most `LOG_CHUNK_LIMIT` log messages per iteration).
//! - **Resize** and **SetMode** are applied immediately on the render thread.
//!
//! # Error Propagation
//!
//! IO errors from the render thread are sent back via a dedicated error
//! channel. The caller is responsible for polling [`RenderThread::check_error`]
//! to detect failures.

use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use web_time::Instant;

use crate::terminal_writer::{ScreenMode, TerminalWriter};
use ftui_backend::{BackendPresenter, DiffStrategy, PresentTimings};
use ftui_core::osc52::ClipboardSelection;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::diff::BufferDiff;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_render::sanitize::SanitizeMode;

/// Shared lock-free / lightweight telemetry mirrored from the background render
/// thread back to [`RenderThreadPresenter`].
#[derive(Default)]
struct RenderThreadShared {
    scroll_region_active: AtomicBool,
    telemetry: Mutex<RenderThreadTelemetry>,
}

#[derive(Default)]
struct RenderThreadTelemetry {
    last_diff_strategy: Option<DiffStrategy>,
    last_diff_elapsed: Option<Duration>,
    last_present_timings: Option<PresentTimings>,
}

/// Debug-printable wrapper around an evidence callback for [`OutMsg`].
#[derive(Clone)]
pub struct EvidenceCallback(pub Arc<dyn Fn(&str) + Send + Sync>);

impl fmt::Debug for EvidenceCallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("EvidenceCallback(..)")
    }
}

/// Maximum number of log messages processed per render-loop iteration.
///
/// This prevents log spam from indefinitely starving UI presents.
const LOG_CHUNK_LIMIT: usize = 64;

/// Channel capacity for the outbound message queue.
const CHANNEL_CAPACITY: usize = 256;
/// Timeout for render-thread shutdown joins.
const RENDER_THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
/// Poll interval while waiting for render-thread shutdown.
const RENDER_THREAD_JOIN_POLL: Duration = Duration::from_millis(1);
/// Timeout when waiting for synchronous `Flush` / `Suspend` acknowledgements.
const RENDER_THREAD_SYNC_TIMEOUT: Duration = Duration::from_secs(2);

/// Pending coalesced render payload waiting to be presented on the render thread.
struct PendingRender {
    buffer: Buffer,
    pool: Option<GraphemePool>,
    links: Option<LinkRegistry>,
    cursor: Option<(u16, u16)>,
    cursor_visible: bool,
    full_repaint: bool,
}

/// Queued log entry: `(raw bytes, sanitize policy, ensure logical line)`.
type QueuedLog = (Vec<u8>, SanitizeMode, bool);

/// Messages sent from the main thread to the render thread.
#[derive(Debug)]
pub enum OutMsg {
    /// Write a log chunk using an explicit terminal control policy.
    ///
    /// Use [`SanitizeMode::Strip`] for untrusted output. No newline is appended;
    /// invalid UTF-8 is replaced before the writer applies the selected policy.
    /// [`SanitizeMode::Raw`] permits terminal commands and requires trusted input.
    Log {
        bytes: Vec<u8>,
        mode: SanitizeMode,
    },
    /// Write a logical log line using [`BackendPresenter::write_log_line_with_mode`].
    LogLine {
        bytes: Vec<u8>,
        mode: SanitizeMode,
    },
    Render {
        buffer: Box<Buffer>,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    },
    /// Render a frame together with optional grapheme/hyperlink tables and a
    /// full-repaint hint (used by [`RenderThreadPresenter`]).
    RenderFrame {
        buffer: Box<Buffer>,
        pool: Option<Box<GraphemePool>>,
        links: Option<Box<LinkRegistry>>,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
        full_repaint: bool,
    },
    Resize {
        w: u16,
        h: u16,
    },
    /// Notify the writer of a live terminal resize before coalesced redraws.
    NotifyResize {
        w: u16,
        h: u16,
    },
    SetMode(ScreenMode),
    /// Update or clear the cached inline auto-measured UI height on the writer.
    SetAutoUiHeight(Option<u16>),
    /// Attach or detach a JSONL evidence callback on the writer.
    SetEvidenceWriter(Option<EvidenceCallback>),
    /// Enable or disable per-present timing instrumentation on the writer.
    SetTimingEnabled(bool),
    /// Emit an OSC 52 clipboard write on the render thread.
    Osc52Set {
        selection: ClipboardSelection,
        data: Vec<u8>,
    },
    /// Emit an OSC 52 clipboard query on the render thread.
    Osc52Query(ClipboardSelection),
    /// Drain queued logs/renders and flush the writer, notifying the caller.
    Flush(mpsc::SyncSender<io::Result<()>>),
    /// Drain queued logs and release terminal state for job-control suspend.
    Suspend(mpsc::SyncSender<io::Result<()>>),
    Shutdown,
}

pub struct RenderThread {
    sender: Option<mpsc::SyncSender<OutMsg>>,
    handle: Option<JoinHandle<()>>,
    error_rx: mpsc::Receiver<io::Error>,
}

impl RenderThread {
    pub fn start<W: Write + Send + 'static>(writer: TerminalWriter<W>) -> io::Result<Self> {
        Self::start_with_shared(writer, None)
    }

    fn start_with_shared<W: Write + Send + 'static>(
        writer: TerminalWriter<W>,
        shared: Option<Arc<RenderThreadShared>>,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<OutMsg>(CHANNEL_CAPACITY);
        let (err_tx, err_rx) = mpsc::sync_channel::<io::Error>(8);

        let handle = thread::Builder::new()
            .name("ftui-render".into())
            .spawn(move || {
                render_loop(writer, rx, err_tx, shared);
            })?;

        Ok(Self {
            sender: Some(tx),
            handle: Some(handle),
            error_rx: err_rx,
        })
    }

    pub fn send(&self, msg: OutMsg) -> Result<(), mpsc::SendError<OutMsg>> {
        match &self.sender {
            Some(sender) => sender.send(msg),
            None => Err(mpsc::SendError(msg)),
        }
    }

    pub fn try_send(&self, msg: OutMsg) -> Result<(), mpsc::TrySendError<OutMsg>> {
        match &self.sender {
            Some(sender) => sender.try_send(msg),
            None => Err(mpsc::TrySendError::Disconnected(msg)),
        }
    }

    pub fn check_error(&self) -> Option<io::Error> {
        self.error_rx.try_recv().ok()
    }

    pub fn shutdown(mut self) {
        self.shutdown_inner();
    }

    fn shutdown_inner(&mut self) {
        request_shutdown_and_disconnect(&mut self.sender);
        if let Some(handle) = self.handle.take() {
            join_render_thread_bounded(handle);
        }
    }
}

impl Drop for RenderThread {
    fn drop(&mut self) {
        self.shutdown_inner();
    }
}

/// Best-effort shutdown for the bounded outbound queue.
///
/// If the queue has capacity we enqueue a `Shutdown` message so the render loop
/// can observe an orderly stop. If the queue is full or already disconnected,
/// we still drop the sender immediately so the receiver will exit once it drains
/// any queued work instead of deadlocking the caller on a blocking send.
fn request_shutdown_and_disconnect(sender: &mut Option<mpsc::SyncSender<OutMsg>>) {
    let Some(sender) = sender.take() else {
        return;
    };

    let _ = sender.try_send(OutMsg::Shutdown);
}

fn join_render_thread_bounded(handle: JoinHandle<()>) {
    let start = std::time::Instant::now();
    while !handle.is_finished() {
        if start.elapsed() >= RENDER_THREAD_JOIN_TIMEOUT {
            detach_render_thread_join(handle);
            return;
        }
        thread::sleep(RENDER_THREAD_JOIN_POLL);
    }
    let _ = handle.join();
}

fn detach_render_thread_join(handle: JoinHandle<()>) {
    let _ = thread::Builder::new()
        .name("ftui-render-detached-join".into())
        .spawn(move || {
            let _ = handle.join();
        });
}

fn sync_shared_state<W: Write>(
    writer: &mut TerminalWriter<W>,
    shared: Option<&RenderThreadShared>,
    capture_present_telemetry: bool,
) {
    let Some(shared) = shared else {
        return;
    };
    shared
        .scroll_region_active
        .store(writer.scroll_region_active(), Ordering::Release);
    if capture_present_telemetry {
        let diff_strategy = writer.last_diff_strategy();
        let timings = writer.take_last_present_timings();
        let diff_elapsed = timings.map(|t| Duration::from_micros(t.diff_us));
        if let Ok(mut guard) = shared.telemetry.lock() {
            guard.last_diff_strategy = diff_strategy;
            if let Some(elapsed) = diff_elapsed {
                guard.last_diff_elapsed = Some(elapsed);
            }
            if let Some(t) = timings {
                guard.last_present_timings = Some(t);
            }
        }
    }
}

fn present_pending<W: Write>(
    writer: &mut TerminalWriter<W>,
    pending: &mut PendingRender,
    shared: Option<&RenderThreadShared>,
) -> io::Result<()> {
    if let Some(pool) = pending.pool.take() {
        *writer.pool_mut() = pool;
    }
    if let Some(links) = pending.links.take() {
        *writer.links_mut() = links;
    }
    if pending.full_repaint {
        writer.invalidate_diff_baseline();
        pending.full_repaint = false;
    }
    let result = writer.present_ui(&pending.buffer, pending.cursor, pending.cursor_visible);
    sync_shared_state(writer, shared, result.is_ok());
    result
}

fn write_log_entry<W: Write>(
    writer: &mut TerminalWriter<W>,
    log_bytes: &[u8],
    mode: SanitizeMode,
    logical_line: bool,
) -> io::Result<()> {
    let text = String::from_utf8_lossy(log_bytes);
    if logical_line {
        writer.write_log_line_with_mode(&text, mode)
    } else {
        writer.write_log_with_mode(&text, mode)
    }
}

fn render_loop<W: Write + Send>(
    mut writer: TerminalWriter<W>,
    rx: mpsc::Receiver<OutMsg>,
    err_tx: mpsc::SyncSender<io::Error>,
    shared: Option<Arc<RenderThreadShared>>,
) {
    let mut loop_count: u64 = 0;
    // Reuse buffer to avoid allocation churn in the hot loop
    let mut logs: Vec<QueuedLog> = Vec::with_capacity(LOG_CHUNK_LIMIT * 4);
    let mut last_render_time = Instant::now();
    sync_shared_state(&mut writer, shared.as_deref(), false);

    loop {
        loop_count += 1;
        let first = match rx.recv() {
            Ok(msg) => msg,
            Err(_) => {
                let _ = writer.flush();
                return;
            }
        };

        logs.clear();
        let mut latest_render: Option<PendingRender> = None;
        let mut shutdown = false;

        let mut io_failed = false;
        process_msg_with_shared(
            first,
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
            shared.as_deref(),
        );
        if io_failed {
            return;
        }

        if !shutdown {
            while let Ok(msg) = rx.try_recv() {
                process_msg_with_shared(
                    msg,
                    &mut logs,
                    &mut latest_render,
                    &mut writer,
                    &mut shutdown,
                    &err_tx,
                    &mut io_failed,
                    shared.as_deref(),
                );
                if io_failed {
                    return;
                }
                if shutdown {
                    break;
                }
            }
        }

        // Processing Logic:
        // 1. If we have logs, write them in chunks.
        // 2. After each chunk, if we have a render, present it.
        //    This ensures the UI is updated periodically during heavy logging.
        // 3. If we have no logs but have a render, present it.

        if logs.is_empty() {
            if let Some(pending) = latest_render.as_mut() {
                if let Err(e) = present_pending(&mut writer, pending, shared.as_deref()) {
                    let _ = err_tx.try_send(e);
                    return;
                }
                last_render_time = Instant::now();
            }
        } else {
            let chunks_len = logs.chunks(LOG_CHUNK_LIMIT).len();
            for (i, chunk) in logs.chunks(LOG_CHUNK_LIMIT).enumerate() {
                let is_last_chunk = i == chunks_len - 1;

                // Write chunk
                for (log_bytes, mode, logical_line) in chunk {
                    if let Err(e) = write_log_entry(&mut writer, log_bytes, *mode, *logical_line) {
                        let _ = err_tx.try_send(e);
                        return;
                    }
                }

                // Interleaved render (throttled)
                // Only render if sufficient time has passed (e.g. 33ms for ~30fps) to avoid
                // thrashing the terminal with Clear/Draw cycles when logs invalidate the UI state.
                // Always render on the last chunk to ensure final consistency.
                let now = Instant::now();
                let should_render = is_last_chunk
                    || now.saturating_duration_since(last_render_time).as_millis() >= 33;

                if should_render && let Some(pending) = latest_render.as_mut() {
                    if let Err(e) = present_pending(&mut writer, pending, shared.as_deref()) {
                        let _ = err_tx.try_send(e);
                        return;
                    }
                    last_render_time = now;
                }
            }
        }

        // The channel is drained. Overlay log lines batched by the writer
        // reach the terminal at a present; with no frame in this batch, flush
        // them now instead of holding them until the next message. Lines that
        // arrive together are still streamed together.
        if !shutdown
            && latest_render.is_none()
            && writer.has_pending_logs()
            && let Err(e) = writer.flush()
        {
            let _ = err_tx.try_send(e);
            return;
        }

        // Periodic grapheme pool GC
        if loop_count.is_multiple_of(1000) {
            writer.gc(latest_render.as_ref().map(|pending| &pending.buffer));
        }

        if shutdown {
            let _ = writer.flush();
            return;
        }
    }
}

fn flush_queued_logs<W: Write>(
    logs: &mut Vec<QueuedLog>,
    writer: &mut TerminalWriter<W>,
) -> io::Result<()> {
    for (log_bytes, mode, logical_line) in logs.drain(..) {
        write_log_entry(writer, &log_bytes, mode, logical_line)?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn process_msg<W: Write>(
    msg: OutMsg,
    logs: &mut Vec<QueuedLog>,
    latest_render: &mut Option<PendingRender>,
    writer: &mut TerminalWriter<W>,
    shutdown: &mut bool,
    err_tx: &mpsc::SyncSender<io::Error>,
    io_failed: &mut bool,
) {
    process_msg_with_shared(
        msg,
        logs,
        latest_render,
        writer,
        shutdown,
        err_tx,
        io_failed,
        None,
    );
}

#[allow(clippy::too_many_arguments)]
fn process_msg_with_shared<W: Write>(
    msg: OutMsg,
    logs: &mut Vec<QueuedLog>,
    latest_render: &mut Option<PendingRender>,
    writer: &mut TerminalWriter<W>,
    shutdown: &mut bool,
    err_tx: &mpsc::SyncSender<io::Error>,
    io_failed: &mut bool,
    shared: Option<&RenderThreadShared>,
) {
    match msg {
        OutMsg::Log { bytes, mode } => {
            logs.push((bytes, mode, false));
        }
        OutMsg::LogLine { bytes, mode } => {
            logs.push((bytes, mode, true));
        }
        OutMsg::Render {
            buffer,
            cursor,
            cursor_visible,
        } => {
            let prev_full_repaint = latest_render
                .as_ref()
                .is_some_and(|pending| pending.full_repaint);
            *latest_render = Some(PendingRender {
                buffer: *buffer,
                pool: None,
                links: None,
                cursor,
                cursor_visible,
                full_repaint: prev_full_repaint,
            });
        }
        OutMsg::RenderFrame {
            buffer,
            pool,
            links,
            cursor,
            cursor_visible,
            full_repaint,
        } => {
            let prev_full_repaint = latest_render
                .as_ref()
                .is_some_and(|pending| pending.full_repaint);
            *latest_render = Some(PendingRender {
                buffer: *buffer,
                pool: pool.map(|p| *p),
                links: links.map(|l| *l),
                cursor,
                cursor_visible,
                full_repaint: full_repaint || prev_full_repaint,
            });
        }
        OutMsg::Resize { w, h } => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if latest_render
                .as_ref()
                .is_some_and(|pending| pending.buffer.width() != w || pending.buffer.height() != h)
            {
                *latest_render = None;
            }
            writer.set_size(w, h);
            sync_shared_state(writer, shared, false);
        }
        OutMsg::NotifyResize { w, h } => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            writer.notify_resize(w, h);
            sync_shared_state(writer, shared, false);
        }
        OutMsg::SetMode(mode) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if writer.screen_mode() != mode {
                *latest_render = None;
            }
            writer.set_screen_mode(mode);
            sync_shared_state(writer, shared, false);
            tracing::info!(
                target: crate::telemetry_schema::TARGET_RUNTIME,
                ?mode,
                "render thread updated screen mode"
            );
        }
        OutMsg::SetAutoUiHeight(height) => {
            match height {
                Some(h) => writer.set_auto_ui_height(h),
                None => writer.clear_auto_ui_height(),
            }
            sync_shared_state(writer, shared, false);
        }
        OutMsg::SetEvidenceWriter(cb) => {
            writer.set_evidence_callback(cb.map(|wrapper| wrapper.0));
        }
        OutMsg::SetTimingEnabled(enabled) => {
            writer.set_timing_enabled(enabled);
        }
        OutMsg::Osc52Set { selection, data } => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if let Err(e) = writer.write_osc52_set(selection, &data) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
            }
        }
        OutMsg::Osc52Query(selection) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if let Err(e) = writer.write_osc52_query(selection) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
            }
        }
        OutMsg::Flush(ack) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if let Some(mut pending) = latest_render.take()
                && let Err(e) = present_pending(writer, &mut pending, shared)
            {
                let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            match writer.flush() {
                Ok(()) => {
                    let _ = ack.try_send(Ok(()));
                }
                Err(e) => {
                    let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                    let _ = err_tx.try_send(e);
                    *io_failed = true;
                }
            }
        }
        OutMsg::Suspend(ack) => {
            let log_err = flush_queued_logs(logs, writer).err();
            *latest_render = None;
            // Always release terminal state best-effort before SIGTSTP even if
            // queued logs failed, matching TerminalPresenter::suspend().
            writer.release_for_suspend();
            sync_shared_state(writer, shared, false);
            if let Some(e) = log_err {
                let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                let _ = err_tx.try_send(e);
                *io_failed = true;
            } else {
                let _ = ack.try_send(Ok(()));
            }
        }
        OutMsg::Shutdown => {
            *shutdown = true;
        }
    }
}

/// [`BackendPresenter`] adapter that drives terminal output through a dedicated
/// [`RenderThread`] (Mode B).
///
/// Use with [`crate::Program::with_event_source`],
/// [`crate::ProgramConfig::with_render_thread`], or
/// [`crate::AppBuilder::with_render_thread`] to offload ANSI diff emission,
/// log sanitization, and stdout flushes to the background `ftui-render` thread
/// while preserving the one-writer invariant.
pub struct RenderThreadPresenter {
    thread: Option<RenderThread>,
    shared: Arc<RenderThreadShared>,
    capabilities: TerminalCapabilities,
    screen_mode: ScreenMode,
    width: u16,
    height: u16,
    auto_ui_height: Option<u16>,
    pool: GraphemePool,
    links: LinkRegistry,
    last_presented: Option<Buffer>,
    had_remote_links: bool,
    cursor_visible: bool,
}

impl RenderThreadPresenter {
    /// Start a dedicated render thread owning `writer` and return a
    /// [`BackendPresenter`] forwarding frames, logs, and control messages to it.
    pub fn start<W: Write + Send + 'static>(writer: TerminalWriter<W>) -> io::Result<Self> {
        let capabilities = *writer.capabilities();
        let screen_mode = writer.screen_mode();
        let width = writer.width();
        let height = writer.height();
        let auto_ui_height = writer.auto_ui_height();
        let cursor_visible = writer.cursor_visible();
        let shared = Arc::new(RenderThreadShared::default());
        shared
            .scroll_region_active
            .store(writer.scroll_region_active(), Ordering::Release);
        let thread = RenderThread::start_with_shared(writer, Some(Arc::clone(&shared)))?;
        Ok(Self {
            thread: Some(thread),
            shared,
            capabilities,
            screen_mode,
            width,
            height,
            auto_ui_height,
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            last_presented: None,
            had_remote_links: false,
            cursor_visible,
        })
    }

    /// Poll for an asynchronous I/O error reported by the background render thread.
    #[must_use]
    pub fn check_error(&self) -> Option<io::Error> {
        self.thread.as_ref().and_then(RenderThread::check_error)
    }

    fn send_msg(&mut self, msg: OutMsg) -> io::Result<()> {
        if let Some(err) = self.check_error() {
            return Err(err);
        }
        let Some(ref thread) = self.thread else {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "render thread has already shut down",
            ));
        };
        if thread.send(msg).is_err() {
            if let Some(err) = thread.check_error() {
                return Err(err);
            }
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "render thread disconnected",
            ));
        }
        Ok(())
    }

    fn send_sync(
        &mut self,
        make_msg: impl FnOnce(mpsc::SyncSender<io::Result<()>>) -> OutMsg,
    ) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send_msg(make_msg(tx))?;
        match rx.recv_timeout(RENDER_THREAD_SYNC_TIMEOUT) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "timed out waiting for render thread acknowledgement",
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                if let Some(err) = self.check_error() {
                    Err(err)
                } else {
                    Err(io::Error::new(
                        io::ErrorKind::BrokenPipe,
                        "render thread exited before acknowledging sync request",
                    ))
                }
            }
        }
    }

    fn take_links_payload(&mut self) -> Option<Box<LinkRegistry>> {
        if !self.links.is_empty() {
            self.had_remote_links = true;
            Some(Box::new(self.links.clone()))
        } else if self.had_remote_links {
            // Transitioning from non-empty -> empty links must clear the render
            // thread's LinkRegistry so stale link IDs are not retained.
            self.had_remote_links = false;
            Some(Box::new(self.links.clone()))
        } else {
            None
        }
    }
}

impl Drop for RenderThreadPresenter {
    fn drop(&mut self) {
        if let Some(thread) = self.thread.take() {
            thread.shutdown();
        }
    }
}

impl BackendPresenter for RenderThreadPresenter {
    type Error = io::Error;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.capabilities
    }

    fn write_log(&mut self, text: &str) -> Result<(), Self::Error> {
        self.send_msg(OutMsg::Log {
            bytes: text.as_bytes().to_vec(),
            mode: SanitizeMode::Strip,
        })
    }

    fn write_log_line_with_mode(
        &mut self,
        text: &str,
        mode: SanitizeMode,
    ) -> Result<(), Self::Error> {
        self.send_msg(OutMsg::LogLine {
            bytes: text.as_bytes().to_vec(),
            mode,
        })
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        _diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        let pool = (!self.pool.is_empty()).then(|| Box::new(self.pool.clone()));
        let links = self.take_links_payload();
        let cursor_visible = self.cursor_visible;
        let cloned = buf.clone();
        self.last_presented = Some(cloned.clone());
        self.send_msg(OutMsg::RenderFrame {
            buffer: Box::new(cloned),
            pool,
            links,
            cursor: None,
            cursor_visible,
            full_repaint: full_repaint_hint,
        })
    }

    fn present_ui_owned(
        &mut self,
        buf: Buffer,
        cursor: Option<(u16, u16)>,
        cursor_visible: bool,
    ) -> Result<(), Self::Error> {
        self.cursor_visible = cursor_visible;
        let pool = (!self.pool.is_empty()).then(|| Box::new(self.pool.clone()));
        let links = self.take_links_payload();
        self.last_presented = Some(buf.clone());
        self.send_msg(OutMsg::RenderFrame {
            buffer: Box::new(buf),
            pool,
            links,
            cursor,
            cursor_visible,
            full_repaint: false,
        })
    }

    fn gc(&mut self) {
        if let Some(ref prev) = self.last_presented {
            self.pool.gc(&[prev]);
        } else {
            self.pool.gc(&[]);
        }
    }

    fn notify_resize(&mut self, cols: u16, rows: u16) {
        let _ = self.send_msg(OutMsg::NotifyResize { w: cols, h: rows });
    }

    fn scroll_region_active(&self) -> bool {
        self.shared.scroll_region_active.load(Ordering::Acquire)
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.width = cols;
        self.height = rows;
        self.auto_ui_height = None;
        self.last_presented = None;
        let _ = self.send_msg(OutMsg::Resize { w: cols, h: rows });
    }

    fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    fn set_screen_mode(&mut self, mode: ScreenMode) {
        if self.screen_mode != mode {
            self.auto_ui_height = None;
            self.last_presented = None;
        }
        self.screen_mode = mode;
        let _ = self.send_msg(OutMsg::SetMode(mode));
    }

    fn set_evidence_writer(&mut self, w: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        let _ = self.send_msg(OutMsg::SetEvidenceWriter(w.map(EvidenceCallback)));
    }

    fn last_diff_strategy(&self) -> Option<DiffStrategy> {
        self.shared
            .telemetry
            .lock()
            .ok()
            .and_then(|g| g.last_diff_strategy)
    }

    fn last_diff_elapsed(&self) -> Option<Duration> {
        self.shared
            .telemetry
            .lock()
            .ok()
            .and_then(|g| g.last_diff_elapsed)
    }

    fn begin_shutdown(&mut self) -> Result<(), Self::Error> {
        let flush_result = if self.thread.is_some() {
            self.send_sync(OutMsg::Flush)
        } else {
            Ok(())
        };
        if let Some(thread) = self.thread.take() {
            thread.shutdown();
        }
        flush_result
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.send_sync(OutMsg::Flush)
    }

    fn suspend(&mut self) -> Result<(), Self::Error> {
        self.last_presented = None;
        self.send_sync(OutMsg::Suspend)
    }

    fn begin_link_frame(&mut self) {
        if let Some(ref prev) = self.last_presented {
            self.links.begin_frame(&[prev]);
        } else {
            self.links.begin_frame(&[]);
        }
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    fn inline_auto_bounds(&self) -> Option<(u16, u16)> {
        match self.screen_mode {
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                let min = min_height.min(max_height);
                let max = min_height.max(max_height);
                Some((min.min(self.height), max.min(self.height)))
            }
            _ => None,
        }
    }

    fn auto_ui_height(&self) -> Option<u16> {
        match self.screen_mode {
            ScreenMode::InlineAuto { .. } => self.auto_ui_height,
            _ => None,
        }
    }

    fn render_height_hint(&self) -> u16 {
        match self.screen_mode {
            ScreenMode::AltScreen => self.height,
            ScreenMode::Inline { ui_height } => ui_height.min(self.height),
            ScreenMode::InlineAuto {
                min_height,
                max_height,
            } => {
                let raw_min = min_height.min(max_height);
                let raw_max = min_height.max(max_height);
                let max = raw_max.min(self.height);
                let min = raw_min.min(max);
                if let Some(current) = self.auto_ui_height {
                    current.clamp(min, max).min(self.height).max(min)
                } else {
                    max.max(min)
                }
            }
        }
    }

    fn set_auto_ui_height(&mut self, height: u16) {
        if let Some((min, max)) = self.inline_auto_bounds() {
            let clamped = height.clamp(min, max);
            self.auto_ui_height = Some(clamped);
            let _ = self.send_msg(OutMsg::SetAutoUiHeight(Some(clamped)));
        }
    }

    fn clear_auto_ui_height(&mut self) {
        self.auto_ui_height = None;
        let _ = self.send_msg(OutMsg::SetAutoUiHeight(None));
    }

    fn take_last_present_timings(&mut self) -> Option<PresentTimings> {
        self.shared
            .telemetry
            .lock()
            .ok()
            .and_then(|mut g| g.last_present_timings.take())
    }

    fn estimate_memory_usage(&self) -> usize {
        self.pool.capacity() * 32 + self.links.estimate_memory()
    }

    fn write_osc52_set(
        &mut self,
        selection: ClipboardSelection,
        data: &[u8],
    ) -> Result<(), Self::Error> {
        self.send_msg(OutMsg::Osc52Set {
            selection,
            data: data.to_vec(),
        })
    }

    fn write_osc52_query(&mut self, selection: ClipboardSelection) -> Result<(), Self::Error> {
        self.send_msg(OutMsg::Osc52Query(selection))
    }

    fn set_timing_enabled(&mut self, enabled: bool) {
        let _ = self.send_msg(OutMsg::SetTimingEnabled(enabled));
    }

    fn set_hyperlink_limit(&mut self, limit: usize) {
        self.links = LinkRegistry::with_frame_limit(limit);
        self.last_presented = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_core::terminal_capabilities::TerminalCapabilities;
    use ftui_render::cell::Cell;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, mpsc};
    use std::time::Duration;

    #[derive(Clone)]
    struct TestWriter {
        inner: Arc<Mutex<Vec<u8>>>,
    }

    impl TestWriter {
        fn new() -> Self {
            Self {
                inner: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn output(&self) -> Vec<u8> {
            self.inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clone()
        }
    }

    impl Write for TestWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.inner
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .write(buf)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn test_writer() -> (TerminalWriter<TestWriter>, TestWriter) {
        let tw = TestWriter::new();
        let writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::Inline { ui_height: 5 },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        (writer, tw)
    }

    #[test]
    fn start_and_shutdown() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        rt.shutdown();
    }

    #[test]
    fn send_log_is_written() {
        let (writer, tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();

        rt.send(OutMsg::Log {
            bytes: b"hello world\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();
        std::thread::sleep(Duration::from_millis(50));
        rt.shutdown();

        let raw = tw.output();
        let output = String::from_utf8_lossy(&raw);
        assert!(output.contains("hello world"));
    }

    #[test]
    fn mixed_log_modes_preserve_fifo_and_filter_controls() {
        let (writer, tw) = test_writer();
        let mut rt = RenderThread::start(writer).unwrap();
        let raw_payload = "RAW:\x1b[34mblue\x1b]0;raw-title\x07\x1b[1J\x1b[?2026h:done\x1b[0m";
        for (text, mode) in [
            (
                "STRIP:\x1b[31mred\x1b[0m\x1b]0;strip-title\x07\x1b[2J\x1b[?1049h:done",
                SanitizeMode::Strip,
            ),
            (
                "SGR:\x1b[32mgreen\x1b]0;sgr-title\x07\x1b[3J\x1b[?2004h:done",
                SanitizeMode::SgrOnly,
            ),
            ("PLAIN:after", SanitizeMode::Strip),
            (raw_payload, SanitizeMode::Raw),
        ] {
            rt.send(OutMsg::Log {
                bytes: text.as_bytes().to_vec(),
                mode,
            })
            .unwrap();
        }
        rt.send(OutMsg::Shutdown).unwrap();
        rt.handle.take().unwrap().join().unwrap();
        assert!(rt.check_error().is_none());

        let output = String::from_utf8(tw.output()).unwrap();
        let positions = ["STRIP:", "SGR:", "PLAIN:", "RAW:"].map(|marker| {
            assert_eq!(output.matches(marker).count(), 1, "marker {marker:?}");
            output.find(marker).unwrap()
        });
        assert!(positions.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(output.contains("STRIP:red:done"));
        for forbidden in ["\x1b[31m", "strip-title", "\x1b[2J", "\x1b[?1049h"] {
            assert!(!output.contains(forbidden), "strip leaked {forbidden:?}");
        }
        // G48 transport framing: messages without a newline continue one open
        // line (no per-message ESC 7 / ESC 8).
        assert!(output.contains("SGR:\x1b[32mgreen:done\x1b[0mPLAIN:after"));
        for forbidden in ["sgr-title", "\x1b[3J", "\x1b[?2004h"] {
            assert!(!output.contains(forbidden), "SGR leaked {forbidden:?}");
        }
        assert!(output.contains("PLAIN:after"));
        assert!(output.contains(raw_payload), "raw requires explicit opt-in");
    }

    #[test]
    fn raw_log_chunks_preserve_line_endings_without_appending_and_decode_lossily() {
        let (writer, tw) = test_writer();
        let mut rt = RenderThread::start(writer).unwrap();
        rt.send(OutMsg::Log {
            bytes: b"RAWCHUNK:one\r\ntwo\nbad:\xff:end".to_vec(),
            mode: SanitizeMode::Raw,
        })
        .unwrap();
        rt.send(OutMsg::Shutdown).unwrap();
        rt.handle.take().unwrap().join().unwrap();
        assert!(rt.check_error().is_none());

        let output = String::from_utf8(tw.output()).unwrap();
        // G48 transport framing: complete lines end with CR LF, and the
        // trailing text stays open (no line break after it, no ESC 8).
        assert!(output.contains("RAWCHUNK:one\r\ntwo\r\n"), "{output:?}");
        let open = output.find("bad:\u{fffd}:end").expect("open text");
        assert!(!output[open..].contains(['\r', '\n']), "{output:?}");
        assert!(!output.contains("\r\r\n"));
    }

    #[test]
    fn log_only_batch_reaches_the_terminal_without_a_render() {
        // G48: a log with no frame after it must not wait for a later
        // Render, Resize, SetMode or Shutdown message.
        let (writer, tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        rt.send(OutMsg::Log {
            bytes: b"held-line\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5) * ftui_core::cx::test_time_scale();
        while !String::from_utf8_lossy(&tw.output()).contains("held-line") {
            assert!(
                Instant::now() < deadline,
                "a log-only batch was held back with no frame to present"
            );
            std::thread::sleep(Duration::from_millis(5));
        }
        rt.shutdown();
        let output = String::from_utf8_lossy(&tw.output()).into_owned();
        assert_eq!(output.matches("held-line").count(), 1);
    }

    #[test]
    fn interleaved_logs_and_renders() {
        let (mut writer, tw) = test_writer();
        writer.set_size(10, 10);
        let rt = RenderThread::start(writer).unwrap();

        // Send enough logs to force chunking (> 64)
        // plus a render in between
        let mut logs = Vec::new();
        for i in 0..100 {
            logs.push(OutMsg::Log {
                bytes: format!("log-{i}\n").into_bytes(),
                mode: SanitizeMode::Strip,
            });
        }

        let mut buf = Buffer::new(10, 5);
        buf.set_raw(0, 0, Cell::from_char('X'));

        // Send logs, then render
        // Note: channel is FIFO. render loop drains ALL.
        // It will see 100 logs + 1 render (if we send render last).
        // Since we want to test interleaving logic, we rely on the loop's
        // behavior of processing the batch.

        for msg in logs {
            rt.send(msg).unwrap();
        }
        rt.send(OutMsg::Render {
            buffer: Box::new(buf),
            cursor: None,
            cursor_visible: true,
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(200));
        rt.shutdown();

        let raw = tw.output();
        let output = String::from_utf8_lossy(&raw);

        // Verify logs are present
        assert!(output.contains("log-0"));
        assert!(output.contains("log-99"));

        // Verify render occurred (X is present)
        // With corrected logic, X should appear after first chunk(64),
        // and potentially again after last chunk (100-64=36).
        assert!(output.contains('X'));
    }

    #[test]
    fn constants_have_expected_values() {
        assert_eq!(LOG_CHUNK_LIMIT, 64);
        assert_eq!(CHANNEL_CAPACITY, 256);
    }

    #[test]
    fn check_error_none_when_clean() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn try_send_succeeds() {
        let (writer, tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();

        assert!(
            rt.try_send(OutMsg::Log {
                bytes: b"try-send-test\n".to_vec(),
                mode: SanitizeMode::Strip,
            })
            .is_ok()
        );
        std::thread::sleep(Duration::from_millis(50));
        rt.shutdown();

        let bytes = tw.output();
        let output = String::from_utf8_lossy(&bytes);
        assert!(output.contains("try-send-test"));
    }

    #[test]
    fn drop_triggers_shutdown() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        // Drop without explicit shutdown should not hang
        drop(rt);
    }

    #[test]
    fn render_coalescing_uses_latest() {
        let (mut writer, tw) = test_writer();
        writer.set_size(10, 5);
        let rt = RenderThread::start(writer).unwrap();

        // Send two renders in quick succession: first with 'A', second with 'Z'
        let mut buf_a = Buffer::new(10, 5);
        buf_a.set_raw(0, 0, Cell::from_char('A'));
        let mut buf_z = Buffer::new(10, 5);
        buf_z.set_raw(0, 0, Cell::from_char('Z'));

        rt.send(OutMsg::Render {
            buffer: Box::new(buf_a),
            cursor: None,
            cursor_visible: true,
        })
        .unwrap();
        rt.send(OutMsg::Render {
            buffer: Box::new(buf_z),
            cursor: None,
            cursor_visible: true,
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(100));
        rt.shutdown();

        let bytes = tw.output();
        let output = String::from_utf8_lossy(&bytes);
        // The latest render (Z) must appear
        assert!(output.contains('Z'));
    }

    #[test]
    fn resize_message_processed() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        // Resize should not cause errors
        rt.send(OutMsg::Resize { w: 120, h: 40 }).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn set_mode_message_processed() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();
        rt.send(OutMsg::SetMode(ScreenMode::AltScreen)).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn multiple_logs_all_written() {
        let (writer, tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();

        for i in 0..10 {
            rt.send(OutMsg::Log {
                bytes: format!("msg-{i}\n").into_bytes(),
                mode: SanitizeMode::Strip,
            })
            .unwrap();
        }
        std::thread::sleep(Duration::from_millis(100));
        rt.shutdown();

        let bytes = tw.output();
        let output = String::from_utf8_lossy(&bytes);
        for i in 0..10 {
            assert!(output.contains(&format!("msg-{i}")), "missing msg-{i}");
        }
    }

    #[test]
    fn outmsg_debug_format() {
        let log = OutMsg::Log {
            bytes: b"hi".to_vec(),
            mode: SanitizeMode::Strip,
        };
        let dbg = format!("{log:?}");
        assert!(dbg.contains("Log"));

        let render = OutMsg::Render {
            buffer: Box::new(Buffer::new(1, 1)),
            cursor: Some((0, 0)),
            cursor_visible: false,
        };
        let dbg = format!("{render:?}");
        assert!(dbg.contains("Render"));

        let resize = OutMsg::Resize { w: 80, h: 24 };
        let dbg = format!("{resize:?}");
        assert!(dbg.contains("Resize"));

        let shutdown = OutMsg::Shutdown;
        let dbg = format!("{shutdown:?}");
        assert!(dbg.contains("Shutdown"));
    }

    #[test]
    fn send_after_shutdown_returns_err() {
        let (writer, _tw) = test_writer();
        let mut rt = RenderThread::start(writer).unwrap();
        request_shutdown_and_disconnect(&mut rt.sender);
        // Wait for render thread to exit
        std::thread::sleep(Duration::from_millis(100));
        // Now sending should fail (disconnected)
        let result = rt.send(OutMsg::Log {
            bytes: b"late\n".to_vec(),
            mode: SanitizeMode::Strip,
        });
        assert!(result.is_err());
    }

    #[test]
    fn set_mode_debug_format() {
        let msg = OutMsg::SetMode(ScreenMode::AltScreen);
        let dbg = format!("{msg:?}");
        assert!(dbg.contains("SetMode"));
    }

    #[test]
    fn render_with_cursor_position() {
        let (mut writer, tw) = test_writer();
        writer.set_size(10, 5);
        let rt = RenderThread::start(writer).unwrap();

        let buf = Buffer::new(10, 5);
        rt.send(OutMsg::Render {
            buffer: Box::new(buf),
            cursor: Some((3, 2)),
            cursor_visible: true,
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(50));
        assert!(rt.check_error().is_none());
        rt.shutdown();

        let bytes = tw.output();
        assert!(!bytes.is_empty());
    }

    #[test]
    fn render_with_hidden_cursor() {
        let (mut writer, _tw) = test_writer();
        writer.set_size(10, 5);
        let rt = RenderThread::start(writer).unwrap();

        let buf = Buffer::new(10, 5);
        rt.send(OutMsg::Render {
            buffer: Box::new(buf),
            cursor: None,
            cursor_visible: false,
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(50));
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn rapid_resize_messages() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();

        for size in [(80, 24), (120, 40), (40, 10), (200, 60)] {
            rt.send(OutMsg::Resize {
                w: size.0,
                h: size.1,
            })
            .unwrap();
        }

        std::thread::sleep(Duration::from_millis(50));
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn sequential_log_send_no_panic() {
        let (writer, _tw) = test_writer();
        let rt = RenderThread::start(writer).unwrap();

        // Rapidly send different message types in sequence
        rt.send(OutMsg::Log {
            bytes: b"line-1\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();
        rt.send(OutMsg::Resize { w: 20, h: 10 }).unwrap();
        rt.send(OutMsg::Log {
            bytes: b"line-2\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();
        rt.send(OutMsg::SetMode(ScreenMode::AltScreen)).unwrap();
        rt.send(OutMsg::Log {
            bytes: b"line-3\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();

        std::thread::sleep(Duration::from_millis(100));
        assert!(rt.check_error().is_none());
        rt.shutdown();
    }

    #[test]
    fn shutdown_helper_enqueues_shutdown_when_channel_has_capacity() {
        let (tx, rx) = mpsc::sync_channel::<OutMsg>(1);
        let mut sender = Some(tx);

        request_shutdown_and_disconnect(&mut sender);

        assert!(sender.is_none());
        assert!(matches!(rx.recv().unwrap(), OutMsg::Shutdown));
        assert!(
            rx.recv().is_err(),
            "sender should be disconnected after shutdown"
        );
    }

    #[test]
    fn shutdown_helper_disconnects_without_blocking_when_channel_is_full() {
        let (tx, rx) = mpsc::sync_channel::<OutMsg>(1);
        tx.send(OutMsg::Log {
            bytes: b"queued".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();
        let mut sender = Some(tx);

        request_shutdown_and_disconnect(&mut sender);

        assert!(sender.is_none());
        assert!(matches!(
            rx.recv().unwrap(),
            OutMsg::Log { bytes, mode: SanitizeMode::Strip } if bytes == b"queued".to_vec()
        ));
        assert!(
            rx.recv().is_err(),
            "full-channel shutdown fallback should disconnect once queued work drains"
        );
    }

    #[derive(Clone)]
    struct BlockingWriter {
        entered_tx: Arc<Mutex<Option<mpsc::Sender<()>>>>,
        released: Arc<(Mutex<bool>, Condvar)>,
        sent_entered: Arc<AtomicBool>,
    }

    impl Write for BlockingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if !self.sent_entered.swap(true, Ordering::SeqCst)
                && let Some(tx) = self
                    .entered_tx
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .take()
            {
                let _ = tx.send(());
            }

            let (released_lock, released_ready) = &*self.released;
            let mut released = released_lock
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while !*released {
                released = released_ready
                    .wait(released)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn shutdown_does_not_block_when_writer_is_stuck() {
        let (entered_tx, entered_rx) = mpsc::channel();
        let released = Arc::new((Mutex::new(false), Condvar::new()));
        let writer = BlockingWriter {
            entered_tx: Arc::new(Mutex::new(Some(entered_tx))),
            released: Arc::clone(&released),
            sent_entered: Arc::new(AtomicBool::new(false)),
        };
        let writer = TerminalWriter::new(
            writer,
            ScreenMode::Inline { ui_height: 5 },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        let rt = RenderThread::start(writer).unwrap();
        rt.send(OutMsg::Log {
            bytes: b"blocked\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .unwrap();

        assert!(
            entered_rx.recv_timeout(Duration::from_secs(1)).is_ok(),
            "render thread should enter the blocking writer"
        );

        // shutdown() gives up on the stuck writer after
        // RENDER_THREAD_JOIN_TIMEOUT (250 ms); without that it would block
        // until the writer is released below, i.e. forever. The 5 s bound is
        // a hang guard with room for a loaded runner (G04.2).
        let started = std::time::Instant::now();
        rt.shutdown();
        let elapsed = started.elapsed();
        assert!(
            elapsed < Duration::from_secs(5) * ftui_core::cx::test_time_scale(),
            "render-thread shutdown should not block on a stuck writer: {elapsed:?}"
        );

        let (released_lock, released_ready) = &*released;
        let mut released = released_lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *released = true;
        released_ready.notify_all();
    }

    #[test]
    fn set_mode_updates_writer_and_invalidates_stale_render_on_resize() {
        let (mut writer, _tw) = test_writer();
        writer.set_size(20, 10);
        let mut logs = Vec::new();
        let mut latest_render = None;
        let mut shutdown = false;
        let mut io_failed = false;
        let (err_tx, _err_rx) = mpsc::sync_channel(4);

        let mut old_buf = Buffer::new(20, 10);
        old_buf.set(0, 0, Cell::from_char('A'));
        process_msg(
            OutMsg::Render {
                buffer: Box::new(old_buf),
                cursor: None,
                cursor_visible: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(latest_render.is_some());

        // Resize to 40x15 must drop the stale 20x10 pending render and update writer dimensions.
        process_msg(
            OutMsg::Resize { w: 40, h: 15 },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(latest_render.is_none());
        assert_eq!((writer.width(), writer.height()), (40, 15));

        // SetMode(AltScreen) must update writer.screen_mode() and invalidate any inline pending render.
        let mut new_buf = Buffer::new(40, 15);
        new_buf.set(0, 0, Cell::from_char('B'));
        process_msg(
            OutMsg::Render {
                buffer: Box::new(new_buf),
                cursor: None,
                cursor_visible: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        process_msg(
            OutMsg::SetMode(ScreenMode::AltScreen),
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert_eq!(writer.screen_mode(), ScreenMode::AltScreen);
        assert!(latest_render.is_none());
        assert!(!io_failed);
    }

    #[test]
    fn render_thread_presenter_renders_graphemes_logs_and_flushes_on_shutdown() {
        let (writer, tw) = test_writer();
        let mut presenter = RenderThreadPresenter::start(writer).expect("start presenter");
        presenter.resize(20, 12);

        presenter.write_log("captured line\n").expect("write_log");
        presenter
            .write_log_line_with_mode("second line", SanitizeMode::Strip)
            .expect("write_log_line_with_mode");

        let mut buf = Buffer::new(20, 5);
        buf.set(0, 0, Cell::from_char('H'));
        buf.set(1, 0, Cell::from_char('i'));
        let grapheme_id = presenter.pool_mut().intern("👨‍👩‍👧‍👦", 2);
        buf.set(
            3,
            0,
            Cell::new(ftui_render::cell::CellContent::from_grapheme(grapheme_id)),
        );

        presenter
            .present_ui_owned(buf, Some((2, 0)), true)
            .expect("present_ui_owned");
        presenter.begin_shutdown().expect("begin_shutdown");

        let raw = tw.output();
        let output = String::from_utf8_lossy(&raw);
        assert!(
            output.contains("captured line"),
            "missing log line in output: {output:?}"
        );
        assert!(
            output.contains("second line"),
            "missing second log line in output: {output:?}"
        );
        assert!(output.contains("Hi"), "missing ASCII cells: {output:?}");
        assert!(
            output.contains("👨‍👩‍👧‍👦"),
            "missing grapheme cluster synced to render thread: {output:?}"
        );
    }
}
