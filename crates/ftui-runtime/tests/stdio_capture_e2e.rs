#![forbid(unsafe_code)]
#![cfg(feature = "stdio-capture")]

//! Integration tests for bounded `StdioCapture` saturation, wakeup hooks,
//! shutdown ordering, and `EvidenceSink` stdout one-writer serialization
//! (bd-hv1k5.3 / .4).

use std::collections::VecDeque;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ftui_backend::{BackendEventSource, BackendFeatures, BackendPresenter};
use ftui_core::event::Event;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::diff::BufferDiff;
use ftui_render::frame::Frame;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_runtime::evidence_sink::{EvidenceSink, EvidenceSinkConfig};
use ftui_runtime::stdio_capture::{StdioCapture, try_capture};
use ftui_runtime::{Cmd, Model, Program, ProgramConfig};

static CAPTURE_TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial_capture_guard() -> std::sync::MutexGuard<'static, ()> {
    CAPTURE_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[test]
fn bounded_capture_drops_excess_without_falling_back_to_stdout() {
    let _g = serial_capture_guard();
    let cap = StdioCapture::install_with_capacity(64).expect("install bounded capture");
    let total = 10_000usize;
    for i in 0..total {
        let msg = format!("burst-line-{i}\n");
        // Must stay true even when full so ftui_println! never falls back to raw stdout!
        assert!(
            try_capture(msg.as_bytes()),
            "bounded saturation must preserve one-writer rule and not fall back to raw stdout"
        );
    }

    assert_eq!(cap.dropped_messages(), (total - 64) as u64);
    assert!(cap.dropped_bytes() > 0);
    assert!(cap.has_pending());

    let mut out = Vec::new();
    let drained = cap.drain(&mut out).expect("drain");
    assert!(drained > 0);
    assert!(!cap.has_pending());
    let text = String::from_utf8_lossy(&out);
    assert_eq!(text.lines().count(), 64);
    drop(cap);
    assert!(!StdioCapture::is_installed());
}

#[test]
fn wakeup_hook_fires_promptly_on_capture() {
    let _g = serial_capture_guard();
    let cap = StdioCapture::install_with_capacity(32).expect("install");
    let wakeups = Arc::new(AtomicUsize::new(0));
    let wakeups_clone = Arc::clone(&wakeups);
    cap.set_wakeup_hook(Some(Arc::new(move || {
        wakeups_clone.fetch_add(1, Ordering::SeqCst);
    })));

    let start = Instant::now();
    assert!(try_capture(b"wake-me\n"));
    let elapsed = start.elapsed();

    assert_eq!(wakeups.load(Ordering::SeqCst), 1);
    assert!(
        elapsed < Duration::from_millis(25),
        "wakeup hook latency must be <25ms, got {elapsed:?}"
    );
    assert!(cap.has_pending());
    assert_eq!(cap.drain_to_string(), "wake-me\n");
    assert!(!cap.has_pending());
}

