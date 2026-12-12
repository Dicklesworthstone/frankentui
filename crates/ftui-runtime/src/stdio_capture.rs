#![forbid(unsafe_code)]

//! Best-effort stdio capture for accidental `println!` protection.
//!
//! When a TUI application runs in inline mode, stray `println!` or `eprintln!`
//! calls from the application or its dependencies write directly to stdout/stderr,
//! corrupting the UI layout. This module provides a channel-based capture system
//! that redirects output through the [`LogSink`](crate::LogSink) → [`TerminalWriter`](crate::TerminalWriter)
//! pipeline, keeping inline mode intact.
//!
//! # How It Works
//!
//! 1. Call [`StdioCapture::install()`] to create a global capture channel.
//! 2. Use the [`ftui_println!`](crate::ftui_println) /
//!    [`ftui_eprintln!`](crate::ftui_eprintln) macros instead of `println!` /
//!    `eprintln!`.
//! 3. In the event loop, call [`StdioCapture::drain()`] to flush captured bytes
//!    through the terminal writer's log path.
//!
//! # Limitations
//!
//! This module does **not** perform file-descriptor (`dup2`/pipe) redirection
//! and cannot intercept:
//!
//! - Standard `println!()`, `eprintln!()`, or third-party crates calling them
//! - Direct `std::io::stdout().write_all()` calls
//! - Output from C libraries or FFI code
//! - Writes that bypass [`ftui_println!`](crate::ftui_println),
//!   [`ftui_eprintln!`](crate::ftui_eprintln), and [`CapturedWriter`]
//!
//! For subprocess isolation at the file-descriptor level, use
//! [`ProcessSubscription::pty(true)`](crate::ProcessSubscription::pty) or
//! `ftui-extras::pty_capture`.
//!
//! # Thread Safety
//!
//! The capture channel is globally shared behind a `Mutex`. Writers (any thread)
//! acquire the lock briefly to clone the sender, then drop it. The runtime drains
//! the receiver on the main thread during the event loop. Lock contention is
//! minimal because senders are `Send + Clone`.
//!
//! # Example
//!
//! ```rust
//! use ftui_runtime::stdio_capture::StdioCapture;
//!
//! // Install capture (typically done once at program start)
//! let capture = StdioCapture::install().unwrap();
//!
//! // Use the macro instead of println!
//! ftui_runtime::ftui_println!("Hello from captured output");
//!
//! // Drain into any Write sink (normally a LogSink wrapping TerminalWriter)
//! let mut sink = Vec::new();
//! let bytes_drained = capture.drain(&mut sink).unwrap();
//! assert!(bytes_drained > 0);
//! assert!(String::from_utf8_lossy(&sink).contains("Hello from captured output"));
//!
//! // Capture is removed when guard is dropped
//! drop(capture);
//! ```

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

/// Default bounded capacity of the global stdio capture channel.
pub const DEFAULT_CAPTURE_CAPACITY: usize = 4096;

#[derive(Clone)]
struct CaptureSlot {
    id: u64,
    tx: mpsc::SyncSender<Vec<u8>>,
    wakeup: Option<Arc<dyn Fn() + Send + Sync>>,
}

/// Global sender + optional event-loop wakeup hook for the capture channel.
///
/// When `Some`, captured output is routed through the bounded channel.
/// When `None`, macros fall back to regular stdout/stderr.
static CAPTURE_TX: Mutex<Option<CaptureSlot>> = Mutex::new(None);
static NEXT_CAPTURE_ID: AtomicU64 = AtomicU64::new(1);
static CAPTURE_PENDING: AtomicBool = AtomicBool::new(false);
static DROPPED_MESSAGES: AtomicU64 = AtomicU64::new(0);
static DROPPED_BYTES: AtomicU64 = AtomicU64::new(0);

/// Error type for stdio capture operations.
#[derive(Debug)]
pub enum StdioCaptureError {
    /// A capture is already installed. Only one can be active at a time.
    AlreadyInstalled,
    /// The internal mutex was poisoned (another thread panicked while holding it).
    PoisonedLock,
}

impl std::fmt::Display for StdioCaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AlreadyInstalled => write!(f, "stdio capture is already installed"),
            Self::PoisonedLock => write!(f, "stdio capture lock was poisoned"),
        }
    }
}

impl std::error::Error for StdioCaptureError {}

