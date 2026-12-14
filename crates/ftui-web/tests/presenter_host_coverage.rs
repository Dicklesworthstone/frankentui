#![forbid(unsafe_code)]

//! FrankenOS UCR-11 (`bd-fos-ucr-11-9rj`, ref `frankenos/fos-fyo2k`):
//! Exported-boundary presenter coverage on the Web/WASM `StepProgram` host.
//!
//! Enters strictly through the exported `ftui_web::{StepProgram, WebBackend,
//! WebBackendError, WebPresenter}` and `ftui_backend::BackendPresenter`
//! boundary, using the same deterministic fixture and independent
//! expected-result oracle as `crates/ftui/tests/presenter_host_coverage.rs`.

use ftui_backend::{BackendEventSource, BackendPresenter};
use ftui_core::event::{Event, KeyCode, KeyEvent};
use ftui_core::geometry::Rect;
use ftui_core::terminal_capabilities::TerminalCapabilities;
use ftui_render::buffer::Buffer;
use ftui_render::diff::BufferDiff;
use ftui_render::frame::Frame;
use ftui_render::grapheme_pool::GraphemePool;
use ftui_render::link_registry::LinkRegistry;
use ftui_runtime::{Cmd, Model};
use ftui_web::step_program::StepProgram;
use ftui_web::{WebBackend, WebBackendError, WebPresenter};

const INITIAL_COLS: u16 = 48;
const INITIAL_ROWS: u16 = 6;
const RESIZED_COLS: u16 = 52;
const RESIZED_ROWS: u16 = 8;

const SENTINEL_FRAME_PREFIX: &str = "UCR11-FRAME:";
const SENTINEL_SIZE_PREFIX: &str = "UCR11-SIZE:";
const SENTINEL_TAG_PREFIX: &str = "UCR11-TAG:";
const SENTINEL_LOG_INIT_RAW: &str = "UCR11-LOG-INIT:ok\x1b[2J";
const SENTINEL_LOG_INIT_CLEAN: &str = "UCR11-LOG-INIT:ok";
const SENTINEL_LOG_STEP_1: &str = "UCR11-LOG-STEP:1";
const SENTINEL_LOG_SGR_RAW: &str = "UCR11-LOG-SGR:\x1b[32mok\x1b[2J";
const SENTINEL_LOG_SGR_CLEAN: &str = "UCR11-LOG-SGR:\x1b[32mok";
const SENTINEL_SHUTDOWN: &str = "UCR11-SHUTDOWN:done";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailAt {
    None,
    Present,
    PresentOnce,
    Log,
    LogAfter(usize),
    Flush,
    BeginShutdown,
}

struct Ucr11WebFixtureModel {
    count: u32,
    state_size: (u16, u16),
    errors: Vec<String>,
    shutdown_calls: usize,
    emit_batch_on_error: bool,
    error_batch_tags: Vec<&'static str>,
}

impl Ucr11WebFixtureModel {
    const fn new(initial_size: (u16, u16)) -> Self {
        Self {
            count: 0,
            state_size: initial_size,
            errors: Vec::new(),
            shutdown_calls: 0,
            emit_batch_on_error: false,
            error_batch_tags: Vec::new(),
        }
    }
}

fn draw_ascii_row(frame: &mut Frame, area: Rect, text: &str) {
    use ftui_render::cell::Cell;
    if area.height == 0 || area.width == 0 {
        return;
    }
    for (i, ch) in text.chars().take(usize::from(area.width)).enumerate() {
        let x = area.x.saturating_add(u16::try_from(i).unwrap_or(u16::MAX));
        frame.buffer.set(x, area.y, Cell::from_char(ch));
    }
}

impl Model for Ucr11WebFixtureModel {
    type Message = Event;