#[test]
fn stdio_capture_stays_installed_during_presenter_begin_shutdown() {
    let _g = serial_capture_guard();

    struct QuitModel;
    impl Model for QuitModel {
        type Message = Event;
        fn init(&mut self) -> Cmd<Event> {
            Cmd::Quit
        }
        fn update(&mut self, _msg: Event) -> Cmd<Event> {
            Cmd::None
        }
        fn view(&self, _frame: &mut Frame) {}
    }

    struct EmptyEvents {
        queue: VecDeque<Event>,
    }
    impl BackendEventSource for EmptyEvents {
        type Error = io::Error;
        fn size(&self) -> io::Result<(u16, u16)> {
            Ok((40, 10))
        }
        fn set_features(&mut self, _features: BackendFeatures) -> io::Result<()> {
            Ok(())
        }
        fn poll_event(&mut self, _timeout: Duration) -> io::Result<bool> {
            Ok(!self.queue.is_empty())
        }
        fn read_event(&mut self) -> io::Result<Option<Event>> {
            Ok(self.queue.pop_front())
        }
    }

    struct ShutdownSpyPresenter {
        caps: TerminalCapabilities,
        pool: GraphemePool,
        links: LinkRegistry,
        captured_during_shutdown: Arc<AtomicBool>,
    }
    impl BackendPresenter for ShutdownSpyPresenter {
        type Error = io::Error;
        fn capabilities(&self) -> &TerminalCapabilities {
            &self.caps
        }
        fn write_log(&mut self, _text: &str) -> io::Result<()> {
            Ok(())
        }
        fn present_ui(
            &mut self,
            _buf: &Buffer,
            _diff: Option<&BufferDiff>,
            _full: bool,
        ) -> io::Result<()> {
            Ok(())
        }
        fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
            (&mut self.pool, &mut self.links)
        }
        fn pool_mut(&mut self) -> &mut GraphemePool {
            &mut self.pool
        }
        fn begin_shutdown(&mut self) -> io::Result<()> {
            // A background thread calling ftui_println! while presenter.begin_shutdown()
            // is flushing/tearing down MUST still be captured (not fall back to raw stdout).
            let captured = try_capture(b"late-log-during-shutdown\n");
            self.captured_during_shutdown
                .store(captured, Ordering::SeqCst);
            Ok(())
        }
    }

    let captured_during_shutdown = Arc::new(AtomicBool::new(false));
    let presenter = ShutdownSpyPresenter {
        caps: TerminalCapabilities::basic(),
        pool: GraphemePool::new(),
        links: LinkRegistry::new(),
        captured_during_shutdown: Arc::clone(&captured_during_shutdown),
    };
    let config = ProgramConfig::default().with_stdio_capture(true);
    let mut program = Program::with_event_source(
        QuitModel,
        EmptyEvents {
            queue: VecDeque::new(),
        },
        BackendFeatures::default(),
        presenter,
        config,
    )
    .expect("construct program");

    program.run().expect("run program");
    assert!(
        captured_during_shutdown.load(Ordering::SeqCst),
        "StdioCapture must remain installed throughout presenter.begin_shutdown()"
    );
    assert!(
        !StdioCapture::is_installed(),
        "StdioCapture must be released once shutdown completes"
    );
}

#[test]
fn evidence_sink_stdout_write_serializes_with_terminal_output_lock() {
    let sink = EvidenceSink::from_config(&EvidenceSinkConfig::enabled_stdout())
        .expect("from_config")
        .expect("enabled");
    // Re-entrant lock acquisition on the same thread must not deadlock.
    let _outer = ftui_core::session_teardown::terminal_output_lock();
    sink.write_jsonl(r#"{"event":"reentrant_lock_smoke"}"#)
        .expect("stdout evidence write under terminal_output_lock");
    sink.flush().expect("flush");
}

#[test]
fn partial_drain_write_error_preserves_has_pending_and_remaining_messages() {
    let _serial = serial_capture_guard();
    let capture = StdioCapture::install().expect("install capture");
    assert!(try_capture(b"first-msg\n"));
    assert!(try_capture(b"second-msg\n"));
    assert!(capture.has_pending());

    struct FailingWriter;
    impl io::Write for FailingWriter {
        fn write(&mut self, _buf: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "injected write error",
            ))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let err = capture
        .drain(&mut FailingWriter)
        .expect_err("failing writer must surface error");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
    assert!(
        capture.has_pending(),
        "partial drain error must keep has_pending() true while unread messages remain"
    );
    let remaining = capture.drain_to_string();
    assert!(remaining.contains("second-msg"));
}

#[test]
fn headless_program_allows_stdout_evidence_sink_even_on_tty() {
    struct HeadlessSmokeModel;
    impl Model for HeadlessSmokeModel {
        type Message = Event;
        fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
            Cmd::none()
        }
        fn view(&self, _frame: &mut Frame) {}
    }

    let config =
        ProgramConfig::default().with_evidence_sink(EvidenceSinkConfig::enabled_stdout());
    let program = Program::new_headless(HeadlessSmokeModel, config);
    assert!(
        program.is_ok(),
        "Program::new_headless does not write UI to stdout and must allow stdout evidence sink: {:?}",
        program.err()
    );
}