/// Guard that owns the receiving end of the capture channel.
///
/// While this guard exists, calls to [`ftui_println!`](crate::ftui_println)
/// and [`ftui_eprintln!`](crate::ftui_eprintln)
/// route their output through the capture channel instead of stdout/stderr.
///
/// Call [`drain()`](Self::drain) periodically (e.g., each event-loop iteration)
/// to forward captured bytes to the terminal writer's log path.
///
/// When dropped, the global sender is removed and macros fall back to
/// regular stdout/stderr.
pub struct StdioCapture {
    id: u64,
    rx: mpsc::Receiver<Vec<u8>>,
}

impl std::fmt::Debug for StdioCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StdioCapture")
            .field("installed", &true)
            .field("dropped_messages", &self.dropped_messages())
            .field("dropped_bytes", &self.dropped_bytes())
            .finish()
    }
}

impl StdioCapture {
    /// Install the global stdio capture using [`DEFAULT_CAPTURE_CAPACITY`].
    ///
    /// Only one capture can be active at a time. Returns an error if a capture
    /// is already installed. Recovers cleanly from a poisoned internal mutex.
    ///
    /// # Errors
    ///
    /// - [`StdioCaptureError::AlreadyInstalled`] if called twice without dropping.
    pub fn install() -> Result<Self, StdioCaptureError> {
        Self::install_with_capacity(DEFAULT_CAPTURE_CAPACITY)
    }

    /// Install the global stdio capture with an explicit bounded channel capacity.
    ///
    /// A zero capacity is clamped to `1`. When the channel saturates, further
    /// captures are dropped and counted via [`Self::dropped_messages`] and
    /// [`Self::dropped_bytes`] rather than growing unboundedly or falling back
    /// to raw stdout over an active terminal UI.
    pub fn install_with_capacity(capacity: usize) -> Result<Self, StdioCaptureError> {
        let mut guard = match CAPTURE_TX.lock() {
            Ok(g) => g,
            Err(poisoned) => {
                CAPTURE_TX.clear_poison();
                poisoned.into_inner()
            }
        };

        if guard.is_some() {
            return Err(StdioCaptureError::AlreadyInstalled);
        }

        let (tx, rx) = mpsc::sync_channel(capacity.max(1));
        let id = NEXT_CAPTURE_ID.fetch_add(1, Ordering::Relaxed);
        DROPPED_MESSAGES.store(0, Ordering::Release);
        DROPPED_BYTES.store(0, Ordering::Release);
        CAPTURE_PENDING.store(false, Ordering::SeqCst);
        *guard = Some(CaptureSlot {
            id,
            tx,
            wakeup: None,
        });

        Ok(Self { id, rx })
    }

    /// Attach or replace a wakeup callback invoked after captured output is
    /// enqueued so an idle event loop can drain promptly.
    pub fn set_wakeup_hook(&self, wakeup: Option<Arc<dyn Fn() + Send + Sync>>) {
        let mut guard = CAPTURE_TX
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(slot) = guard.as_mut()
            && slot.id == self.id
        {
            slot.wakeup = wakeup;
        }
    }

    /// Returns `true` if captured bytes are likely waiting to be drained.
    #[inline]
    #[must_use]
    pub fn has_pending(&self) -> bool {
        CAPTURE_PENDING.load(Ordering::SeqCst)
    }

    /// Number of captured messages dropped due to channel backpressure since
    /// this capture guard was installed.
    #[inline]
    #[must_use]
    pub fn dropped_messages(&self) -> u64 {
        DROPPED_MESSAGES.load(Ordering::Acquire)
    }

    /// Total bytes dropped due to channel backpressure since this capture guard
    /// was installed.
    #[inline]
    #[must_use]
    pub fn dropped_bytes(&self) -> u64 {
        DROPPED_BYTES.load(Ordering::Acquire)
    }

    /// Check whether a capture is currently installed.
    pub fn is_installed() -> bool {
        CAPTURE_TX
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .is_some()
    }

    /// Drain all pending captured output into the given sink.
    ///
    /// Returns the total number of bytes written. This is non-blocking: it
    /// processes all messages currently in the channel and returns immediately.
    ///
    /// Typical usage passes a [`LogSink`](crate::LogSink) wrapping the
    /// [`TerminalWriter`](crate::TerminalWriter), so captured output flows
    /// through sanitization and the one-writer rule.
    pub fn drain<W: Write>(&self, sink: &mut W) -> io::Result<usize> {
        CAPTURE_PENDING.store(false, Ordering::SeqCst);
        let mut total = 0;
        while let Ok(bytes) = self.rx.try_recv() {
            if let Err(err) = sink.write_all(&bytes) {
                // Preserve pending status when a partial drain fails so callers
                // still observe unread messages remaining in `self.rx`.
                CAPTURE_PENDING.store(true, Ordering::SeqCst);
                return Err(err);
            }
            total += bytes.len();
        }
        Ok(total)
    }