    fn init(&mut self) -> Cmd<Self::Message> {
        Cmd::log(SENTINEL_LOG_INIT_RAW)
    }

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            Event::Key(KeyEvent {
                code: KeyCode::Char('+'),
                ..
            }) => {
                self.count += 1;
                Cmd::batch(vec![
                    Cmd::log(format!("UCR11-LOG-STEP:{}", self.count)),
                    Cmd::log_sgr_only(SENTINEL_LOG_SGR_RAW),
                ])
            }
            Event::Key(KeyEvent {
                code: KeyCode::Char('1'),
                ..
            }) => {
                self.error_batch_tags.push("first");
                Cmd::none()
            }
            Event::Key(KeyEvent {
                code: KeyCode::Char('2'),
                ..
            }) => {
                self.error_batch_tags.push("second");
                Cmd::none()
            }
            Event::Resize { width, height } => {
                self.state_size = (width, height);
                Cmd::none()
            }
            Event::Key(KeyEvent {
                code: KeyCode::Char('q'),
                ..
            }) => Cmd::quit(),
            _ => Cmd::none(),
        }
    }

    fn view(&self, frame: &mut Frame) {
        let w = frame.width();
        let h = frame.height();
        let rows = [
            format!("{SENTINEL_FRAME_PREFIX}count={}", self.count),
            format!(
                "{SENTINEL_SIZE_PREFIX}{w}x{h} state={}x{}",
                self.state_size.0, self.state_size.1
            ),
            format!("{SENTINEL_TAG_PREFIX}c{}-w{w}-h{h}", self.count),
        ];
        for (idx, line) in rows.iter().enumerate() {
            let y = u16::try_from(idx).unwrap_or(u16::MAX);
            if y >= h {
                break;
            }
            draw_ascii_row(frame, Rect::new(0, y, w, 1), line);
        }
    }

    fn on_error(&mut self, msg: &str) -> Cmd<Self::Message> {
        self.errors.push(msg.to_owned());
        if self.emit_batch_on_error {
            Cmd::batch(vec![
                Cmd::msg(Event::Key(KeyEvent::new(KeyCode::Char('1')))),
                Cmd::msg(Event::Key(KeyEvent::new(KeyCode::Char('2')))),
            ])
        } else {
            Cmd::none()
        }
    }

    fn on_shutdown(&mut self) -> Cmd<Self::Message> {
        self.shutdown_calls += 1;
        Cmd::log(SENTINEL_SHUTDOWN)
    }
}

/// Independent expected-result oracle computed directly from fixture inputs.
fn expected_frame_rows(
    count: u32,
    frame_cols: u16,
    frame_rows: u16,
    state_size: (u16, u16),
) -> Vec<String> {
    let lines = [
        format!("{SENTINEL_FRAME_PREFIX}count={count}"),
        format!(
            "{SENTINEL_SIZE_PREFIX}{frame_cols}x{frame_rows} state={}x{}",
            state_size.0, state_size.1
        ),
        format!("{SENTINEL_TAG_PREFIX}c{count}-w{frame_cols}-h{frame_rows}"),
    ];
    let width = usize::from(frame_cols);
    (0..usize::from(frame_rows))
        .map(|row_idx| {
            let raw = lines.get(row_idx).map_or("", String::as_str);
            let mut chars: Vec<char> = raw.chars().take(width).collect();
            chars.resize(width, ' ');
            chars.into_iter().collect()
        })
        .collect()
}

