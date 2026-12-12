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

use std::collections::VecDeque;
use std::fmt;
use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::Duration;
use web_time::Instant;

use crate::terminal_writer::{ScreenMode, TerminalWriter, sanitize_auto_bounds};
use ftui_backend::{BackendPresenter, DiffStrategy, PresentTimings};
use ftui_core::osc52::ClipboardSelection;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::{Buffer, DirtyBaseline, DirtySpanConfig};
use ftui_render::cell::GraphemeId;
use ftui_render::diff::BufferDiff;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_render::sanitize::SanitizeMode;

/// Shared lock-free / lightweight telemetry mirrored from the background render
/// thread back to [`RenderThreadPresenter`].
#[derive(Default)]
struct RenderThreadShared {
    scroll_region_active: AtomicBool,
    presented_seq: AtomicU64,
    latest_layout_epoch: AtomicU64,
    worker_buffer_bytes: AtomicUsize,
    last_worker_present_us: AtomicU64,
    pool_resync_needed: AtomicBool,
    shutdown_panicking: AtomicBool,
    shutdown_cancelled: AtomicBool,
    telemetry: Mutex<RenderThreadTelemetry>,
}

#[derive(Default)]
struct RenderThreadTelemetry {
    last_diff_strategy: Option<DiffStrategy>,
    last_present_timings: Option<PresentTimings>,
    last_committed_baseline: Option<DirtyBaseline>,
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
/// Bounded capacity for recycled frame buffers returned from the worker thread.
const RECYCLE_POOL_CAPACITY: usize = 4;
/// Timeout for render-thread shutdown joins.
const RENDER_THREAD_JOIN_TIMEOUT: Duration = Duration::from_millis(250);
/// Poll interval while waiting for render-thread shutdown.
const RENDER_THREAD_JOIN_POLL: Duration = Duration::from_millis(1);
/// Timeout when waiting for synchronous `Flush` / `Suspend` acknowledgements.
const RENDER_THREAD_SYNC_TIMEOUT: Duration = Duration::from_secs(2);

/// Pending coalesced render payload waiting to be presented on the render thread.
struct PendingRender {
    seq: u64,
    epoch: u64,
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
        seq: u64,
        epoch: u64,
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
    /// Reset the writer's managed hyperlink registry limit and diff baseline.
    SetHyperlinkLimit(usize),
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
    shared: Arc<RenderThreadShared>,
}

impl RenderThread {
    pub fn start<W: Write + Send + 'static>(writer: TerminalWriter<W>) -> io::Result<Self> {
        let shared = Arc::new(RenderThreadShared::default());
        Self::start_with_shared(writer, shared, None)
    }