    /// Drain pending output, returning it as a `String`.
    ///
    /// Useful for testing. Invalid UTF-8 is replaced with U+FFFD.
    pub fn drain_to_string(&self) -> String {
        let mut buf = Vec::new();
        let _ = self.drain(&mut buf);
        String::from_utf8_lossy(&buf).into_owned()
    }
}

impl Drop for StdioCapture {
    fn drop(&mut self) {
        // Remove the global sender so macros fall back to stdout/stderr.
        //
        // Poison recovery rather than `if let Ok`: the guarded value is an
        // `Option<CaptureSlot>`, so a panic cannot leave it half-updated, and
        // skipping this leaves the sender installed with its receiver already
        // destroyed - the exact state `try_capture` has to clean up after.
        {
            let mut guard = CAPTURE_TX
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if guard.as_ref().is_some_and(|slot| slot.id == self.id) {
                *guard = None;
                CAPTURE_PENDING.store(false, Ordering::SeqCst);
            }
        }
        // Drain any remaining messages to prevent channel leak.
        while self.rx.try_recv().is_ok() {}
    }
}

/// Try to send bytes through the capture channel.
///
/// Returns `true` if a live capture handled the write (including bounded
/// backpressure drops, which preserve the one-writer rule instead of falling
/// back to raw stdout over an active terminal UI), and `false` when no capture
/// is installed or the installed sender has no receiver left. Callers fall back
/// to direct stdout/stderr only on `false`.
///
/// This function is designed to be called from the
/// [`ftui_println!`](crate::ftui_println) and
/// [`ftui_eprintln!`](crate::ftui_eprintln) macros.
pub fn try_capture(bytes: &[u8]) -> bool {
    // Clone the sender + wakeup handle and release CAPTURE_TX BEFORE allocating
    // or sending so concurrent writers do not serialize behind the mutex.
    let slot = {
        let guard = CAPTURE_TX
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard.clone()
    };

    let Some(slot) = slot else {
        return false;
    };

    match slot.tx.try_send(bytes.to_vec()) {
        Ok(()) => {
            CAPTURE_PENDING.store(true, Ordering::SeqCst);
            if let Some(wakeup) = slot.wakeup {
                wakeup();
            }
            true
        }
        Err(mpsc::TrySendError::Full(dropped)) => {
            DROPPED_MESSAGES.fetch_add(1, Ordering::Relaxed);
            DROPPED_BYTES.fetch_add(dropped.len() as u64, Ordering::Relaxed);
            CAPTURE_PENDING.store(true, Ordering::SeqCst);
            if let Some(wakeup) = slot.wakeup {
                wakeup();
            }
            // Keep one-writer integrity: a saturated capture channel must NOT
            // bypass into raw stdout over an active terminal UI.
            true
        }
        Err(mpsc::TrySendError::Disconnected(_)) => {
            // Receiver is gone: clear the stale slot if it is still ours and
            // report `false` so callers fall back to stdout/stderr.
            let mut guard = CAPTURE_TX
                .lock()
                .unwrap_or_else(|poison| poison.into_inner());
            if guard.as_ref().is_some_and(|cur| cur.id == slot.id) {
                *guard = None;
                CAPTURE_PENDING.store(false, Ordering::SeqCst);
            }
            false
        }
    }
}

/// A [`Write`] adapter that sends bytes through the capture channel.
///
/// If no capture is installed, writes are silently accepted (bytes discarded).
/// This implements the "black hole" pattern: callers never see errors from
/// the capture infrastructure itself.
pub struct CapturedWriter;

