#![forbid(unsafe_code)]

//! Live runtime METRICS registry instrumentation tests (bd-hv1k5.12 / bd-hv1k5.15).

use ftui_core::event::Event;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::cell::Cell;
use ftui_render::frame::Frame;
use ftui_runtime::metrics_registry::{BuiltinCounter, BuiltinGauge, BuiltinHistogram, METRICS};
use ftui_runtime::program::{Cmd, Model, Program, ProgramConfig};
use ftui_runtime::terminal_writer::{ScreenMode, TerminalWriter, UiAnchor};

struct CounterModel {
    frames: u64,
}

impl Model for CounterModel {
    type Message = Event;

    fn update(&mut self, _msg: Self::Message) -> Cmd<Self::Message> {
        Cmd::None
    }

    fn view(&self, frame: &mut Frame) {
        let ch = char::from_digit((self.frames % 10) as u32, 10).unwrap_or('0');
        frame.buffer.set_raw(0, 0, Cell::from_char(ch));
    }
}

#[test]
fn headless_program_advances_render_metrics_and_terminal_writer_tracks_active_gauge() {
    let frames_before = METRICS.counter(BuiltinCounter::RenderFramesTotal).get();
    let hist_before = METRICS
        .histogram(BuiltinHistogram::RenderFrameDurationUs)
        .count();

    let mut program = Program::new_headless(CounterModel { frames: 0 }, ProgramConfig::default())
        .expect("headless program");

    const STEP_COUNT: u64 = 5;
    for i in 0..STEP_COUNT {
        program.model_mut().frames = i + 1;
        program.step_headless_frame().expect("step headless frame");
    }

    let frames_after = METRICS.counter(BuiltinCounter::RenderFramesTotal).get();
    let hist_after = METRICS
        .histogram(BuiltinHistogram::RenderFrameDurationUs)
        .count();

    assert!(
        frames_after >= frames_before + STEP_COUNT,
        "RenderFramesTotal should advance by at least {STEP_COUNT} (before={frames_before}, after={frames_after})"
    );
    assert!(
        hist_after >= hist_before + STEP_COUNT,
        "RenderFrameDurationUs histogram count should advance by at least {STEP_COUNT} (before={hist_before}, after={hist_after})"
    );

    let active_before = METRICS.gauge(BuiltinGauge::TerminalActive).get();
    {
        let _writer = TerminalWriter::new(
            Vec::<u8>::new(),
            ScreenMode::AltScreen,
            UiAnchor::Bottom,
            TerminalCapabilities::default(),
        );
        let active_during = METRICS.gauge(BuiltinGauge::TerminalActive).get();
        assert!(
            active_during > active_before,
            "TerminalActive gauge should increment while TerminalWriter is alive (before={active_before}, during={active_during})"
        );
    }
    let active_after = METRICS.gauge(BuiltinGauge::TerminalActive).get();
    assert!(
        active_after <= active_before,
        "TerminalActive gauge should decrement on TerminalWriter Drop (before={active_before}, after={active_after})"
    );

    eprintln!(
        "{{\"scenario\":\"runtime_metrics_live\",\"seed\":0,\"frames_delta\":{},\"hist_delta\":{},\"pass\":true}}",
        frames_after - frames_before,
        hist_after - hist_before
    );
}
