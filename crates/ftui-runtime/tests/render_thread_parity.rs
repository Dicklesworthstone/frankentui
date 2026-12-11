#![forbid(unsafe_code)]
#![cfg(feature = "render-thread")]

//! Differential parity and behavioral verification suite for Mode B
//! (`RenderThreadPresenter`) vs Mode A (`TerminalPresenter`) (bd-hv1k5.2 / .4).

use std::io::{self, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ftui_backend::BackendPresenter;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::cell::{Cell, CellAttrs, CellContent, PackedRgba, StyleFlags};
use ftui_runtime::render_thread::RenderThreadPresenter;
use ftui_runtime::terminal_presenter::TerminalPresenter;
use ftui_runtime::terminal_writer::{ScreenMode, TerminalWriter, UiAnchor};
use proptest::prelude::*;

#[derive(Clone, Default)]
struct SharedVecWriter {
    buf: Arc<Mutex<Vec<u8>>>,
}

impl SharedVecWriter {
    fn take_bytes(&self) -> Vec<u8> {
        self.buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl Write for SharedVecWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Clone)]
enum FrameOp {
    DrawAscii {
        x: u16,
        y: u16,
        ch: char,
        fg_rgb: (u8, u8, u8),
    },
    DrawEmoji {
        x: u16,
        y: u16,
    },
    DrawLink {
        x: u16,
        y: u16,
        idx: u8,
    },
    Resize {
        w: u16,
        h: u16,
    },
    Log {
        tag: u8,
    },
}

fn arb_frame_op() -> impl Strategy<Value = FrameOp> {
    prop_oneof![
        4 => (0u16..24, 0u16..8, prop::sample::select(vec!['A', 'B', 'C', 'x', '9', ' ']), (0u8..=255, 0u8..=255, 0u8..=255))
            .prop_map(|(x, y, ch, fg_rgb)| FrameOp::DrawAscii { x, y, ch, fg_rgb }),
        1 => (0u16..22, 0u16..8).prop_map(|(x, y)| FrameOp::DrawEmoji { x, y }),
        1 => (0u16..24, 0u16..8, 0u8..4).prop_map(|(x, y, idx)| FrameOp::DrawLink { x, y, idx }),
        1 => (12u16..=32, 6u16..=14).prop_map(|(w, h)| FrameOp::Resize { w, h }),
        1 => (0u8..8).prop_map(|tag| FrameOp::Log { tag }),
    ]
}

fn run_sequence<P: BackendPresenter<Error = io::Error>>(
    presenter: &mut P,
    initial_size: (u16, u16),
    ops: &[FrameOp],
) {
    let (mut w, mut h) = initial_size;
    presenter.resize(w, h);
    let mut cells: Vec<(u16, u16, char, (u8, u8, u8))> = Vec::new();
    let mut emojis: Vec<(u16, u16)> = Vec::new();
    let mut links: Vec<(u16, u16, u8)> = Vec::new();

    for op in ops {
        match *op {
            FrameOp::DrawAscii { x, y, ch, fg_rgb } => {
                cells.push((x, y, ch, fg_rgb));
            }
            FrameOp::DrawEmoji { x, y } => {
                emojis.push((x, y));
            }
            FrameOp::DrawLink { x, y, idx } => {
                links.push((x, y, idx));
            }
            FrameOp::Resize { w: nw, h: nh } => {
                w = nw;
                h = nh;
                presenter.resize(w, h);
                presenter.flush().expect("flush resize");
                continue;
            }
            FrameOp::Log { tag } => {
                presenter
                    .write_log(&format!("log-{tag}\n"))
                    .expect("write log");
                presenter.flush().expect("flush log");
                continue;
            }
        }

        presenter.begin_link_frame();
        let render_h = presenter.render_height_hint().max(1);
        let mut buf = presenter.take_render_buffer(w, render_h);
        for &(x, y, ch, (r, g, b)) in &cells {
            if x < w && y < render_h {
                buf.set(x, y, Cell::from_char(ch).with_fg(PackedRgba::rgb(r, g, b)));
            }
        }
        for &(x, y) in &emojis {
            if x.saturating_add(1) < w && y < render_h {
                let id = presenter.pool_mut().intern("🚀", 2);
                buf.set(x, y, Cell::new(CellContent::from_grapheme(id)));
            }
        }
        for &(x, y, idx) in &links {
            if x < w && y < render_h {
                let url = format!("https://example.test/{idx}");
                let link_id = presenter.pool_and_links_mut().1.register(&url);
                let mut c = Cell::from_char('L');
                c.attrs = CellAttrs::new(StyleFlags::empty(), link_id);
                buf.set(x, y, c);
            }
        }
        presenter
            .present_ui_owned(buf, None, false)
            .expect("present");
        presenter.flush().expect("flush frame");
    }

    presenter.begin_shutdown().expect("shutdown");
}

fn render_vt_screen(bytes: &[u8], w: u16, h: u16) -> String {
    let rows = std::num::NonZeroU16::new(h.max(1)).expect("non-zero rows");
    let cols = std::num::NonZeroU16::new(w.max(1)).expect("non-zero cols");
    let mut parser = vt100::Parser::new(rows, cols, 0);
    parser.process(bytes);
    parser.screen().contents()
}

proptest! {
    #![proptest_config(ProptestConfig {
        cases: 256,
        .. ProptestConfig::default()
    })]

    #[test]
    fn mode_a_and_mode_b_alt_screen_differential_parity(
        ops in prop::collection::vec(arb_frame_op(), 1..14)
    ) {
        let mut caps = TerminalCapabilities::basic();
        caps.color_depth = ftui_core::terminal_capabilities::ColorDepth::TrueColor;
        caps.osc8_hyperlinks = true;

        let out_a = SharedVecWriter::default();
        let writer_a = TerminalWriter::new(
            out_a.clone(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            caps,
        );
        let mut presenter_a = TerminalPresenter::new(writer_a);
        presenter_a.set_hyperlink_limit(8);
        run_sequence(&mut presenter_a, (24, 10), &ops);
        drop(presenter_a);

        let out_b = SharedVecWriter::default();
        let writer_b = TerminalWriter::new(
            out_b.clone(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            caps,
        );
        let mut presenter_b = RenderThreadPresenter::start(writer_b).expect("start mode B");
        presenter_b.set_hyperlink_limit(8);
        run_sequence(&mut presenter_b, (24, 10), &ops);
        drop(presenter_b);

        let (final_w, final_h) = ops.iter().rev().find_map(|op| match *op {
            FrameOp::Resize { w, h } => Some((w, h)),
            _ => None,
        }).unwrap_or((24, 10));

        let screen_a = render_vt_screen(&out_a.take_bytes(), final_w, final_h);
        let screen_b = render_vt_screen(&out_b.take_bytes(), final_w, final_h);
        prop_assert_eq!(screen_a, screen_b);
    }
}

#[test]
fn slow_worker_present_duration_feeds_last_async_present_duration() {
    struct SlowWriter;
    impl Write for SlowWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            std::thread::sleep(Duration::from_millis(5));
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut writer = TerminalWriter::new(
        SlowWriter,
        ScreenMode::AltScreen,
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    writer.set_size(20, 6);
    let mut presenter = RenderThreadPresenter::start(writer).expect("start");
    let mut buf = presenter.take_render_buffer(20, 6);
    buf.set(0, 0, Cell::from_char('Z'));
    presenter
        .present_ui_owned(buf, None, true)
        .expect("present");
    presenter.flush().expect("flush");

    let async_dur = presenter
        .last_async_present_duration()
        .expect("worker must report non-zero present duration");
    assert!(
        async_dur >= Duration::from_millis(4),
        "expected async worker duration >= 4ms for SlowWriter, got {async_dur:?}"
    );
    presenter.begin_shutdown().expect("shutdown");
}

#[cfg(feature = "crossterm-compat")]
#[test]
fn program_with_config_rejects_render_thread_flag() {
    use ftui_core::event::Event;
    use ftui_render::frame::Frame;
    use ftui_runtime::{Cmd, Model, Program, ProgramConfig};

    struct DummyModel;
    impl Model for DummyModel {
        type Message = Event;
        fn update(&mut self, _msg: Event) -> Cmd<Event> {
            Cmd::None
        }
        fn view(&self, _frame: &mut Frame) {}
    }

    let cfg = ProgramConfig::default().with_render_thread(true);
    let err = match Program::with_config(DummyModel, cfg) {
        Ok(_) => panic!("Program::with_config must reject render_thread=true"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(
        err.to_string().contains("with_config_render_thread"),
        "error should direct caller to render-thread constructor: {err}"
    );
}

#[cfg(all(feature = "native-backend", unix))]
#[test]
fn program_with_native_backend_rejects_render_thread_flag() {
    use ftui_core::event::Event;
    use ftui_render::frame::Frame;
    use ftui_runtime::{Cmd, Model, Program, ProgramConfig};

    struct DummyModel;
    impl Model for DummyModel {
        type Message = Event;
        fn update(&mut self, _msg: Event) -> Cmd<Event> {
            Cmd::None
        }
        fn view(&self, _frame: &mut Frame) {}
    }

    let cfg = ProgramConfig::default().with_render_thread(true);
    let err = match Program::with_native_backend(DummyModel, cfg) {
        Ok(_) => panic!("Program::with_native_backend must reject render_thread=true"),
        Err(err) => err,
    };
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(
        err.to_string()
            .contains("with_native_backend_render_thread"),
        "error should direct caller to render-thread constructor: {err}"
    );
}
