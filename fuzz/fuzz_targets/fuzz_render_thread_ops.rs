#![no_main]

use std::io::{self, Write};

use arbitrary::Arbitrary;
use ftui_backend::BackendPresenter;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::cell::Cell;
use ftui_runtime::{RenderThreadPresenter, ScreenMode, TerminalWriter, UiAnchor};
use libfuzzer_sys::fuzz_target;

struct SinkWriter;

impl Write for SinkWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Debug, Arbitrary)]
enum PresenterOp {
    Present { ch: u8, cursor_visible: bool },
    PresentOwned { ch: u8, cursor_visible: bool },
    WriteLog(String),
    NotifyResize { cols: u8, rows: u8 },
    Resize { cols: u8, rows: u8 },
    Gc,
    CheckError,
}

#[derive(Debug, Arbitrary)]
struct RenderThreadInput {
    inline: bool,
    init_cols: u8,
    init_rows: u8,
    ops: Vec<PresenterOp>,
}

fuzz_target!(|input: RenderThreadInput| {
    let mut cols = u16::from(input.init_cols % 60) + 4;
    let mut rows = u16::from(input.init_rows % 24) + 4;
    let mode = if input.inline {
        ScreenMode::Inline {
            ui_height: (rows / 2).max(1),
        }
    } else {
        ScreenMode::AltScreen
    };

    let mut writer = TerminalWriter::new(
        SinkWriter,
        mode,
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    writer.set_size(cols, rows);
    let Ok(mut presenter) = RenderThreadPresenter::start(writer) else {
        return;
    };

    for op in input.ops.into_iter().take(16) {
        match op {
            PresenterOp::Present { ch, cursor_visible } => {
                let render_h = presenter.render_height_hint().max(1);
                let mut buf = Buffer::new(cols, render_h);
                buf.set_raw(0, 0, Cell::from_char(char::from(b'A' + (ch % 26))));
                let _ = presenter.present_ui(&buf, None, cursor_visible);
            }
            PresenterOp::PresentOwned { ch, cursor_visible } => {
                let render_h = presenter.render_height_hint().max(1);
                let mut buf = presenter.take_render_buffer(cols, render_h);
                buf.set_raw(0, 0, Cell::from_char(char::from(b'a' + (ch % 26))));
                let _ = presenter.present_ui_owned(buf, None, cursor_visible);
            }
            PresenterOp::WriteLog(msg) => {
                let clipped: String = msg.chars().take(128).collect();
                let _ = presenter.write_log(&clipped);
            }
            PresenterOp::NotifyResize { cols: c, rows: r } => {
                let nc = u16::from(c % 60) + 4;
                let nr = u16::from(r % 24) + 4;
                presenter.notify_resize(nc, nr);
            }
            PresenterOp::Resize { cols: c, rows: r } => {
                cols = u16::from(c % 60) + 4;
                rows = u16::from(r % 24) + 4;
                presenter.resize(cols, rows);
            }
            PresenterOp::Gc => presenter.gc(),
            PresenterOp::CheckError => {
                let _ = presenter.check_error();
            }
        }
    }
    drop(presenter);
});