impl Write for CapturedWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        try_capture(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Like `println!` but routes output through ftui's stdio capture system.
///
/// If capture is installed, output goes to the capture channel and will be
/// drained by the runtime through [`LogSink`](crate::LogSink) →
/// [`TerminalWriter::write_log()`](crate::TerminalWriter::write_log).
///
/// If capture is **not** installed, falls back to regular `println!`.
///
/// # Example
///
/// ```rust
/// use ftui_runtime::stdio_capture::StdioCapture;
///
/// let capture = StdioCapture::install().unwrap();
/// ftui_runtime::ftui_println!("count = {}", 42);
///
/// let output = capture.drain_to_string();
/// assert!(output.contains("count = 42"));
/// ```
#[macro_export]
macro_rules! ftui_println {
    () => {
        $crate::ftui_println!("")
    };
    ($($arg:tt)*) => {{
        let msg = ::std::format!("{}\n", ::std::format_args!($($arg)*));
        if !$crate::stdio_capture::try_capture(msg.as_bytes()) {
            ::std::print!("{}", msg);
        }
    }};
}

/// Like `eprintln!` but routes output through ftui's stdio capture system.
///
/// Behaves identically to [`ftui_println!`](crate::ftui_println) when capture
/// is installed.
/// Falls back to `eprintln!` (stderr) when capture is not installed.
#[macro_export]
macro_rules! ftui_eprintln {
    () => {
        $crate::ftui_eprintln!("")
    };
    ($($arg:tt)*) => {{
        let msg = ::std::format!("{}\n", ::std::format_args!($($arg)*));
        if !$crate::stdio_capture::try_capture(msg.as_bytes()) {
            ::std::eprint!("{}", msg);
        }
    }};
}

#[cfg(test)]
pub(crate) fn lock_capture_for_test() -> std::sync::MutexGuard<'static, ()> {
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    let guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    CAPTURE_TX.clear_poison();
    *CAPTURE_TX.lock().unwrap_or_else(|e| e.into_inner()) = None;
    guard
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Helper: acquire the serialization lock and ensure no leftover capture.
    fn serial() -> std::sync::MutexGuard<'static, ()> {
        super::lock_capture_for_test()
    }

    #[test]
    fn install_recovers_from_poisoned_lock_without_clear_poison() {
        let _g = serial();
        let _ = std::thread::spawn(|| {
            let _held = CAPTURE_TX.lock().unwrap_or_else(|e| e.into_inner());
            panic!("poison CAPTURE_TX before install");
        })
        .join();
        assert!(CAPTURE_TX.is_poisoned());

        // Production install() must recover cleanly instead of trapping forever.
        let capture = StdioCapture::install().expect("install must recover from poisoned lock");
        assert!(!CAPTURE_TX.is_poisoned());
        assert!(try_capture(b"recovered-install\n"));
        assert_eq!(capture.drain_to_string(), "recovered-install\n");
    }

    #[test]
    fn try_capture_reports_failure_when_the_receiver_is_gone() {
        let _g = serial();

        // A sender installed with no receiver behind it: the state a
        // `StdioCapture` leaves if its `Drop` could not clear the global slot.
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(8);
        drop(rx);
        *CAPTURE_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(CaptureSlot {
            id: 999_999,
            tx,
            wakeup: None,
        });

        assert!(
            !try_capture(b"vanished\n"),
            "bytes that reached no receiver were not captured, and saying \
             otherwise makes ftui_println! skip its stdout fallback"
        );
        assert!(
            !StdioCapture::is_installed(),
            "the dead sender should have been cleared, not left to claim a \
             capture is running"
        );
    }

    #[test]
    fn a_poisoned_lock_does_not_disable_an_installed_capture() {
        let _g = serial();
        let capture = StdioCapture::install().expect("install");

        let _ = std::thread::spawn(|| {
            let _held = CAPTURE_TX.lock().unwrap_or_else(|e| e.into_inner());
            panic!("poison CAPTURE_TX on purpose");
        })
        .join();
        assert!(
            CAPTURE_TX.is_poisoned(),
            "the panic should have poisoned it"
        );

        // The guarded value is an `Option<Sender>`, which a panic cannot leave
        // half-written, so poison here says nothing about the capture's health.
        // Treating it as fatal rerouted every later line to raw stdout - in
        // inline mode, which is the corruption this module exists to prevent -
        // and left the capture unusable for the rest of the process.
        assert!(StdioCapture::is_installed());
        assert!(try_capture(b"still captured\n"));
        assert_eq!(capture.drain_to_string(), "still captured\n");

        // And teardown still reaches the global slot.
        drop(capture);
        assert!(
            !StdioCapture::is_installed(),
            "Drop must clear the sender even when the lock is poisoned"
        );
        CAPTURE_TX.clear_poison();
    }

    #[test]
    fn install_and_drop_lifecycle() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();
        assert!(StdioCapture::is_installed());
        drop(capture);
        assert!(!StdioCapture::is_installed());
    }

    #[test]
    fn double_install_returns_error() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();
        let result = StdioCapture::install();
        assert!(matches!(
            result.unwrap_err(),
            StdioCaptureError::AlreadyInstalled
        ));
        drop(capture);
    }

    #[test]
    fn reinstall_after_drop() {
        let _g = serial();
        {
            let _c = StdioCapture::install().unwrap();
        }
        // Should succeed after previous capture was dropped
        let capture = StdioCapture::install().unwrap();
        assert!(StdioCapture::is_installed());
        drop(capture);
    }

    #[test]
    fn try_capture_without_install_returns_false() {
        let _g = serial();
        assert!(!try_capture(b"hello"));
    }

    #[test]
    fn try_capture_with_install_returns_true() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();
        assert!(try_capture(b"hello"));
        drop(capture);
    }

    #[test]
    fn drain_returns_captured_bytes() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        try_capture(b"hello ");
        try_capture(b"world\n");

        let mut sink = Vec::new();
        let bytes = capture.drain(&mut sink).unwrap();
        assert_eq!(bytes, 12); // "hello " + "world\n"
        assert_eq!(&sink, b"hello world\n");

        drop(capture);
    }

    #[test]
    fn drain_to_string_works() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        try_capture(b"test message\n");

        let output = capture.drain_to_string();
        assert_eq!(output, "test message\n");

        drop(capture);
    }

    #[test]
    fn drain_empty_returns_zero() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        let mut sink = Vec::new();
        let bytes = capture.drain(&mut sink).unwrap();
        assert_eq!(bytes, 0);
        assert!(sink.is_empty());

        drop(capture);
    }

    #[test]
    fn multiple_drains_are_incremental() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        try_capture(b"first\n");
        let s1 = capture.drain_to_string();
        assert_eq!(s1, "first\n");

        try_capture(b"second\n");
        let s2 = capture.drain_to_string();
        assert_eq!(s2, "second\n");

        // Nothing left
        let s3 = capture.drain_to_string();
        assert!(s3.is_empty());

        drop(capture);
    }

    #[test]
    fn captured_writer_implements_write() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        let mut w = CapturedWriter;
        write!(w, "via writer").unwrap();

        let output = capture.drain_to_string();
        assert_eq!(output, "via writer");

        drop(capture);
    }

    #[test]
    fn captured_writer_without_install_is_silent() {
        let _g = serial();
        let mut w = CapturedWriter;
        let result = write!(w, "discarded");
        assert!(result.is_ok()); // Never errors
    }

    #[test]
    fn ftui_println_macro_captures() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        ftui_println!("formatted: {}", 42);

        let output = capture.drain_to_string();
        assert_eq!(output, "formatted: 42\n");

        drop(capture);
    }

    #[test]
    fn ftui_eprintln_macro_captures() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        ftui_eprintln!("error: {}", "oops");

        let output = capture.drain_to_string();
        assert_eq!(output, "error: oops\n");

        drop(capture);
    }

    #[test]
    fn ftui_println_empty() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        ftui_println!();

        let output = capture.drain_to_string();
        assert_eq!(output, "\n");

        drop(capture);
    }

    #[test]
    fn concurrent_writers() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        let handles: Vec<_> = (0..4)
            .map(|i| {
                std::thread::spawn(move || {
                    for j in 0..10 {
                        let msg = format!("thread-{i}-msg-{j}\n");
                        try_capture(msg.as_bytes());
                    }
                })
            })
            .collect();

        for h in handles {
            h.join().unwrap();
        }

        let output = capture.drain_to_string();

        // All 40 messages should be captured
        let line_count = output.lines().count();
        assert_eq!(
            line_count, 40,
            "Expected 40 lines from 4 threads x 10 messages, got {line_count}"
        );

        // Each thread's messages should be present
        for i in 0..4 {
            for j in 0..10 {
                assert!(
                    output.contains(&format!("thread-{i}-msg-{j}")),
                    "Missing thread-{i}-msg-{j}"
                );
            }
        }

        drop(capture);
    }

    #[test]
    fn drop_cleans_up_remaining_messages() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();
        try_capture(b"orphaned message\n");
        drop(capture); // Should not leak

        // A new install should work cleanly
        let capture2 = StdioCapture::install().unwrap();
        let output = capture2.drain_to_string();
        assert!(
            output.is_empty(),
            "New capture should not see messages from previous"
        );
        drop(capture2);
    }

    #[test]
    fn error_display() {
        // No global state needed for this test
        let e = StdioCaptureError::AlreadyInstalled;
        assert_eq!(e.to_string(), "stdio capture is already installed");

        let e = StdioCaptureError::PoisonedLock;
        assert_eq!(e.to_string(), "stdio capture lock was poisoned");
    }

    #[test]
    fn binary_data_captured() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        let binary = vec![0u8, 1, 2, 255, 254, 253];
        try_capture(&binary);

        let mut sink = Vec::new();
        capture.drain(&mut sink).unwrap();
        assert_eq!(sink, binary);

        drop(capture);
    }

    #[test]
    fn large_message_captured() {
        let _g = serial();
        let capture = StdioCapture::install().unwrap();

        let large = "x".repeat(1_000_000);
        try_capture(large.as_bytes());

        let output = capture.drain_to_string();
        assert_eq!(output.len(), 1_000_000);

        drop(capture);
    }
}