fn buffer_to_rows(buf: &Buffer) -> Vec<String> {
    (0..buf.height())
        .map(|y| {
            (0..buf.width())
                .map(|x| {
                    buf.get(x, y)
                        .and_then(|cell| cell.content.as_char())
                        .unwrap_or(' ')
                })
                .collect()
        })
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FrameDivergence {
    x: u16,
    y: u16,
    expected: char,
    observed: char,
}

fn first_frame_divergence(expected: &[String], observed: &[String]) -> Option<FrameDivergence> {
    let max_rows = expected.len().max(observed.len());
    for y in 0..max_rows {
        let exp_chars: Vec<char> = expected.get(y).map_or("", String::as_str).chars().collect();
        let obs_chars: Vec<char> = observed.get(y).map_or("", String::as_str).chars().collect();
        let max_cols = exp_chars.len().max(obs_chars.len());
        for x in 0..max_cols {
            let exp_ch = exp_chars.get(x).copied().unwrap_or('\0');
            let obs_ch = obs_chars.get(x).copied().unwrap_or('\0');
            if exp_ch != obs_ch {
                return Some(FrameDivergence {
                    x: u16::try_from(x).unwrap_or(u16::MAX),
                    y: u16::try_from(y).unwrap_or(u16::MAX),
                    expected: exp_ch,
                    observed: obs_ch,
                });
            }
        }
    }
    None
}

struct RecordingWebPresenter {
    caps: TerminalCapabilities,
    pool: GraphemePool,
    links: LinkRegistry,
    resizes: Vec<(u16, u16)>,
    frames: Vec<(u16, u16, Vec<String>, bool)>,
    logs: Vec<String>,
    flush_calls: usize,
    begin_shutdown_calls: usize,
    fail_at: FailAt,
    present_failures_emitted: usize,
}

impl RecordingWebPresenter {
    fn new(fail_at: FailAt) -> Self {
        Self {
            caps: TerminalCapabilities::basic(),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            resizes: Vec::new(),
            frames: Vec::new(),
            logs: Vec::new(),
            flush_calls: 0,
            begin_shutdown_calls: 0,
            fail_at,
            present_failures_emitted: 0,
        }
    }
}

impl BackendPresenter for RecordingWebPresenter {
    type Error = WebBackendError;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.caps
    }

    fn write_log(&mut self, text: &str) -> Result<(), Self::Error> {
        match self.fail_at {
            FailAt::Log => {
                return Err(WebBackendError::Presenter(
                    "ucr11-web-injected-log-fault".to_owned(),
                ));
            }
            FailAt::LogAfter(threshold) if self.logs.len() >= threshold => {
                return Err(WebBackendError::Presenter(
                    "ucr11-web-injected-step-log-fault".to_owned(),
                ));
            }
            _ => {}
        }
        self.logs.push(text.to_owned());
        Ok(())
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        _diff: Option<&BufferDiff>,
        full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        match self.fail_at {
            FailAt::Present => {
                return Err(WebBackendError::Presenter(
                    "ucr11-web-injected-present-fault".to_owned(),
                ));
            }
            FailAt::PresentOnce
                if self.present_failures_emitted == 0 && !self.frames.is_empty() =>
            {
                self.present_failures_emitted += 1;
                return Err(WebBackendError::Presenter(
                    "ucr11-web-transient-present-fault".to_owned(),
                ));
            }
            _ => {}
        }
        self.frames.push((
            buf.width(),
            buf.height(),
            buffer_to_rows(buf),
            full_repaint_hint,
        ));
        Ok(())
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.resizes.push((cols, rows));
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.flush_calls += 1;
        if self.fail_at == FailAt::Flush {
            return Err(WebBackendError::Presenter(
                "ucr11-web-injected-flush-fault".to_owned(),
            ));
        }
        Ok(())
    }

    fn begin_shutdown(&mut self) -> Result<(), Self::Error> {
        self.begin_shutdown_calls += 1;
        if self.fail_at == FailAt::BeginShutdown {
            return Err(WebBackendError::Presenter(
                "ucr11-web-injected-shutdown-fault".to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "entry point: spawned in an isolated subprocess to verify zero host stdout/stderr escape"]
fn ucr11_web_isolated_escape_child() {
    let mut prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::None),
    );
    prog.init().expect("init");
    prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('+'))))
        .expect("push '+'");
    prog.step().expect("step '+'");
    prog.resize(RESIZED_COLS, RESIZED_ROWS).expect("resize");
    prog.step().expect("step resize");
    prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('q'))))
        .expect("push 'q'");
    prog.step().expect("step 'q'");
}