    fn start_with_shared<W: Write + Send + 'static>(
        writer: TerminalWriter<W>,
        shared: Arc<RenderThreadShared>,
        recycle_tx: Option<mpsc::SyncSender<Buffer>>,
    ) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<OutMsg>(CHANNEL_CAPACITY);
        let (err_tx, err_rx) = mpsc::sync_channel::<io::Error>(8);
        let worker_shared = Arc::clone(&shared);

        let handle = thread::Builder::new()
            .name("ftui-render".into())
            .spawn(move || {
                render_loop(writer, rx, err_tx, worker_shared, recycle_tx);
            })?;

        Ok(Self {
            sender: Some(tx),
            handle: Some(handle),
            error_rx: err_rx,
            shared,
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
        if std::thread::panicking() {
            self.shared.shutdown_panicking.store(true, Ordering::SeqCst);
        }
        request_shutdown_and_disconnect(&mut self.sender);
        if let Some(handle) = self.handle.take() {
            join_render_thread_bounded(handle, &self.shared);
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

fn join_render_thread_bounded(handle: JoinHandle<()>, shared: &RenderThreadShared) {
    let start = std::time::Instant::now();
    while !handle.is_finished() {
        if start.elapsed() >= RENDER_THREAD_JOIN_TIMEOUT {
            // Cancel any further worker output/teardown before detaching so a
            // late-unblocking worker cannot emit escape sequences onto the
            // restored foreground shell after backend teardown begins.
            shared.shutdown_cancelled.store(true, Ordering::SeqCst);
            tracing::warn!(
                target: crate::telemetry_schema::TARGET_RUNTIME,
                shutdown_wait_ms = start.elapsed().as_millis() as u64,
                cancelled = true,
                "render thread did not finish within shutdown timeout; cancelling remaining output"
            );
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

fn finish_worker_exit<W: Write>(writer: &mut TerminalWriter<W>, shared: &RenderThreadShared) {
    if shared.shutdown_cancelled.load(Ordering::Acquire) {
        writer.suppress_drop_release();
        return;
    }
    let panicking = shared.shutdown_panicking.load(Ordering::Acquire);
    writer.release_terminal_state_with_panic(panicking);
    writer.suppress_drop_release();
}

#[inline]
fn recycle_buffer(recycle_tx: Option<&mpsc::SyncSender<Buffer>>, buffer: Buffer) {
    if let Some(tx) = recycle_tx {
        let _ = tx.try_send(buffer);
    }
}

fn sync_shared_state<W: Write>(
    writer: &mut TerminalWriter<W>,
    shared: Option<&RenderThreadShared>,
    capture_present_telemetry: bool,
    pending_buffer_bytes: usize,
) {
    let Some(shared) = shared else {
        return;
    };
    shared
        .scroll_region_active
        .store(writer.scroll_region_active(), Ordering::Release);
    shared.worker_buffer_bytes.store(
        writer
            .estimate_buffer_memory_bytes()
            .saturating_add(pending_buffer_bytes),
        Ordering::Release,
    );
    let diff_strategy = writer.last_diff_strategy();
    let timings = if capture_present_telemetry {
        Some(writer.take_last_present_timings())
    } else {
        None
    };
    let baseline = writer.prev_buffer_dirty_baseline();
    if let Ok(mut guard) = shared.telemetry.lock() {
        guard.last_diff_strategy = diff_strategy;
        if let Some(t) = timings {
            guard.last_present_timings = t;
        }
        guard.last_committed_baseline = baseline;
    }
}

#[inline]
fn should_abort_worker(shared: &RenderThreadShared) -> bool {
    shared.shutdown_cancelled.load(Ordering::Acquire)
        || shared.shutdown_panicking.load(Ordering::Acquire)
}

fn discard_pending_render<W: Write>(
    latest_render: &mut Option<PendingRender>,
    writer: &mut TerminalWriter<W>,
    apply_links: bool,
    shared: Option<&RenderThreadShared>,
    recycle_tx: Option<&mpsc::SyncSender<Buffer>>,
) {
    if let Some(pending) = latest_render.take() {
        if let Some(pool) = pending.pool {
            *writer.pool_mut() = pool;
        }
        if apply_links && let Some(links) = pending.links {
            *writer.links_mut() = links;
        }
        if pending.seq != 0
            && let Some(shared) = shared
        {
            shared
                .presented_seq
                .fetch_max(pending.seq, Ordering::Release);
        }
        recycle_buffer(recycle_tx, pending.buffer);
    }
}

fn apply_pending_tables<W: Write>(writer: &mut TerminalWriter<W>, pending: &mut PendingRender) {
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
}

fn is_stale_epoch(epoch: u64, shared: Option<&RenderThreadShared>) -> bool {
    epoch != 0 && shared.is_some_and(|s| epoch < s.latest_layout_epoch.load(Ordering::Acquire))
}

fn present_pending_borrowed<W: Write>(
    writer: &mut TerminalWriter<W>,
    pending: &mut PendingRender,
    shared: Option<&RenderThreadShared>,
) -> io::Result<()> {
    apply_pending_tables(writer, pending);
    if is_stale_epoch(pending.epoch, shared) {
        sync_shared_state(
            writer,
            shared,
            false,
            pending.buffer.width() as usize * pending.buffer.height() as usize * 16,
        );
        return Ok(());
    }
    let start = Instant::now();
    let result = writer.present_ui(&pending.buffer, pending.cursor, pending.cursor_visible);
    if result.is_ok() {
        let elapsed_us = start.elapsed().as_micros().clamp(1, u64::MAX as u128) as u64;
        if let Some(shared) = shared {
            shared
                .last_worker_present_us
                .store(elapsed_us, Ordering::Release);
            // Do NOT advance `presented_seq` here: `pending` remains borrowed
            // in `latest_render` across intermediate log chunks and will be
            // finalized (and advance `presented_seq`) in `present_pending_owned`.
        }
    }
    sync_shared_state(
        writer,
        shared,
        result.is_ok(),
        pending.buffer.width() as usize * pending.buffer.height() as usize * 16,
    );
    result
}

fn present_pending_owned<W: Write>(
    writer: &mut TerminalWriter<W>,
    mut pending: PendingRender,
    shared: Option<&RenderThreadShared>,
    recycle_tx: Option<&mpsc::SyncSender<Buffer>>,
) -> io::Result<()> {
    apply_pending_tables(writer, &mut pending);
    if is_stale_epoch(pending.epoch, shared) {
        if pending.seq != 0
            && let Some(shared) = shared
        {
            shared
                .presented_seq
                .fetch_max(pending.seq, Ordering::Release);
        }
        recycle_buffer(recycle_tx, pending.buffer);
        sync_shared_state(writer, shared, false, 0);
        return Ok(());
    }
    let start = Instant::now();
    let result = writer.present_ui_owned(pending.buffer, pending.cursor, pending.cursor_visible);
    if let Some(spare) = writer.take_spare_buffer() {
        recycle_buffer(recycle_tx, spare);
    }
    if result.is_ok() {
        let elapsed_us = start.elapsed().as_micros().clamp(1, u64::MAX as u128) as u64;
        if let Some(shared) = shared {
            shared
                .last_worker_present_us
                .store(elapsed_us, Ordering::Release);
            if pending.seq != 0 {
                shared
                    .presented_seq
                    .fetch_max(pending.seq, Ordering::Release);
            }
        }
    }
    sync_shared_state(writer, shared, result.is_ok(), 0);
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
    shared: Arc<RenderThreadShared>,
    recycle_tx: Option<mpsc::SyncSender<Buffer>>,
) {
    let mut loop_count: u64 = 0;
    // Reuse buffer to avoid allocation churn in the hot loop
    let mut logs: Vec<QueuedLog> = Vec::with_capacity(LOG_CHUNK_LIMIT * 4);
    let mut last_render_time = Instant::now();
    let mut pending_control_flush = false;
    let mut main_thread_owns_pool = false;
    sync_shared_state(&mut writer, Some(&shared), false, 0);

    loop {
        if should_abort_worker(&shared) {
            finish_worker_exit(&mut writer, &shared);
            return;
        }
        loop_count += 1;
        let first = match rx.recv() {
            Ok(msg) => msg,
            Err(_) => {
                finish_worker_exit(&mut writer, &shared);
                return;
            }
        };
        if should_abort_worker(&shared) {
            finish_worker_exit(&mut writer, &shared);
            return;
        }

        logs.clear();
        let mut latest_render: Option<PendingRender> = None;
        let mut shutdown = false;

        let mut io_failed = false;
        if matches!(first, OutMsg::RenderFrame { .. }) {
            main_thread_owns_pool = true;
        }
        process_msg_with_shared(
            first,
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
            Some(&shared),
            recycle_tx.as_ref(),
            &mut pending_control_flush,
        );
        if io_failed || should_abort_worker(&shared) {
            finish_worker_exit(&mut writer, &shared);
            return;
        }

        if !shutdown {
            while let Ok(msg) = rx.try_recv() {
                if should_abort_worker(&shared) {
                    finish_worker_exit(&mut writer, &shared);
                    return;
                }
                if matches!(msg, OutMsg::RenderFrame { .. }) {
                    main_thread_owns_pool = true;
                }
                process_msg_with_shared(
                    msg,
                    &mut logs,
                    &mut latest_render,
                    &mut writer,
                    &mut shutdown,
                    &err_tx,
                    &mut io_failed,
                    Some(&shared),
                    recycle_tx.as_ref(),
                    &mut pending_control_flush,
                );
                if io_failed || should_abort_worker(&shared) {
                    finish_worker_exit(&mut writer, &shared);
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
            if let Some(pending) = latest_render.take() {
                if should_abort_worker(&shared) {
                    recycle_buffer(recycle_tx.as_ref(), pending.buffer);
                    finish_worker_exit(&mut writer, &shared);
                    return;
                }
                if let Err(e) =
                    present_pending_owned(&mut writer, pending, Some(&shared), recycle_tx.as_ref())
                {
                    let _ = err_tx.try_send(e);
                    finish_worker_exit(&mut writer, &shared);
                    return;
                }
                pending_control_flush = false;
                last_render_time = Instant::now();
            }
        } else {
            let chunks_len = logs.chunks(LOG_CHUNK_LIMIT).len();
            for (i, chunk) in logs.chunks(LOG_CHUNK_LIMIT).enumerate() {
                if should_abort_worker(&shared) {
                    finish_worker_exit(&mut writer, &shared);
                    return;
                }
                let is_last_chunk = i == chunks_len - 1;

                // Write chunk
                for (log_bytes, mode, logical_line) in chunk {
                    if should_abort_worker(&shared) {
                        finish_worker_exit(&mut writer, &shared);
                        return;
                    }
                    if let Err(e) = write_log_entry(&mut writer, log_bytes, *mode, *logical_line) {
                        let _ = err_tx.try_send(e);
                        finish_worker_exit(&mut writer, &shared);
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

                if should_render {
                    if should_abort_worker(&shared) {
                        finish_worker_exit(&mut writer, &shared);
                        return;
                    }
                    if is_last_chunk {
                        if let Some(pending) = latest_render.take() {
                            if let Err(e) = present_pending_owned(
                                &mut writer,
                                pending,
                                Some(&shared),
                                recycle_tx.as_ref(),
                            ) {
                                let _ = err_tx.try_send(e);
                                finish_worker_exit(&mut writer, &shared);
                                return;
                            }
                            pending_control_flush = false;
                            last_render_time = now;
                        }
                    } else if let Some(pending) = latest_render.as_mut() {
                        if let Err(e) =
                            present_pending_borrowed(&mut writer, pending, Some(&shared))
                        {
                            let _ = err_tx.try_send(e);
                            finish_worker_exit(&mut writer, &shared);
                            return;
                        }
                        pending_control_flush = false;
                        last_render_time = now;
                    }
                }
            }
        }

        // The channel is drained. Overlay log lines and standalone OSC 52
        // control writes normally piggyback on a frame present; with no frame
        // in this batch, flush them now instead of holding them until the next
        // message. Lines that arrive together are still streamed together.
        if !shutdown
            && latest_render.is_none()
            && (writer.has_pending_logs() || pending_control_flush)
        {
            if should_abort_worker(&shared) {
                finish_worker_exit(&mut writer, &shared);
                return;
            }
            if let Err(e) = writer.flush() {
                let _ = err_tx.try_send(e);
                finish_worker_exit(&mut writer, &shared);
                return;
            }
            pending_control_flush = false;
        }

        // Periodic grapheme pool GC for standalone `RenderThread` callers only.
        // Once `OutMsg::RenderFrame` has established a main-thread authoritative
        // pool (`RenderThreadPresenter`), independent worker-side eviction could
        // drop a `GraphemeId` referenced by an already-queued frame in `rx`
        // before `pool_resync_needed` takes effect; `RenderThreadPresenter::gc()`
        // tracks in-flight frames and syncs post-GC pool snapshots safely.
        if !main_thread_owns_pool && loop_count.is_multiple_of(1000) {
            let before = writer.pool_mut().len();
            writer.gc(latest_render.as_ref().map(|pending| &pending.buffer));
            if writer.pool_mut().len() < before {
                shared.pool_resync_needed.store(true, Ordering::Release);
            }
        }

        if shutdown {
            finish_worker_exit(&mut writer, &shared);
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
    let mut pending_control_flush = false;
    process_msg_with_shared(
        msg,
        logs,
        latest_render,
        writer,
        shutdown,
        err_tx,
        io_failed,
        None,
        None,
        &mut pending_control_flush,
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
    recycle_tx: Option<&mpsc::SyncSender<Buffer>>,
    pending_control_flush: &mut bool,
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
            let (prev_pool, prev_links, prev_full_repaint) = match latest_render.take() {
                Some(prev) => {
                    recycle_buffer(recycle_tx, prev.buffer);
                    (prev.pool, prev.links, prev.full_repaint)
                }
                None => (None, None, false),
            };
            *latest_render = Some(PendingRender {
                seq: 0,
                epoch: 0,
                buffer: *buffer,
                pool: prev_pool,
                links: prev_links,
                cursor,
                cursor_visible,
                full_repaint: prev_full_repaint,
            });
        }
        OutMsg::RenderFrame {
            seq,
            epoch,
            buffer,
            pool,
            links,
            cursor,
            cursor_visible,
            full_repaint,
        } => {
            let (prev_pool, prev_links, prev_full_repaint) = match latest_render.take() {
                Some(prev) => {
                    recycle_buffer(recycle_tx, prev.buffer);
                    (prev.pool, prev.links, prev.full_repaint)
                }
                None => (None, None, false),
            };
            let merged_pool = pool.map(|p| *p).or(prev_pool);
            let merged_links = links.map(|l| *l).or(prev_links);
            if is_stale_epoch(epoch, shared) {
                if let Some(p) = merged_pool {
                    *writer.pool_mut() = p;
                }
                if let Some(l) = merged_links {
                    *writer.links_mut() = l;
                }
                recycle_buffer(recycle_tx, *buffer);
                if seq != 0
                    && let Some(shared) = shared
                {
                    shared.presented_seq.fetch_max(seq, Ordering::Release);
                }
                sync_shared_state(writer, shared, false, 0);
                return;
            }
            *latest_render = Some(PendingRender {
                seq,
                epoch,
                buffer: *buffer,
                pool: merged_pool,
                links: merged_links,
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
            let prev_size = (writer.width(), writer.height());
            writer.set_size(w, h);
            let target_h = writer.render_height_hint();
            if latest_render.as_ref().is_some_and(|pending| {
                (w, h) != prev_size
                    || pending.buffer.width() != w
                    || pending.buffer.height() != target_h
            }) {
                discard_pending_render(latest_render, writer, true, shared, recycle_tx);
            }
            sync_shared_state(
                writer,
                shared,
                false,
                latest_render.as_ref().map_or(0, |p| {
                    p.buffer.width() as usize * p.buffer.height() as usize * 16
                }),
            );
        }
        OutMsg::NotifyResize { w, h } => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            writer.notify_resize(w, h);
            sync_shared_state(
                writer,
                shared,
                false,
                latest_render.as_ref().map_or(0, |p| {
                    p.buffer.width() as usize * p.buffer.height() as usize * 16
                }),
            );
        }
        OutMsg::SetMode(mode) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if writer.screen_mode() != mode {
                discard_pending_render(latest_render, writer, true, shared, recycle_tx);
            }
            writer.set_screen_mode(mode);
            sync_shared_state(
                writer,
                shared,
                false,
                latest_render.as_ref().map_or(0, |p| {
                    p.buffer.width() as usize * p.buffer.height() as usize * 16
                }),
            );
            tracing::info!(
                target: crate::telemetry_schema::TARGET_RUNTIME,
                ?mode,
                "render thread updated screen mode"
            );
        }
        OutMsg::SetAutoUiHeight(height) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            match height {
                Some(h) => writer.set_auto_ui_height(h),
                None => writer.clear_auto_ui_height(),
            }
            let target_h = writer.render_height_hint();
            if latest_render
                .as_ref()
                .is_some_and(|pending| pending.buffer.height() != target_h)
            {
                discard_pending_render(latest_render, writer, true, shared, recycle_tx);
            }
            sync_shared_state(
                writer,
                shared,
                false,
                latest_render.as_ref().map_or(0, |p| {
                    p.buffer.width() as usize * p.buffer.height() as usize * 16
                }),
            );
        }
        OutMsg::SetHyperlinkLimit(limit) => {
            discard_pending_render(latest_render, writer, false, shared, recycle_tx);
            writer.set_hyperlink_limit(limit);
            sync_shared_state(writer, shared, false, 0);
        }
        OutMsg::SetEvidenceWriter(cb) => {
            writer.set_evidence_callback(cb.map(|wrapper| wrapper.0));
        }
        OutMsg::SetTimingEnabled(enabled) => {
            writer.set_timing_enabled(enabled);
            if !enabled
                && let Some(shared) = shared
                && let Ok(mut guard) = shared.telemetry.lock()
            {
                guard.last_present_timings = None;
            }
        }
        OutMsg::Osc52Set { selection, data } => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            match writer.write_osc52_set(selection, &data) {
                Ok(()) => *pending_control_flush = true,
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
                Err(e) => {
                    let _ = err_tx.try_send(e);
                    *io_failed = true;
                }
            }
        }
        OutMsg::Osc52Query(selection) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            match writer.write_osc52_query(selection) {
                Ok(()) => *pending_control_flush = true,
                Err(e) if e.kind() == io::ErrorKind::InvalidInput => {}
                Err(e) => {
                    let _ = err_tx.try_send(e);
                    *io_failed = true;
                }
            }
        }
        OutMsg::Flush(ack) => {
            if let Err(e) = flush_queued_logs(logs, writer) {
                let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            if let Some(pending) = latest_render.take()
                && let Err(e) = present_pending_owned(writer, pending, shared, recycle_tx)
            {
                let _ = ack.try_send(Err(io::Error::new(e.kind(), e.to_string())));
                let _ = err_tx.try_send(e);
                *io_failed = true;
                return;
            }
            match writer.flush() {
                Ok(()) => {
                    *pending_control_flush = false;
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
            discard_pending_render(latest_render, writer, true, shared, recycle_tx);
            // Always release terminal state best-effort before SIGTSTP even if
            // queued logs failed, matching TerminalPresenter::suspend().
            writer.release_for_suspend();
            *pending_control_flush = false;
            sync_shared_state(writer, shared, false, 0);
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

struct InFlightFrame {
    seq: u64,
    link_epoch: u64,
    buffer_bytes: usize,
    grapheme_ids: Vec<GraphemeId>,
    link_ids: Vec<u32>,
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
    latched_error: Mutex<Option<(io::ErrorKind, String)>>,
    capabilities: TerminalCapabilities,
    dirty_span_config: DirtySpanConfig,
    screen_mode: ScreenMode,
    width: u16,
    height: u16,
    auto_ui_height: Option<u16>,
    pool: GraphemePool,
    links: LinkRegistry,
    synced_pool_gen: u64,
    synced_links_gen: u64,
    in_flight: VecDeque<InFlightFrame>,
    recycle_rx: mpsc::Receiver<Buffer>,
    recycled_buffers: Vec<Buffer>,
    next_present_seq: u64,
    layout_epoch: u64,
    link_epoch: u64,
    had_remote_pool: bool,
    had_remote_links: bool,
    scroll_region_suppressed: bool,
    last_notified_resize: Option<(u16, u16)>,
    cursor_visible: bool,
}

impl RenderThreadPresenter {
    /// Start a dedicated render thread owning `writer` and return a
    /// [`BackendPresenter`] forwarding frames, logs, and control messages to it.
    pub fn start<W: Write + Send + 'static>(writer: TerminalWriter<W>) -> io::Result<Self> {
        let capabilities = *writer.capabilities();
        let dirty_span_config = writer.dirty_span_config();
        let screen_mode = writer.screen_mode();
        let width = writer.width();
        let height = writer.height();
        let auto_ui_height = writer.auto_ui_height();
        let cursor_visible = writer.cursor_visible();
        let pool = writer.pool().clone();
        let links = writer.links().clone();
        let synced_pool_gen = pool.generation();
        let synced_links_gen = links.generation();
        let had_remote_pool = !pool.is_empty();
        let had_remote_links = !links.is_empty();
        let shared = Arc::new(RenderThreadShared::default());
        shared
            .scroll_region_active
            .store(writer.scroll_region_active(), Ordering::Release);
        shared.latest_layout_epoch.store(1, Ordering::Release);
        shared
            .worker_buffer_bytes
            .store(writer.estimate_buffer_memory_bytes(), Ordering::Release);
        let (recycle_tx, recycle_rx) = mpsc::sync_channel::<Buffer>(RECYCLE_POOL_CAPACITY);
        let thread =
            RenderThread::start_with_shared(writer, Arc::clone(&shared), Some(recycle_tx))?;
        Ok(Self {
            thread: Some(thread),
            shared,
            latched_error: Mutex::new(None),
            capabilities,
            dirty_span_config,
            screen_mode,
            width,
            height,
            auto_ui_height,
            pool,
            links,
            synced_pool_gen,
            synced_links_gen,
            in_flight: VecDeque::new(),
            recycle_rx,
            recycled_buffers: Vec::with_capacity(RECYCLE_POOL_CAPACITY),
            next_present_seq: 1,
            layout_epoch: 1,
            link_epoch: 0,
            had_remote_pool,
            had_remote_links,
            scroll_region_suppressed: false,
            last_notified_resize: None,
            cursor_visible,
        })
    }

    fn advance_layout_epoch(&mut self) {
        self.layout_epoch = self.layout_epoch.wrapping_add(1).max(1);
        self.shared
            .latest_layout_epoch
            .store(self.layout_epoch, Ordering::Release);
    }

    fn drain_recycled_buffers(&mut self) {
        while let Ok(buf) = self.recycle_rx.try_recv() {
            if self.recycled_buffers.len() < RECYCLE_POOL_CAPACITY {
                self.recycled_buffers.push(buf);
            }
        }
    }

    fn may_activate_scroll_region(&self) -> bool {
        matches!(
            self.screen_mode,
            ScreenMode::Inline { .. } | ScreenMode::InlineAuto { .. }
        ) && self.capabilities.use_scroll_region()
    }

    fn latch_error(&self, err: &io::Error) {
        if let Ok(mut guard) = self.latched_error.lock()
            && guard.is_none()
        {
            *guard = Some((err.kind(), err.to_string()));
        }
    }

    fn take_latched_error(&self) -> Option<io::Error> {
        self.latched_error.lock().ok().and_then(|guard| {
            guard
                .as_ref()
                .map(|(k, msg)| io::Error::new(*k, msg.clone()))
        })
    }

    /// Poll for an asynchronous I/O error reported by the background render thread.
    ///
    /// Once an error is observed, it stays latched so fire-and-forget methods
    /// cannot silently consume and discard the underlying [`io::Error`].
    #[must_use]
    pub fn check_error(&self) -> Option<io::Error> {
        if let Some(err) = self.take_latched_error() {
            return Some(err);
        }
        let err = self.thread.as_ref().and_then(RenderThread::check_error)?;
        self.latch_error(&err);
        Some(err)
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
            if let Some(err) = self.check_error() {
                return Err(err);
            }
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "render thread disconnected",
            ));
        }
        Ok(())
    }

    fn send_best_effort(&mut self, msg: OutMsg) {
        if self.take_latched_error().is_some() {
            return;
        }
        if let Some(ref thread) = self.thread {
            let _ = thread.send(msg);
        }
    }

    fn prune_in_flight(&mut self) {
        let acked = self.shared.presented_seq.load(Ordering::Acquire);
        if acked == 0 {
            return;
        }
        while let Some(front) = self.in_flight.front() {
            if front.seq < acked {
                self.in_flight.pop_front();
            } else {
                break;
            }
        }
    }

    fn record_in_flight(&mut self, buffer: &Buffer) -> u64 {
        self.prune_in_flight();
        let seq = self.next_present_seq;
        self.next_present_seq = self.next_present_seq.wrapping_add(1).max(1);
        let scan_graphemes = !self.pool.is_empty();
        let scan_links = !self.links.is_empty();
        let mut grapheme_ids = Vec::new();
        let mut link_ids = Vec::new();
        if scan_graphemes || scan_links {
            for cell in buffer.cells() {
                if scan_graphemes && let Some(id) = cell.content.grapheme_id() {
                    grapheme_ids.push(id);
                }
                if scan_links {
                    let link_id = cell.attrs.link_id();
                    if link_id != 0 {
                        link_ids.push(link_id);
                    }
                }
            }
        }
        let buffer_bytes = buffer.width() as usize * buffer.height() as usize * 16;
        self.in_flight.push_back(InFlightFrame {
            seq,
            link_epoch: self.link_epoch,
            buffer_bytes,
            grapheme_ids,
            link_ids,
        });
        seq
    }

    fn send_sync(
        &mut self,
        make_msg: impl FnOnce(mpsc::SyncSender<io::Result<()>>) -> OutMsg,
    ) -> io::Result<()> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.send_msg(make_msg(tx))?;
        match rx.recv_timeout(RENDER_THREAD_SYNC_TIMEOUT) {
            Ok(result) => {
                if let Err(ref err) = result {
                    self.latch_error(err);
                }
                result
            }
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

    fn take_pool_payload(&mut self) -> Option<Box<GraphemePool>> {
        let generation = self.pool.generation();
        let worker_evicted = self.shared.pool_resync_needed.swap(false, Ordering::AcqRel);
        if !worker_evicted && generation == self.synced_pool_gen {
            return None;
        }
        if !self.pool.is_empty() {
            self.had_remote_pool = true;
            self.synced_pool_gen = generation;
            Some(Box::new(self.pool.clone()))
        } else if self.had_remote_pool {
            // Transitioning from non-empty -> empty pool must clear the render
            // thread's GraphemePool immediately instead of waiting for loop 1000 GC.
            self.had_remote_pool = false;
            self.synced_pool_gen = generation;
            Some(Box::new(self.pool.clone()))
        } else {
            self.synced_pool_gen = generation;
            None
        }
    }

    fn take_links_payload(&mut self) -> Option<Box<LinkRegistry>> {
        let generation = self.links.generation();
        if generation == self.synced_links_gen {
            return None;
        }
        if !self.links.is_empty() {
            self.had_remote_links = true;
            self.synced_links_gen = generation;
            Some(Box::new(self.links.clone()))
        } else if self.had_remote_links {
            // Transitioning from non-empty -> empty links must clear the render
            // thread's LinkRegistry so stale link IDs are not retained.
            self.had_remote_links = false;
            self.synced_links_gen = generation;
            Some(Box::new(self.links.clone()))
        } else {
            self.synced_links_gen = generation;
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

    fn take_render_buffer(&mut self, width: u16, height: u16) -> Buffer {
        self.drain_recycled_buffers();
        let mut buffer = if let Some(idx) = self
            .recycled_buffers
            .iter()
            .position(|b| b.width() == width && b.height() == height)
        {
            self.recycled_buffers.swap_remove(idx)
        } else {
            Buffer::new(width, height)
        };
        buffer.set_dirty_span_config(self.dirty_span_config);
        let baseline = self
            .shared
            .telemetry
            .lock()
            .ok()
            .and_then(|g| g.last_committed_baseline.clone());
        if let Some(baseline) = baseline
            .as_ref()
            .filter(|b| b.width() == width && b.height() == height)
        {
            buffer.reset_for_frame_against_baseline(baseline);
        } else {
            buffer.reset_for_frame();
        }
        buffer
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        _diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        let pool = self.take_pool_payload();
        let links = self.take_links_payload();
        let cursor_visible = self.cursor_visible;
        let seq = self.record_in_flight(buf);
        let epoch = self.layout_epoch;
        self.send_msg(OutMsg::RenderFrame {
            seq,
            epoch,
            buffer: Box::new(buf.clone()),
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
        let pool = self.take_pool_payload();
        let links = self.take_links_payload();
        let seq = self.record_in_flight(&buf);
        let epoch = self.layout_epoch;
        self.send_msg(OutMsg::RenderFrame {
            seq,
            epoch,
            buffer: Box::new(buf),
            pool,
            links,
            cursor,
            cursor_visible,
            full_repaint: false,
        })
    }

    fn gc(&mut self) {
        self.prune_in_flight();
        let ids: Vec<GraphemeId> = self
            .in_flight
            .iter()
            .flat_map(|entry| entry.grapheme_ids.iter().copied())
            .collect();
        self.pool.gc_with_ids(&[], &ids);
    }

    fn notify_resize(&mut self, cols: u16, rows: u16) {
        if self.last_notified_resize == Some((cols, rows)) && self.scroll_region_suppressed {
            return;
        }
        self.last_notified_resize = Some((cols, rows));
        self.scroll_region_suppressed = true;
        self.shared
            .scroll_region_active
            .store(false, Ordering::Release);
        self.send_best_effort(OutMsg::NotifyResize { w: cols, h: rows });
    }

    fn scroll_region_active(&self) -> bool {
        if self.scroll_region_suppressed {
            return false;
        }
        if self.shared.scroll_region_active.load(Ordering::Acquire) {
            return true;
        }
        self.shared.presented_seq.load(Ordering::Acquire) == 0 && self.may_activate_scroll_region()
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        let changed = (cols, rows) != (self.width, self.height);
        self.width = cols;
        self.height = rows;
        self.auto_ui_height = None;
        self.scroll_region_suppressed = false;
        self.last_notified_resize = None;
        if changed {
            self.advance_layout_epoch();
            self.recycled_buffers.clear();
        }
        self.send_best_effort(OutMsg::Resize { w: cols, h: rows });
    }

    fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    fn set_screen_mode(&mut self, mode: ScreenMode) {
        if self.screen_mode != mode {
            self.auto_ui_height = None;
            self.advance_layout_epoch();
        }
        self.scroll_region_suppressed = false;
        self.last_notified_resize = None;
        self.screen_mode = mode;
        self.send_best_effort(OutMsg::SetMode(mode));
    }

    fn set_evidence_writer(&mut self, w: Option<Arc<dyn Fn(&str) + Send + Sync>>) {
        self.send_best_effort(OutMsg::SetEvidenceWriter(w.map(EvidenceCallback)));
    }

    fn last_diff_strategy(&self) -> Option<DiffStrategy> {
        self.shared
            .telemetry
            .lock()
            .ok()
            .and_then(|g| g.last_diff_strategy)
    }

    fn last_diff_elapsed(&self) -> Option<Duration> {
        self.shared.telemetry.lock().ok().and_then(|g| {
            g.last_present_timings
                .map(|t| Duration::from_micros(t.diff_us))
        })
    }

    fn last_async_present_duration(&self) -> Option<Duration> {
        let us = self.shared.last_worker_present_us.load(Ordering::Acquire);
        (us > 0).then(|| Duration::from_micros(us))
    }

    fn begin_shutdown(&mut self) -> Result<(), Self::Error> {
        let flush_result = if self.thread.is_some() && !std::thread::panicking() {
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

    fn auto_flushes_logs(&self) -> bool {
        true
    }

    fn suspend(&mut self) -> Result<(), Self::Error> {
        self.advance_layout_epoch();
        self.scroll_region_suppressed = false;
        self.last_notified_resize = None;
        let res = self.send_sync(OutMsg::Suspend);
        self.in_flight.clear();
        res
    }

    fn begin_link_frame(&mut self) {
        self.prune_in_flight();
        let epoch = self.link_epoch;
        let ids: Vec<u32> = self
            .in_flight
            .iter()
            .filter(|entry| entry.link_epoch == epoch)
            .flat_map(|entry| entry.link_ids.iter().copied())
            .collect();
        self.links.begin_frame_with_ids(&[], &ids);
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
                let (min, max) = sanitize_auto_bounds(min_height, max_height);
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
                let (min, max) = sanitize_auto_bounds(min_height, max_height);
                let max = max.min(self.height);
                let min = min.min(max);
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
            if self.auto_ui_height != Some(clamped) {
                self.auto_ui_height = Some(clamped);
                self.advance_layout_epoch();
                self.send_best_effort(OutMsg::SetAutoUiHeight(Some(clamped)));
            }
        }
    }

    fn clear_auto_ui_height(&mut self) {
        if self.auto_ui_height.is_some() {
            self.auto_ui_height = None;
            self.advance_layout_epoch();
            self.send_best_effort(OutMsg::SetAutoUiHeight(None));
        }
    }

    fn take_last_present_timings(&mut self) -> Option<PresentTimings> {
        self.shared
            .telemetry
            .lock()
            .ok()
            .and_then(|mut g| g.last_present_timings.take())
    }

    fn estimate_memory_usage(&self) -> usize {
        let in_flight_bytes: usize = self.in_flight.iter().map(|e| e.buffer_bytes).sum();
        let recycled_bytes: usize = self
            .recycled_buffers
            .iter()
            .map(|b| b.width() as usize * b.height() as usize * 16)
            .sum();
        let worker_bytes = self.shared.worker_buffer_bytes.load(Ordering::Acquire);
        in_flight_bytes
            .saturating_add(recycled_bytes)
            .saturating_add(worker_bytes)
            .saturating_add(self.pool.capacity() * 32)
            .saturating_add(self.links.estimate_memory())
    }

    fn write_osc52_set(
        &mut self,
        selection: ClipboardSelection,
        data: &[u8],
    ) -> Result<(), Self::Error> {
        ftui_core::osc52::encode_set(selection, data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.send_msg(OutMsg::Osc52Set {
            selection,
            data: data.to_vec(),
        })
    }

    fn write_osc52_query(&mut self, selection: ClipboardSelection) -> Result<(), Self::Error> {
        ftui_core::osc52::encode_query(selection)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        self.send_msg(OutMsg::Osc52Query(selection))
    }

    fn set_timing_enabled(&mut self, enabled: bool) {
        if !enabled && let Ok(mut guard) = self.shared.telemetry.lock() {
            guard.last_present_timings = None;
        }
        self.send_best_effort(OutMsg::SetTimingEnabled(enabled));
    }

    fn set_hyperlink_limit(&mut self, limit: usize) {
        self.links = LinkRegistry::with_frame_limit(limit);
        self.synced_links_gen = self.links.generation();
        self.had_remote_links = false;
        self.link_epoch = self.link_epoch.wrapping_add(1);
        self.send_best_effort(OutMsg::SetHyperlinkLimit(limit));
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

    #[test]
    fn coalescing_and_resize_preserve_one_shot_link_clear() {
        let (mut writer, _tw) = test_writer();
        writer.set_size(20, 12);
        let id = writer.links_mut().register("https://stale.example");
        assert!(writer.links().get(id).is_some());

        let (err_tx, _err_rx) = mpsc::sync_channel(4);
        let mut logs = Vec::new();
        let mut latest_render = None;
        let mut shutdown = false;
        let mut io_failed = false;

        // Frame 1 carries one-shot empty LinkRegistry to clear stale remote links.
        process_msg(
            OutMsg::RenderFrame {
                seq: 1,
                epoch: 0,
                buffer: Box::new(Buffer::new(20, 5)),
                pool: None,
                links: Some(Box::new(LinkRegistry::new())),
                cursor: None,
                cursor_visible: true,
                full_repaint: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        // Frame 2 coalesces in the same batch with links=None — must NOT drop Frame 1's clear!
        process_msg(
            OutMsg::RenderFrame {
                seq: 2,
                epoch: 0,
                buffer: Box::new(Buffer::new(20, 5)),
                pool: None,
                links: None,
                cursor: None,
                cursor_visible: true,
                full_repaint: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(
            latest_render.as_ref().is_some_and(|p| p.links.is_some()),
            "coalesced frame must preserve earlier one-shot link update"
        );
        // Resize discards the mismatched pending frame but must still apply its pending link clear.
        process_msg(
            OutMsg::Resize { w: 24, h: 12 },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(latest_render.is_none());
        assert!(
            writer.links().is_empty(),
            "discarding pending frame on resize must still apply pending link clear"
        );
    }

    #[test]
    fn managed_links_do_not_alias_across_coalesced_in_flight_frames() {
        let mut caps = TerminalCapabilities::basic();
        caps.osc8_hyperlinks = true;
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            caps,
        );
        writer.set_size(10, 4);
        writer.set_hyperlink_limit(4);

        let mut presenter = RenderThreadPresenter::start(writer).expect("start presenter");
        // Frame 0: link A at (0,0)
        presenter.begin_link_frame();
        let id_a = presenter.pool_and_links_mut().1.register("https://a.test");
        let mut f0 = Buffer::new(10, 4);
        f0.set(
            0,
            0,
            Cell::from_char('X').with_attrs(ftui_render::cell::CellAttrs::new(
                ftui_render::cell::StyleFlags::empty(),
                id_a,
            )),
        );
        presenter.present_ui_owned(f0, None, true).expect("f0");

        // Enqueue Frame 1 (no links) without waiting for Frame 0 ACK:
        presenter.begin_link_frame();
        let f1 = Buffer::new(10, 4);
        presenter.present_ui_owned(f1, None, true).expect("f1");

        // Now Frame 2 registers link B while Frame 0 may still be the displayed baseline:
        // ID `id_a` MUST remain protected so link B cannot alias `id_a`.
        presenter.begin_link_frame();
        let id_b = presenter.pool_and_links_mut().1.register("https://b.test");
        assert_ne!(
            id_a, id_b,
            "in-flight frame protection must prevent link ID aliasing"
        );
        let mut f2 = Buffer::new(10, 4);
        f2.set(
            0,
            0,
            Cell::from_char('X').with_attrs(ftui_render::cell::CellAttrs::new(
                ftui_render::cell::StyleFlags::empty(),
                id_b,
            )),
        );
        presenter.present_ui_owned(f2, None, true).expect("f2");
        presenter.begin_shutdown().expect("shutdown");

        let out = String::from_utf8_lossy(&tw.output()).into_owned();
        assert!(
            out.contains("https://b.test"),
            "coalesced frame with new URL must emit https://b.test, got: {out:?}"
        );
    }

    #[test]
    fn set_auto_ui_height_flushes_logs_and_matches_sanitize_auto_bounds() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::InlineAuto {
                min_height: 0,
                max_height: 0,
            },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(20, 6);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");
        // TerminalWriter::sanitize_auto_bounds clamps (0, 0) -> (1, 1).
        assert_eq!(presenter.inline_auto_bounds(), Some((1, 1)));
        assert_eq!(presenter.render_height_hint(), 1);
        presenter.set_screen_mode(ScreenMode::InlineAuto {
            min_height: 5,
            max_height: 3,
        });
        assert_eq!(presenter.inline_auto_bounds(), Some((5, 5)));
        assert_eq!(presenter.render_height_hint(), 5);
        presenter.begin_shutdown().expect("shutdown");

        // Verify SetAutoUiHeight flushes queued logs BEFORE expanding to full height.
        let tw2 = TestWriter::new();
        let mut writer2 = TerminalWriter::new(
            tw2.clone(),
            ScreenMode::InlineAuto {
                min_height: 2,
                max_height: 6,
            },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer2.set_size(20, 6);
        writer2.set_auto_ui_height(2);
        let (err_tx, _err_rx) = mpsc::sync_channel(4);
        let mut logs = Vec::new();
        let mut latest_render = None;
        let mut shutdown = false;
        let mut io_failed = false;

        process_msg(
            OutMsg::Log {
                bytes: b"before-expand\n".to_vec(),
                mode: SanitizeMode::Strip,
            },
            &mut logs,
            &mut latest_render,
            &mut writer2,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        process_msg(
            OutMsg::SetAutoUiHeight(Some(6)),
            &mut logs,
            &mut latest_render,
            &mut writer2,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        writer2.flush().expect("flush");
        let out = String::from_utf8_lossy(&tw2.output()).into_owned();
        assert!(
            out.contains("before-expand"),
            "SetAutoUiHeight must flush earlier logs before expanding to full height: {out:?}"
        );
    }

    #[test]
    fn osc52_oversized_returns_invalid_input_without_killing_render_thread() {
        let mut caps = TerminalCapabilities::basic();
        caps.osc52_clipboard = true;
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            caps,
        );
        writer.set_size(20, 5);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");

        let oversized = vec![b'A'; ftui_core::osc52::MAX_OSC52_PAYLOAD + 16];
        let err = presenter
            .write_osc52_set(ClipboardSelection::Clipboard, &oversized)
            .expect_err("oversized OSC 52 payload must return InvalidInput");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(presenter.check_error().is_none());

        // Subsequent frame must still succeed (render thread is alive).
        let mut buf = Buffer::new(20, 5);
        buf.set(0, 0, Cell::from_char('O'));
        buf.set(1, 0, Cell::from_char('K'));
        presenter
            .present_ui_owned(buf, None, true)
            .expect("present");
        presenter.begin_shutdown().expect("shutdown");
        assert!(String::from_utf8_lossy(&tw.output()).contains("OK"));
    }

    #[test]
    fn best_effort_methods_do_not_discard_latched_render_thread_error() {
        struct PermissionDeniedWriter;
        impl Write for PermissionDeniedWriter {
            fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated terminal write failure",
                ))
            }
            fn flush(&mut self) -> io::Result<()> {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "simulated terminal flush failure",
                ))
            }
        }

        let mut writer = TerminalWriter::new(
            PermissionDeniedWriter,
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(10, 4);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");
        let _ = presenter.present_ui_owned(Buffer::new(10, 4), None, true);
        // Wait briefly for the render thread to hit PermissionDenied.
        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        while presenter.check_error().is_none() && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }

        // Fire-and-forget calls must NOT erase the real PermissionDenied error.
        presenter.resize(12, 5);
        presenter.set_timing_enabled(false);
        presenter.set_screen_mode(ScreenMode::AltScreen);

        let err = presenter
            .present_ui_owned(Buffer::new(12, 5), None, true)
            .expect_err("latched PermissionDenied must surface");
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn inline_resize_uses_render_height_hint_for_same_size_and_shrink() {
        let (mut writer, _tw) = test_writer();
        // Inline { ui_height: 5 } on 80x24 terminal.
        writer.set_size(80, 24);
        let (err_tx, _err_rx) = mpsc::sync_channel(4);
        let mut logs = Vec::new();
        let mut latest_render = None;
        let mut shutdown = false;
        let mut io_failed = false;

        // Valid 80x5 inline frame.
        process_msg(
            OutMsg::RenderFrame {
                seq: 1,
                epoch: 1,
                buffer: Box::new(Buffer::new(80, 5)),
                pool: None,
                links: None,
                cursor: None,
                cursor_visible: true,
                full_repaint: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        // Same-size resume Resize(80, 24) must preserve the valid 80x5 inline frame!
        process_msg(
            OutMsg::Resize { w: 80, h: 24 },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(
            latest_render.is_some(),
            "same-size Resize(80,24) in Inline{{ui_height:5}} must preserve valid 80x5 frame"
        );

        // Shrinking terminal 80x24 -> 80x5 changes terminal geometry and must discard stale 80x5 frame!
        process_msg(
            OutMsg::Resize { w: 80, h: 5 },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(
            latest_render.is_none(),
            "shrinking terminal 80x24 -> 80x5 must discard stale pre-resize inline frame"
        );

        // Frame of height 5 when terminal shrinks to height 3 must be discarded (render_height_hint == 3).
        process_msg(
            OutMsg::RenderFrame {
                seq: 2,
                epoch: 2,
                buffer: Box::new(Buffer::new(80, 5)),
                pool: None,
                links: None,
                cursor: None,
                cursor_visible: true,
                full_repaint: false,
            },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        process_msg(
            OutMsg::Resize { w: 80, h: 3 },
            &mut logs,
            &mut latest_render,
            &mut writer,
            &mut shutdown,
            &err_tx,
            &mut io_failed,
        );
        assert!(
            latest_render.is_none(),
            "shrinking terminal below ui_height must discard mismatched pending frame"
        );
    }

    #[test]
    fn main_thread_panic_skips_pending_inline_log_stream_on_worker() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::Inline { ui_height: 4 },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(40, 12);
        // Queue a pending overlay log directly on the writer (no frame presented yet).
        writer.write_log("do-not-overwrite-panic\n").unwrap();
        assert!(writer.has_pending_logs());

        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
            let _presenter = RenderThreadPresenter::start(writer).expect("start");
            panic!("simulated main-thread panic in Model::update");
        }));
        assert!(result.is_err());

        let out = String::from_utf8_lossy(&tw.output()).into_owned();
        assert!(
            !out.contains("do-not-overwrite-panic"),
            "panicking main thread must suppress pending inline log stream on worker teardown: {out:?}"
        );
    }

    #[test]
    fn cancelled_shutdown_emits_zero_teardown_bytes_after_timeout() {
        struct GatedWriter {
            entered: Arc<AtomicBool>,
            release: Arc<(Mutex<bool>, Condvar)>,
            after_release_bytes: Arc<Mutex<Vec<u8>>>,
            first_write_done: Arc<AtomicBool>,
        }

        impl Write for GatedWriter {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                if !self.first_write_done.swap(true, Ordering::SeqCst) {
                    self.entered.store(true, Ordering::SeqCst);
                    let (lock, cvar) = &*self.release;
                    let mut released = lock.lock().unwrap();
                    while !*released {
                        released = cvar.wait(released).unwrap();
                    }
                    return Ok(buf.len());
                }
                self.after_release_bytes
                    .lock()
                    .unwrap()
                    .extend_from_slice(buf);
                Ok(buf.len())
            }

            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let entered = Arc::new(AtomicBool::new(false));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let after_release_bytes = Arc::new(Mutex::new(Vec::new()));
        let first_write_done = Arc::new(AtomicBool::new(false));

        let gated = GatedWriter {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
            after_release_bytes: Arc::clone(&after_release_bytes),
            first_write_done: Arc::clone(&first_write_done),
        };
        let mut writer = TerminalWriter::new(
            gated,
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(20, 5);
        let rt = RenderThread::start(writer).expect("start");
        rt.send(OutMsg::Render {
            buffer: Box::new(Buffer::new(20, 5)),
            cursor: None,
            cursor_visible: true,
        })
        .unwrap();

        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !entered.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
            thread::sleep(Duration::from_millis(2));
        }
        assert!(entered.load(Ordering::SeqCst));

        // Shutdown hits 250ms timeout and sets shutdown_cancelled = true.
        rt.shutdown();

        // Now unblock the stuck write and give the detached worker time to exit.
        {
            let (lock, cvar) = &*release;
            *lock.lock().unwrap() = true;
            cvar.notify_all();
        }
        thread::sleep(Duration::from_millis(50));

        assert!(
            after_release_bytes.lock().unwrap().is_empty(),
            "cancelled worker must emit zero teardown/escape bytes after timeout: {:?}",
            String::from_utf8_lossy(&after_release_bytes.lock().unwrap())
        );
    }

    #[test]
    fn take_render_buffer_reuses_recycled_buffers_and_seeds_dirty_baseline() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(20, 6);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");

        // Frame 0: render 'A' at (0,0) and flush so worker commits prev_buffer + baseline.
        let mut f0 = presenter.take_render_buffer(20, 6);
        f0.set(0, 0, Cell::from_char('A'));
        presenter.present_ui_owned(f0, None, true).expect("f0");
        presenter.flush().expect("flush f0");

        // Frame 1: take_render_buffer must seed dirty_baseline_gen against committed frame 0!
        let mut f1 = presenter.take_render_buffer(20, 6);
        assert!(
            f1.dirty_baseline_gen().is_some(),
            "take_render_buffer must seed dirty_baseline_gen after committed frame"
        );
        f1.set(0, 0, Cell::from_char('A'));
        f1.set(2, 0, Cell::from_char('B'));
        presenter.present_ui_owned(f1, None, true).expect("f1");
        presenter.flush().expect("flush f1");

        // Frame 2: spare buffer displaced from frame 0 -> recycled back!
        let f2 = presenter.take_render_buffer(20, 6);
        assert!(f2.dirty_baseline_gen().is_some());
        assert!(
            presenter.last_async_present_duration().is_some(),
            "worker must report real non-zero async present duration"
        );
        assert!(
            presenter.estimate_memory_usage() >= 20 * 6 * 16,
            "estimate_memory_usage must include worker/in-flight/recycled buffers, got {}",
            presenter.estimate_memory_usage()
        );
        presenter.present_ui_owned(f2, None, true).expect("f2");
        presenter.begin_shutdown().expect("shutdown");
        let out = String::from_utf8_lossy(&tw.output()).into_owned();
        assert!(out.contains('A') && out.contains('B'));
    }

    #[test]
    fn pool_and_links_sync_only_on_generation_change_and_clear_remote_pool() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(10, 4);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");

        // Unchanged empty pool/links produce None payloads.
        assert!(presenter.take_pool_payload().is_none());
        assert!(presenter.take_links_payload().is_none());

        // Interning a grapheme bumps generation -> sends payload once, then None when unchanged.
        let _id = presenter.pool_mut().intern("👨‍👩‍👧‍👦", 2);
        assert!(presenter.take_pool_payload().is_some());
        assert!(presenter.take_pool_payload().is_none());

        // Clearing the pool must send a one-shot empty pool via had_remote_pool!
        presenter.pool_mut().clear();
        let cleared = presenter.take_pool_payload();
        assert!(
            cleared.as_ref().is_some_and(|p| p.is_empty()),
            "clearing main-thread GraphemePool must sync empty pool immediately"
        );
        assert!(presenter.take_pool_payload().is_none());
        presenter.begin_shutdown().expect("shutdown");
    }

    #[test]
    fn osc52_flushes_without_following_frame_and_scroll_region_notify_dedups() {
        let mut caps = TerminalCapabilities::basic();
        caps.osc52_clipboard = true;
        caps.scroll_region = true;
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::Inline { ui_height: 4 },
            crate::terminal_writer::UiAnchor::Bottom,
            caps,
        );
        writer.set_size(20, 10);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");

        // Before frame 0 completes, scroll_region_active() is conservatively true for inline scroll-region caps.
        assert!(presenter.scroll_region_active());
        // notify_resize immediately suppresses scroll_region_active locally so bursts do not flood.
        presenter.notify_resize(25, 10);
        assert!(!presenter.scroll_region_active());

        // Write OSC 52 with NO subsequent render frame and NO explicit flush: worker batch end must flush!
        presenter
            .write_osc52_set(ClipboardSelection::Clipboard, b"hello")
            .expect("osc52 set");
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !String::from_utf8_lossy(&tw.output()).contains("\x1b]52;")
            && std::time::Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(5));
        }
        let out = String::from_utf8_lossy(&tw.output()).into_owned();
        assert!(
            out.contains("\x1b]52;"),
            "OSC 52 must flush at end of batch without waiting for another frame: {out:?}"
        );
        presenter.begin_shutdown().expect("shutdown");
    }

    #[test]
    fn worker_pool_eviction_forces_resync_even_when_main_generation_unchanged() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw,
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(10, 4);
        let mut presenter = RenderThreadPresenter::start(writer).expect("start");

        // Intern once and sync so `synced_pool_gen == pool.generation()`.
        let _id = presenter.pool_mut().intern("👨‍👩‍👧‍👦", 2);
        assert!(presenter.take_pool_payload().is_some());
        assert!(presenter.take_pool_payload().is_none());

        // Simulate worker-side periodic GC evicting a grapheme slot.
        presenter
            .shared
            .pool_resync_needed
            .store(true, Ordering::Release);

        // Next cache-hit intern does NOT bump `pool.generation()`, yet
        // `take_pool_payload()` MUST still re-sync the authoritative pool!
        let _hit = presenter.pool_mut().intern("👨‍👩‍👧‍👦", 2);
        let resynced = presenter.take_pool_payload();
        assert!(
            resynced.as_ref().is_some_and(|p| !p.is_empty()),
            "worker GC eviction must trigger one-shot pool resync on next frame"
        );
        assert!(presenter.take_pool_payload().is_none());
        presenter.begin_shutdown().expect("shutdown");
    }

    #[test]
    fn shutdown_panicking_skips_queued_channel_logs_and_frames() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw.clone(),
            ScreenMode::Inline { ui_height: 2 },
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(20, 6);
        let shared = Arc::new(RenderThreadShared::default());
        shared.shutdown_panicking.store(true, Ordering::SeqCst);

        let (tx, rx) = mpsc::sync_channel::<OutMsg>(16);
        let (err_tx, _err_rx) = mpsc::sync_channel::<io::Error>(4);
        let mut buf = Buffer::new(20, 2);
        buf.set(0, 0, Cell::from_char('Z'));
        tx.send(OutMsg::Log {
            bytes: b"SHOULD_NOT_APPEAR_LOG\n".to_vec(),
            mode: SanitizeMode::Strip,
        })
        .expect("enqueue log");
        tx.send(OutMsg::RenderFrame {
            seq: 1,
            epoch: 0,
            buffer: Box::new(buf),
            pool: None,
            links: None,
            cursor: None,
            cursor_visible: false,
            full_repaint: false,
        })
        .expect("enqueue frame");
        tx.send(OutMsg::Shutdown).expect("enqueue shutdown");
        drop(tx);

        render_loop(writer, rx, err_tx, Arc::clone(&shared), None);

        let out = String::from_utf8_lossy(&tw.output()).into_owned();
        assert!(
            !out.contains("SHOULD_NOT_APPEAR_LOG"),
            "panicking shutdown must not flush queued OutMsg::Log: {out:?}"
        );
        assert!(
            !out.contains('Z'),
            "panicking shutdown must not present queued OutMsg::RenderFrame: {out:?}"
        );
    }

    #[test]
    fn discard_pending_render_advances_presented_seq() {
        let tw = TestWriter::new();
        let mut writer = TerminalWriter::new(
            tw,
            ScreenMode::AltScreen,
            crate::terminal_writer::UiAnchor::Bottom,
            TerminalCapabilities::basic(),
        );
        writer.set_size(10, 4);
        let shared = RenderThreadShared::default();
        let mut latest_render = Some(PendingRender {
            seq: 42,
            epoch: 1,
            buffer: Buffer::new(10, 4),
            pool: None,
            links: None,
            cursor: None,
            cursor_visible: false,
            full_repaint: false,
        });
        discard_pending_render(&mut latest_render, &mut writer, true, Some(&shared), None);
        assert!(latest_render.is_none());
        assert_eq!(shared.presented_seq.load(Ordering::Acquire), 42);
    }
}