#[test]
fn web_step_program_presenter_coverage_and_oracle_parity() {
    let mut prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::None),
    );
    prog.init().expect("init web step program");
    prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('+'))))
        .expect("push '+'");
    prog.step().expect("step '+'");
    prog.resize(RESIZED_COLS, RESIZED_ROWS)
        .expect("push resize");
    prog.step().expect("step resize");
    prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('q'))))
        .expect("push 'q'");
    prog.step().expect("step 'q'");
    // Explicit post-quit shutdown must be idempotent.
    prog.shutdown().expect("idempotent shutdown");

    assert!(!prog.is_running());
    assert_eq!(prog.model().shutdown_calls, 1);
    assert!(prog.model().errors.is_empty());

    let presenter = prog.into_presenter();
    assert_eq!(
        presenter.resizes,
        vec![(INITIAL_COLS, INITIAL_ROWS), (RESIZED_COLS, RESIZED_ROWS)],
        "expected exactly one setup resize and one runtime resize"
    );
    assert_eq!(presenter.frames.len(), 3);
    assert!(presenter.frames[0].3, "initial frame must be full repaint");
    assert!(!presenter.frames[1].3, "steady-state update uses diff");
    assert!(
        presenter.frames[2].3,
        "resize frame must force full repaint"
    );

    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(0, INITIAL_COLS, INITIAL_ROWS, (INITIAL_COLS, INITIAL_ROWS)),
            &presenter.frames[0].2
        ),
        None
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, INITIAL_COLS, INITIAL_ROWS, (INITIAL_COLS, INITIAL_ROWS)),
            &presenter.frames[1].2
        ),
        None
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, RESIZED_COLS, RESIZED_ROWS, (RESIZED_COLS, RESIZED_ROWS)),
            &presenter.frames[2].2
        ),
        None
    );

    assert_eq!(presenter.logs[0], SENTINEL_LOG_INIT_CLEAN);
    assert_eq!(presenter.logs[1], SENTINEL_LOG_STEP_1);
    assert_eq!(presenter.logs[2], SENTINEL_LOG_SGR_CLEAN);
    assert!(
        presenter
            .logs
            .iter()
            .any(|l| l.contains(r#""event":"diff_baseline_reset""#)),
        "geometry transition reset marker must route through presenter.write_log"
    );
    assert!(
        presenter
            .logs
            .iter()
            .any(|l| l.contains(r#""event":"full_repaint_boundary""#)),
        "geometry transition full_repaint marker must route through presenter.write_log"
    );
    assert_eq!(
        presenter.logs.last().map(String::as_str),
        Some(SENTINEL_SHUTDOWN)
    );
    assert_eq!(presenter.flush_calls, 1);
    assert_eq!(presenter.begin_shutdown_calls, 1);

    // Subprocess confirms zero fixture bytes escape to host stdout/stderr.
    #[cfg(not(target_arch = "wasm32"))]
    {
        let output = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                "--ignored",
                "--exact",
                "ucr11_web_isolated_escape_child",
                "--nocapture",
                "--test-threads=1",
                "-q",
            ])
            .output()
            .expect("spawn isolated web host child");
        assert!(output.status.success());
        let combined = [output.stdout, output.stderr].concat();
        for needle in [
            SENTINEL_FRAME_PREFIX.as_bytes(),
            SENTINEL_SIZE_PREFIX.as_bytes(),
            b"UCR11-LOG-",
            SENTINEL_SHUTDOWN.as_bytes(),
        ] {
            assert!(
                !combined.windows(needle.len()).any(|w| w == needle),
                "web StepProgram leaked sentinel {:?} into host stdout/stderr",
                String::from_utf8_lossy(needle)
            );
        }
    }
}

#[test]
fn web_step_program_default_web_presenter_matches_oracle() {
    let mut prog = StepProgram::new(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
    );
    prog.init().expect("init default WebPresenter");
    prog.push_event(Event::Key(KeyEvent::new(KeyCode::Char('+'))))
        .expect("push '+'");
    prog.step().expect("step '+'");
    let buf = prog
        .outputs()
        .last_buffer
        .as_ref()
        .expect("WebPresenter captured buffer");
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, INITIAL_COLS, INITIAL_ROWS, (INITIAL_COLS, INITIAL_ROWS)),
            &buffer_to_rows(buf)
        ),
        None
    );
    assert_eq!(
        prog.outputs().logs,
        vec![
            SENTINEL_LOG_INIT_CLEAN,
            SENTINEL_LOG_STEP_1,
            SENTINEL_LOG_SGR_CLEAN,
        ]
    );
    let _presenter: &WebPresenter = prog.presenter();

    // Verify `with_backend` reconciles mismatched event-source and presenter sizes.
    let mut backend = WebBackend::with_presenter(
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::None),
    );
    backend.events_mut().set_size(RESIZED_COLS, RESIZED_ROWS);
    let synced = StepProgram::with_backend(
        Ucr11WebFixtureModel::new((RESIZED_COLS, RESIZED_ROWS)),
        backend,
    );
    assert_eq!(
        synced.presenter().resizes.last(),
        Some(&(RESIZED_COLS, RESIZED_ROWS)),
        "StepProgram::with_backend must sync presenter to event-source size"
    );
}

#[test]
fn web_step_program_propagates_presenter_failures_and_completes_teardown() {
    // 1. Present fault during init().
    let mut present_prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::Present),
    );
    let err = present_prog
        .init()
        .expect_err("present fault must propagate from init()");
    assert!(err.to_string().contains("ucr11-web-injected-present-fault"));
    assert!(
        present_prog
            .model()
            .errors
            .iter()
            .any(|m| m.contains("ucr11-web-injected-present-fault"))
    );

    // 2. Transient present_ui failure during resize step() preserves retry
    //    semantics (no corrupted diff baseline, full repaint + geometry markers
    //    re-emitted on the next step).
    let mut retry_prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::PresentOnce),
    );
    retry_prog.init().expect("init before transient fault");
    retry_prog
        .resize(RESIZED_COLS, RESIZED_ROWS)
        .expect("queue resize");
    let err = retry_prog
        .step()
        .expect_err("transient present fault must propagate from step()");
    assert!(
        err.to_string()
            .contains("ucr11-web-transient-present-fault")
    );
    // Retry step() must force a full repaint and emit the geometry markers.
    let recovered = retry_prog.step().expect("retry step succeeds");
    assert!(recovered.rendered);
    let last_frame = retry_prog
        .presenter()
        .frames
        .last()
        .expect("recovered frame");
    assert!(
        last_frame.3,
        "retry after present_ui error must full-repaint"
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(0, RESIZED_COLS, RESIZED_ROWS, (RESIZED_COLS, RESIZED_ROWS)),
            &last_frame.2
        ),
        None
    );
    assert!(
        retry_prog
            .presenter()
            .logs
            .iter()
            .any(|l| l.contains(r#""event":"diff_baseline_reset""#)),
        "geometry reset marker must not be lost after transient present_ui error"
    );

    // 3. Log fault during init().
    let mut log_prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::Log),
    );
    let err = log_prog
        .init()
        .expect_err("log fault must propagate from init()");
    assert!(err.to_string().contains("ucr11-web-injected-log-fault"));
    assert!(
        log_prog
            .model()
            .errors
            .iter()
            .any(|m| m.contains("ucr11-web-injected-log-fault"))
    );

    // 4. Log fault during step() (when emitting geometry transition markers).
    let mut step_log_prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::LogAfter(1)),
    );
    step_log_prog.init().expect("init logs 1 line");
    step_log_prog
        .resize(RESIZED_COLS, RESIZED_ROWS)
        .expect("queue resize");
    let err = step_log_prog
        .step()
        .expect_err("geometry marker write_log fault must propagate from step()");
    assert!(
        err.to_string()
            .contains("ucr11-web-injected-step-log-fault")
    );
    assert!(
        step_log_prog
            .model()
            .errors
            .iter()
            .any(|m| m.contains("ucr11-web-injected-step-log-fault"))
    );
    // The resized frame was already presented before geometry marker logging
    // failed: frame_idx must have advanced and a subsequent idle step() must
    // NOT emit a spurious duplicate frame.
    assert_eq!(
        step_log_prog.frame_idx(),
        2,
        "frame_idx must stay synchronized with presented frames after post-present log fault"
    );
    assert_eq!(step_log_prog.presenter().frames.len(), 2);
    let idle = step_log_prog
        .step()
        .expect("idle step after post-present log fault succeeds");
    assert!(
        !idle.rendered,
        "post-present log fault must not leave dirty=true and cause a duplicate render"
    );
    assert_eq!(step_log_prog.presenter().frames.len(), 2);

    // 5. Flush fault during Cmd::Quit shutdown must STILL call begin_shutdown(),
    //    reconcile backend event size against queued post-quit resizes, run all
    //    commands in `on_error`'s `Cmd::Batch`, and invoke `on_error` once.
    let mut flush_model = Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS));
    flush_model.emit_batch_on_error = true;
    let mut flush_prog = StepProgram::with_presenter(
        flush_model,
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::Flush),
    );
    flush_prog.init().expect("init before flush fault");
    flush_prog
        .push_event(Event::Key(KeyEvent::new(KeyCode::Char('q'))))
        .expect("push 'q'");
    flush_prog
        .resize(RESIZED_COLS, RESIZED_ROWS)
        .expect("queue post-quit resize");
    let err = flush_prog
        .step()
        .expect_err("flush fault during quit must propagate from step()");
    assert!(err.to_string().contains("ucr11-web-injected-flush-fault"));
    assert_eq!(flush_prog.model().shutdown_calls, 1);
    assert_eq!(flush_prog.presenter().flush_calls, 1);
    assert_eq!(
        flush_prog.presenter().begin_shutdown_calls,
        1,
        "flush failure must not skip begin_shutdown()"
    );
    assert_eq!(
        flush_prog.model().errors.len(),
        1,
        "on_error must be invoked once (no double invocation)"
    );
    assert_eq!(
        flush_prog.model().error_batch_tags,
        vec!["first", "second"],
        "Cmd::Batch returned by Model::on_error during shutdown must run to completion"
    );
    assert_eq!(
        flush_prog.backend_mut().events_mut().size().unwrap(),
        (INITIAL_COLS, INITIAL_ROWS),
        "queued post-quit resize must be reconciled back to last processed size even on shutdown error"
    );

    // 6. BeginShutdown fault during explicit shutdown().
    let mut shutdown_prog = StepProgram::with_presenter(
        Ucr11WebFixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        INITIAL_COLS,
        INITIAL_ROWS,
        RecordingWebPresenter::new(FailAt::BeginShutdown),
    );
    shutdown_prog.init().expect("init before shutdown fault");
    let err = shutdown_prog
        .shutdown()
        .expect_err("begin_shutdown fault must propagate from shutdown()");
    assert!(
        err.to_string()
            .contains("ucr11-web-injected-shutdown-fault")
    );
    assert_eq!(shutdown_prog.model().shutdown_calls, 1);
    assert_eq!(shutdown_prog.presenter().flush_calls, 1);
    assert_eq!(shutdown_prog.presenter().begin_shutdown_calls, 1);
    assert_eq!(shutdown_prog.model().errors.len(), 1);
}

#[test]
fn web_failing_control_detects_single_cell_divergence() {
    let expected = expected_frame_rows(1, INITIAL_COLS, INITIAL_ROWS, (INITIAL_COLS, INITIAL_ROWS));
    let mut mutated = expected.clone();
    mutated[0].replace_range(0..1, "Z");
    let div = first_frame_divergence(&expected, &mutated)
        .expect("failing control must detect single-cell mutation");
    assert_eq!(div.x, 0);
    assert_eq!(div.y, 0);
    assert_eq!(div.expected, 'U');
    assert_eq!(div.observed, 'Z');
}
