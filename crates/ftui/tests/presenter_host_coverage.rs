#![forbid(unsafe_code)]
#![cfg(feature = "runtime")]

//! FrankenOS UCR-11 (`bd-fos-ucr-11-9rj`, ref `frankenos/fos-fyo2k`):
//! Exported-boundary presenter coverage across every supported native `Program`
//! host (`headless`, `render-thread`, live Unix `native-tty` PTY, and live Unix
//! `crossterm` PTY).
//!
//! Every test enters strictly through the public `ftui::*` facade boundary:
//! - Deterministic `Ucr11FixtureModel` rendering predictable cell content plus
//!   `Cmd::log`, `Cmd::log_sgr_only`, `Cmd::set_clipboard`, resize handling,
//!   `Model::on_error`, and `Model::on_shutdown`.
//! - Independent expected-result oracle (`expected_frame_rows` +
//!   `first_frame_divergence`) computed directly from fixture inputs without
//!   invoking `Model::view`, `Frame`, or `Paragraph`.
//! - Host-output escape detector (`detect_host_output_escape`) scanning raw AND
//!   ANSI-stripped host output bytes for any leaked fixture frame, log,
//!   shutdown, OSC 52, or stray presentation CSI payload.
//! - Subprocess stdout/stderr capture proving zero host-output escape on
//!   `headless` and `render-thread` hosts in addition to live PTY captures.
//! - Presenter fault injection (`Present`, `Log`, `Osc52`, `Flush`,
//!   `BeginShutdown`) proving failures propagate as `Err`, reach `on_error`,
//!   and still execute teardown.
//! - Explicit failing controls proving both the frame comparator and the
//!   host-output escape detector (including ANSI-interleaved leaks) fail loudly
//!   and report the exact first divergence.

use std::collections::VecDeque;
use std::io;
use std::process::Command;
use std::time::Duration;

use ftui::core::geometry::Rect;
use ftui::widgets::paragraph::Paragraph;
use ftui::{
    BackendEventSource, BackendFeatures, BackendPresenter, Buffer, BufferDiff, ClipboardSelection,
    Cmd, Event, Frame, GraphemePool, KeyCode, KeyEvent, LinkRegistry, Model, MouseCapturePolicy,
    Program, ProgramConfig, ScreenMode, TerminalCapabilities, Widget,
};

const INITIAL_COLS: u16 = 48;
const INITIAL_ROWS: u16 = 6;
const RESIZED_COLS: u16 = 52;
const RESIZED_ROWS: u16 = 8;
const INLINE_UI_HEIGHT: u16 = 4;

const SENTINEL_FRAME_PREFIX: &str = "UCR11-FRAME:";
const SENTINEL_SIZE_PREFIX: &str = "UCR11-SIZE:";
const SENTINEL_TAG_PREFIX: &str = "UCR11-TAG:";
const SENTINEL_LOG_INIT_RAW: &str = "UCR11-LOG-INIT:ok\x1b[2J";
const SENTINEL_LOG_INIT_CLEAN: &str = "UCR11-LOG-INIT:ok";
const SENTINEL_LOG_STEP_1: &str = "UCR11-LOG-STEP:1";
const SENTINEL_LOG_SGR_RAW: &str = "UCR11-LOG-SGR:\x1b[32mok\x1b[2J";
const SENTINEL_LOG_SGR_CLEAN: &str = "UCR11-LOG-SGR:\x1b[32mok";
const SENTINEL_CLIP_1: &str = "UCR11-CLIP:1";
const SENTINEL_CLIP_1_BASE64: &str = "VUNSMTEtQ0xJUDox";
const SENTINEL_SHUTDOWN: &str = "UCR11-SHUTDOWN:done";

const ENV_ISOLATED_HOST: &str = "FTUI_UCR11_ISOLATED_HOST";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FailAt {
    None,
    Present,
    Log,
    Osc52,
    Flush,
    BeginShutdown,
}

#[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
impl FailAt {
    fn from_env(value: &str) -> Self {
        match value {
            "none" | "" => Self::None,
            "present" => Self::Present,
            "log" => Self::Log,
            "osc52" => Self::Osc52,
            "flush" => Self::Flush,
            "begin_shutdown" => Self::BeginShutdown,
            other => panic!("unknown FTUI_UCR11_FAIL_AT value: {other}"),
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Present => "present",
            Self::Log => "log",
            Self::Osc52 => "osc52",
            Self::Flush => "flush",
            Self::BeginShutdown => "begin_shutdown",
        }
    }
}

/// Deterministic consumer fixture driven strictly through `ftui::Model`.
struct Ucr11FixtureModel {
    count: u32,
    state_size: (u16, u16),
    errors: Vec<String>,
    shutdown_calls: usize,
    #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
    leak_control_to_stdout: bool,
}

impl Ucr11FixtureModel {
    const fn new(initial_size: (u16, u16)) -> Self {
        Self {
            count: 0,
            state_size: initial_size,
            errors: Vec::new(),
            shutdown_calls: 0,
            #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
            leak_control_to_stdout: false,
        }
    }
}

impl Model for Ucr11FixtureModel {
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
                    Cmd::set_clipboard(format!("UCR11-CLIP:{}", self.count)),
                ])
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
        #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
        if self.leak_control_to_stdout {
            use std::io::Write;
            let _ = io::stdout().write_all(b"UCR11-FRAME:intentional-leak-control\n");
            let _ = io::stdout().flush();
        }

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
            Paragraph::new(line.as_str()).render(Rect::new(0, y, w, 1), frame);
        }
    }

    fn on_error(&mut self, msg: &str) -> Cmd<Self::Message> {
        self.errors.push(msg.to_owned());
        Cmd::none()
    }

    fn on_shutdown(&mut self) -> Cmd<Self::Message> {
        self.shutdown_calls += 1;
        Cmd::log(SENTINEL_SHUTDOWN)
    }
}

/// Independent expected-result oracle: computes the exact cell grid directly
/// from fixture inputs without touching `Model::view`, `Frame`, or `Paragraph`.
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

/// Extract plain characters from a presented `Buffer` for oracle comparison.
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

/// Return the first `(x, y)` cell divergence between independent expected rows
/// and observed rows.
fn first_frame_divergence(expected: &[String], observed: &[String]) -> Option<FrameDivergence> {
    let max_rows = expected.len().max(observed.len());
    for y in 0..max_rows {
        let exp_row = expected.get(y).map_or("", String::as_str);
        let obs_row = observed.get(y).map_or("", String::as_str);
        let exp_chars: Vec<char> = exp_row.chars().collect();
        let obs_chars: Vec<char> = obs_row.chars().collect();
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

#[derive(Debug, Clone, PartialEq, Eq)]
struct HostEscape {
    byte_offset: usize,
    sentinel: &'static str,
}

/// If `slice` begins with a valid multi-byte UTF-8 scalar value (2..=4 bytes),
/// return its byte length so UTF-8 continuation bytes (`0x9b`/`0x9c`/`0x9d`,
/// e.g. in `”`, `“`, `▛`, `❤`) are never misclassified as 8-bit C1 controls.
fn valid_multibyte_utf8_len(slice: &[u8]) -> Option<usize> {
    let first = *slice.first()?;
    if first < 0xC2 {
        return None;
    }
    let len = if first <= 0xDF {
        2
    } else if first <= 0xEF {
        3
    } else if first <= 0xF4 {
        4
    } else {
        return None;
    };
    let candidate = slice.get(..len)?;
    std::str::from_utf8(candidate).ok().map(|_| len)
}

/// Strip ANSI CSI, OSC, DCS/APC/PM/SOS, ECMA-48 ESC/nF, and orphan 8-bit C1
/// CSI/OSC sequences while preserving valid UTF-8 and recording each surviving
/// byte's original byte offset so ANSI-interleaved leaks cannot evade detection.
fn strip_ansi_with_offsets(raw: &[u8]) -> (Vec<u8>, Vec<usize>) {
    let mut stripped = Vec::with_capacity(raw.len());
    let mut offsets = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        // Preserve valid multi-byte UTF-8 verbatim before checking raw C1 bytes.
        if let Some(utf8_len) = valid_multibyte_utf8_len(&raw[i..]) {
            for k in 0..utf8_len {
                stripped.push(raw[i + k]);
                offsets.push(i + k);
            }
            i += utf8_len;
            continue;
        }
        // Orphan 8-bit C1 CSI (0x9b)
        if raw[i] == 0x9b {
            i += 1;
            while i < raw.len() && !(0x40..=0x7e).contains(&raw[i]) {
                i += 1;
            }
            if i < raw.len() {
                i += 1;
            }
            continue;
        }
        // Orphan 8-bit C1 OSC (0x9d)
        if raw[i] == 0x9d {
            i += 1;
            while i < raw.len() {
                if let Some(utf8_len) = valid_multibyte_utf8_len(&raw[i..]) {
                    i += utf8_len;
                    continue;
                }
                if raw[i] == 0x07 || raw[i] == 0x9c {
                    i += 1;
                    break;
                }
                if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'\\' {
                    i += 2;
                    break;
                }
                i += 1;
            }
            continue;
        }
        if raw[i] == 0x1b && i + 1 < raw.len() {
            match raw[i + 1] {
                b'[' => {
                    i += 2;
                    while i < raw.len() && !(0x40..=0x7e).contains(&raw[i]) {
                        i += 1;
                    }
                    if i < raw.len() {
                        i += 1;
                    }
                    continue;
                }
                b']' | b'P' | b'_' | b'^' | b'X' => {
                    let is_osc = raw[i + 1] == b']';
                    i += 2;
                    while i < raw.len() {
                        if let Some(utf8_len) = valid_multibyte_utf8_len(&raw[i..]) {
                            i += utf8_len;
                            continue;
                        }
                        if (is_osc && raw[i] == 0x07) || raw[i] == 0x9c {
                            i += 1;
                            break;
                        }
                        if raw[i] == 0x1b && i + 1 < raw.len() && raw[i + 1] == b'\\' {
                            i += 2;
                            break;
                        }
                        i += 1;
                    }
                    continue;
                }
                b if (0x20..=0x2f).contains(&b) => {
                    // ECMA-48 nF sequence: ESC + 1+ intermediates (0x20..=0x2f) + final (0x30..=0x7e).
                    i += 2;
                    while i < raw.len() && (0x20..=0x2f).contains(&raw[i]) {
                        i += 1;
                    }
                    if i < raw.len() && (0x30..=0x7e).contains(&raw[i]) {
                        i += 1;
                    }
                    continue;
                }
                b if (0x30..=0x7e).contains(&b) => {
                    // 2-byte ESC sequence (e.g. ESC 7, ESC 8, ESC c).
                    i += 2;
                    continue;
                }
                _ => {}
            }
        }
        stripped.push(raw[i]);
        offsets.push(i);
        i += 1;
    }
    (stripped, offsets)
}

/// Detect whether any fixture frame, log, shutdown, OSC 52, or stray
/// presentation CSI escape leaked into host output bytes. Checks both raw
/// bytes and ANSI-stripped text so styled/interleaved leaks are caught too.
fn detect_host_output_escape(raw_host_bytes: &[u8]) -> Option<HostEscape> {
    let raw_sentinels: [(&str, &[u8]); 13] = [
        ("UCR11-FRAME", SENTINEL_FRAME_PREFIX.as_bytes()),
        ("UCR11-SIZE", SENTINEL_SIZE_PREFIX.as_bytes()),
        ("UCR11-TAG", SENTINEL_TAG_PREFIX.as_bytes()),
        ("UCR11-LOG", b"UCR11-LOG-"),
        ("UCR11-SHUTDOWN", SENTINEL_SHUTDOWN.as_bytes()),
        ("UCR11-CLIP", b"UCR11-CLIP:"),
        ("UCR11-CLIP-B64", SENTINEL_CLIP_1_BASE64.as_bytes()),
        ("OSC52", b"\x1b]52;"),
        ("CSI-SYNC-BEGIN", b"\x1b[?2026h"),
        ("CSI-CLEAR-SCREEN", b"\x1b[2J"),
        ("CSI-ERASE-LINE", b"\x1b[K"),
        ("CSI-HIDE-CURSOR", b"\x1b[?25l"),
        ("CSI-ALTSCREEN", b"\x1b[?1049h"),
    ];
    let mut earliest: Option<HostEscape> = None;
    for (name, needle) in raw_sentinels {
        if let Some(pos) = raw_host_bytes
            .windows(needle.len())
            .position(|window| window == needle)
        {
            let replace = earliest.as_ref().is_none_or(|prev| pos < prev.byte_offset);
            if replace {
                earliest = Some(HostEscape {
                    byte_offset: pos,
                    sentinel: name,
                });
            }
        }
    }

    let (stripped, offsets) = strip_ansi_with_offsets(raw_host_bytes);
    let text_sentinels: [(&str, &[u8]); 7] = [
        ("UCR11-FRAME", SENTINEL_FRAME_PREFIX.as_bytes()),
        ("UCR11-SIZE", SENTINEL_SIZE_PREFIX.as_bytes()),
        ("UCR11-TAG", SENTINEL_TAG_PREFIX.as_bytes()),
        ("UCR11-LOG", b"UCR11-LOG-"),
        ("UCR11-SHUTDOWN", SENTINEL_SHUTDOWN.as_bytes()),
        ("UCR11-CLIP", b"UCR11-CLIP:"),
        ("UCR11-CLIP-B64", SENTINEL_CLIP_1_BASE64.as_bytes()),
    ];
    for (name, needle) in text_sentinels {
        if let Some(pos) = stripped
            .windows(needle.len())
            .position(|window| window == needle)
        {
            let orig_offset = offsets[pos];
            let replace = earliest
                .as_ref()
                .is_none_or(|prev| orig_offset < prev.byte_offset);
            if replace {
                earliest = Some(HostEscape {
                    byte_offset: orig_offset,
                    sentinel: name,
                });
            }
        }
    }
    earliest
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RecordedFrame {
    cols: u16,
    rows: u16,
    lines: Vec<String>,
}

/// Exported-boundary `BackendPresenter` that records setup, frames, logs,
/// OSC 52 requests, flushes, and shutdown, with deterministic fault injection.
///
/// Intentionally does NOT override `render_height_hint()` so `Program` must
/// honor `screen_mode()` + terminal height via its own fallback path.
struct RecordingPresenter {
    caps: TerminalCapabilities,
    pool: GraphemePool,
    links: LinkRegistry,
    screen_mode: ScreenMode,
    screen_mode_calls: Vec<ScreenMode>,
    resizes: Vec<(u16, u16)>,
    notify_resizes: Vec<(u16, u16)>,
    frames: Vec<RecordedFrame>,
    logs: Vec<String>,
    osc52_sets: Vec<(ClipboardSelection, Vec<u8>)>,
    flush_calls: usize,
    begin_shutdown_calls: usize,
    fail_at: FailAt,
    #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
    control_stream: Option<std::net::TcpStream>,
}

impl RecordingPresenter {
    fn new(fail_at: FailAt) -> Self {
        Self {
            caps: TerminalCapabilities::basic(),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            screen_mode: ScreenMode::default(),
            screen_mode_calls: Vec::new(),
            resizes: Vec::new(),
            notify_resizes: Vec::new(),
            frames: Vec::new(),
            logs: Vec::new(),
            osc52_sets: Vec::new(),
            flush_calls: 0,
            begin_shutdown_calls: 0,
            fail_at,
            #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
            control_stream: None,
        }
    }

    #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
    fn with_control_stream(mut self, stream: std::net::TcpStream) -> Self {
        self.control_stream = Some(stream);
        self
    }

    #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
    fn notify_control(&mut self, line: &str) {
        use std::io::Write;
        if let Some(stream) = self.control_stream.as_mut() {
            let _ = writeln!(stream, "{line}");
            let _ = stream.flush();
        }
    }
}

impl BackendPresenter for RecordingPresenter {
    type Error = io::Error;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.caps
    }

    fn write_log(&mut self, text: &str) -> Result<(), Self::Error> {
        if self.fail_at == FailAt::Log {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ucr11-injected-log-fault",
            ));
        }
        self.logs.push(text.to_owned());
        Ok(())
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        _diff: Option<&BufferDiff>,
        _full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        if self.fail_at == FailAt::Present {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ucr11-injected-present-fault",
            ));
        }
        let recorded = RecordedFrame {
            cols: buf.width(),
            rows: buf.height(),
            lines: buffer_to_rows(buf),
        };
        #[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
        {
            let idx = self.frames.len();
            let count_tag = recorded
                .lines
                .first()
                .and_then(|row| row.trim_end().strip_prefix("UCR11-FRAME:count="))
                .unwrap_or("?");
            let marker = format!(
                "EVENT_FRAME {idx} {} {} {count_tag}",
                recorded.cols, recorded.rows
            );
            self.frames.push(recorded);
            self.notify_control(&marker);
        }
        #[cfg(not(all(unix, any(feature = "native-backend", feature = "crossterm"))))]
        {
            self.frames.push(recorded);
        }
        Ok(())
    }

    fn notify_resize(&mut self, cols: u16, rows: u16) {
        self.notify_resizes.push((cols, rows));
    }

    fn resize(&mut self, cols: u16, rows: u16) {
        self.resizes.push((cols, rows));
    }

    fn screen_mode(&self) -> ScreenMode {
        self.screen_mode
    }

    fn set_screen_mode(&mut self, mode: ScreenMode) {
        self.screen_mode = mode;
        self.screen_mode_calls.push(mode);
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }

    fn write_osc52_set(
        &mut self,
        selection: ClipboardSelection,
        data: &[u8],
    ) -> Result<(), Self::Error> {
        if self.fail_at == FailAt::Osc52 {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ucr11-injected-osc52-fault",
            ));
        }
        self.osc52_sets.push((selection, data.to_vec()));
        Ok(())
    }

    fn flush(&mut self) -> Result<(), Self::Error> {
        self.flush_calls += 1;
        if self.fail_at == FailAt::Flush {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ucr11-injected-flush-fault",
            ));
        }
        Ok(())
    }

    fn begin_shutdown(&mut self) -> Result<(), Self::Error> {
        self.begin_shutdown_calls += 1;
        if self.fail_at == FailAt::BeginShutdown {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "ucr11-injected-shutdown-fault",
            ));
        }
        Ok(())
    }
}

/// Minimal `BackendPresenter` that intentionally overrides ONLY required trait
/// methods (leaving `screen_mode`, `set_screen_mode`, and `render_height_hint`
/// at their trait defaults) to prove `Program::effective_frame_height()` honors
/// `config.screen_mode` fallback without crushing frames to 1 row.
struct MinimalCustomPresenter {
    caps: TerminalCapabilities,
    pool: GraphemePool,
    links: LinkRegistry,
    frames: Vec<(u16, u16, Vec<String>)>,
}

impl MinimalCustomPresenter {
    fn new() -> Self {
        Self {
            caps: TerminalCapabilities::basic(),
            pool: GraphemePool::new(),
            links: LinkRegistry::new(),
            frames: Vec::new(),
        }
    }
}

impl BackendPresenter for MinimalCustomPresenter {
    type Error = io::Error;

    fn capabilities(&self) -> &TerminalCapabilities {
        &self.caps
    }

    fn write_log(&mut self, _text: &str) -> Result<(), Self::Error> {
        Ok(())
    }

    fn present_ui(
        &mut self,
        buf: &Buffer,
        _diff: Option<&BufferDiff>,
        _full_repaint_hint: bool,
    ) -> Result<(), Self::Error> {
        self.frames
            .push((buf.width(), buf.height(), buffer_to_rows(buf)));
        Ok(())
    }

    fn pool_and_links_mut(&mut self) -> (&mut GraphemePool, &mut LinkRegistry) {
        (&mut self.pool, &mut self.links)
    }

    fn pool_mut(&mut self) -> &mut GraphemePool {
        &mut self.pool
    }
}

/// Deterministic scripted `BackendEventSource` for driving `Program::run()`.
struct ScriptedEventSource {
    size: (u16, u16),
    features: BackendFeatures,
    queue: VecDeque<Event>,
}

impl ScriptedEventSource {
    fn new(width: u16, height: u16, events: impl IntoIterator<Item = Event>) -> Self {
        Self {
            size: (width, height),
            features: BackendFeatures::default(),
            queue: events.into_iter().collect(),
        }
    }
}

impl BackendEventSource for ScriptedEventSource {
    type Error = io::Error;

    fn size(&self) -> Result<(u16, u16), Self::Error> {
        Ok(self.size)
    }

    fn set_features(&mut self, features: BackendFeatures) -> Result<(), Self::Error> {
        self.features = features;
        Ok(())
    }

    fn poll_event(&mut self, timeout: Duration) -> Result<bool, Self::Error> {
        // Yield at most one event per main-loop poll cycle (ending the
        // zero-timeout immediate-drain burst) so each input/resize transition
        // renders a deterministic frame before the next event is processed.
        if timeout.is_zero() {
            return Ok(false);
        }
        Ok(!self.queue.is_empty())
    }

    fn read_event(&mut self) -> Result<Option<Event>, Self::Error> {
        let ev = self.queue.pop_front();
        if let Some(Event::Resize { width, height }) = ev {
            self.size = (width, height);
        }
        Ok(ev)
    }
}

fn fixture_program_config(screen_mode: ScreenMode) -> ProgramConfig {
    ProgramConfig {
        screen_mode,
        bracketed_paste: false,
        focus_reporting: false,
        kitty_keyboard: false,
        poll_timeout: Duration::from_millis(10),
        intercept_signals: false,
        ..ProgramConfig::default()
    }
    .with_mouse_capture_policy(MouseCapturePolicy::Off)
    .with_resize_behavior(ftui::ResizeBehavior::Immediate)
}

/// Child entry point for verifying zero stdout/stderr host-output escape on
/// in-process hosts (`headless` and `render-thread`).
#[test]
#[ignore = "entry point: spawned in an isolated subprocess to capture raw stdout/stderr"]
fn ucr11_isolated_host_escape_child() {
    let host = std::env::var(ENV_ISOLATED_HOST).expect("FTUI_UCR11_ISOLATED_HOST");
    match host.as_str() {
        "headless" => {
            let cfg = fixture_program_config(ScreenMode::Inline {
                ui_height: INLINE_UI_HEIGHT,
            })
            .with_forced_size(INITIAL_COLS, INITIAL_ROWS);
            let mut program = Program::new_headless_with_presenter(
                Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
                cfg,
                RecordingPresenter::new(FailAt::None),
            )
            .expect("construct headless program");
            program
                .init_headless(Duration::from_secs(2))
                .expect("init_headless");
            program
                .step_headless_event(
                    Event::Key(KeyEvent::new(KeyCode::Char('+'))),
                    Duration::from_secs(2),
                )
                .expect("step '+'");
            program
                .step_headless_event(
                    Event::Key(KeyEvent::new(KeyCode::Char('q'))),
                    Duration::from_secs(2),
                )
                .expect("step 'q'");
            program.shutdown_headless().expect("shutdown_headless");
        }
        #[cfg(feature = "render-thread")]
        "render_thread" => {
            use ftui::{RenderThreadPresenter, TerminalWriter, UiAnchor};
            let writer = TerminalWriter::new(
                Vec::<u8>::new(),
                ScreenMode::Inline {
                    ui_height: INLINE_UI_HEIGHT,
                },
                UiAnchor::Bottom,
                TerminalCapabilities::basic(),
            );
            let presenter = RenderThreadPresenter::start(writer).expect("start render thread");
            let events = ScriptedEventSource::new(
                INITIAL_COLS,
                INITIAL_ROWS,
                [
                    Event::Key(KeyEvent::new(KeyCode::Char('+'))),
                    Event::Key(KeyEvent::new(KeyCode::Char('q'))),
                ],
            );
            let mut prog = Program::with_event_source(
                Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
                events,
                BackendFeatures::default(),
                presenter,
                fixture_program_config(ScreenMode::Inline {
                    ui_height: INLINE_UI_HEIGHT,
                }),
            )
            .expect("construct render-thread program");
            prog.run().expect("run render-thread program");
        }
        other => panic!("unsupported isolated host: {other}"),
    }
}

fn assert_isolated_host_has_no_output_escape(host: &str) {
    let output = Command::new(std::env::current_exe().expect("test binary path"))
        .args([
            "--ignored",
            "--exact",
            "ucr11_isolated_host_escape_child",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ])
        .env(ENV_ISOLATED_HOST, host)
        .output()
        .expect("spawn isolated host child");
    assert!(
        output.status.success(),
        "isolated host child ({host}) failed: {:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        detect_host_output_escape(&output.stdout),
        None,
        "isolated host ({host}) leaked fixture bytes to stdout: {:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(
        detect_host_output_escape(&output.stderr),
        None,
        "isolated host ({host}) leaked fixture bytes to stderr: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
}

// =============================================================================
// Host 1: Headless Program (step API, minimal presenter, and full run() loop)
// =============================================================================

#[test]
fn headless_host_presenter_coverage_and_fault_propagation() {
    // 1a. Headless step lifecycle with AltScreen (no forced_size so resize
    // events flow through) verifies effective_frame_height fallback (80x24 -> 52x8
    // without overriding render_height_hint).
    let cfg = fixture_program_config(ScreenMode::AltScreen);
    let mut program = Program::new_headless_with_presenter(
        Ucr11FixtureModel::new((80, 24)),
        cfg,
        RecordingPresenter::new(FailAt::None),
    )
    .expect("construct headless program with recording presenter");

    program
        .init_headless(Duration::from_secs(2))
        .expect("init_headless");
    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Char('+'))),
            Duration::from_secs(2),
        )
        .expect("step '+'");
    program
        .step_headless_event(
            Event::Resize {
                width: RESIZED_COLS,
                height: RESIZED_ROWS,
            },
            Duration::from_secs(2),
        )
        .expect("step resize");
    program
        .step_headless_event(
            Event::Key(KeyEvent::new(KeyCode::Char('q'))),
            Duration::from_secs(2),
        )
        .expect("step 'q'");
    program.shutdown_headless().expect("shutdown_headless");

    assert!(!program.is_running());
    assert_eq!(program.model().shutdown_calls, 1);
    assert!(program.model().errors.is_empty());

    let presenter = program.into_presenter();
    assert_eq!(
        presenter.resizes,
        vec![(80, 24), (RESIZED_COLS, RESIZED_ROWS)]
    );
    assert_eq!(
        presenter.frames.len(),
        3,
        "expected init + '+' + resize frames"
    );
    assert_eq!(
        (presenter.frames[0].cols, presenter.frames[0].rows),
        (80, 24)
    );
    assert_eq!(
        (presenter.frames[1].cols, presenter.frames[1].rows),
        (80, 24)
    );
    assert_eq!(
        (presenter.frames[2].cols, presenter.frames[2].rows),
        (RESIZED_COLS, RESIZED_ROWS)
    );
    assert_eq!(
        presenter.notify_resizes,
        vec![(RESIZED_COLS, RESIZED_ROWS)],
        "headless resize must forward notify_resize to presenter"
    );
    assert!(
        presenter.flush_calls >= 1,
        "headless lifecycle must flush presenter at least once"
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(0, 80, 24, (80, 24)),
            &presenter.frames[0].lines
        ),
        None
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, 80, 24, (80, 24)),
            &presenter.frames[1].lines
        ),
        None
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, RESIZED_COLS, RESIZED_ROWS, (RESIZED_COLS, RESIZED_ROWS)),
            &presenter.frames[2].lines
        ),
        None
    );
    assert_eq!(
        presenter.logs,
        vec![
            SENTINEL_LOG_INIT_CLEAN,
            SENTINEL_LOG_STEP_1,
            SENTINEL_LOG_SGR_CLEAN,
            SENTINEL_SHUTDOWN,
        ]
    );
    assert_eq!(presenter.osc52_sets.len(), 1);
    assert_eq!(presenter.osc52_sets[0].1, SENTINEL_CLIP_1.as_bytes());
    assert_eq!(presenter.begin_shutdown_calls, 1);

    // 1b. Minimal custom presenter (no screen_mode/render_height_hint overrides)
    // still receives configured Inline height AND final dirty inline frame on
    // clean Cmd::quit() via Program's effective_screen_mode().
    {
        struct QuitWithDirtyStateModel {
            count: u32,
        }
        impl Model for QuitWithDirtyStateModel {
            type Message = Event;
            fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
                if let Event::Key(KeyEvent {
                    code: KeyCode::Char('q'),
                    ..
                }) = msg
                {
                    self.count += 1;
                    return Cmd::quit();
                }
                Cmd::none()
            }
            fn view(&self, frame: &mut Frame) {
                let w = frame.width();
                let h = frame.height();
                Paragraph::new(format!("{SENTINEL_FRAME_PREFIX}count={}", self.count))
                    .render(Rect::new(0, 0, w, 1), frame);
                if h > 1 {
                    Paragraph::new(format!(
                        "{SENTINEL_SIZE_PREFIX}{w}x{h} state={INITIAL_COLS}x{INITIAL_ROWS}"
                    ))
                    .render(Rect::new(0, 1, w, 1), frame);
                }
                if h > 2 {
                    Paragraph::new(format!("{SENTINEL_TAG_PREFIX}c{}-w{w}-h{h}", self.count))
                        .render(Rect::new(0, 2, w, 1), frame);
                }
            }
        }
        let minimal_events = ScriptedEventSource::new(
            INITIAL_COLS,
            INITIAL_ROWS,
            [Event::Key(KeyEvent::new(KeyCode::Char('q')))],
        );
        let minimal_cfg = fixture_program_config(ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        });
        let mut minimal_prog = Program::with_event_source(
            QuitWithDirtyStateModel { count: 0 },
            minimal_events,
            BackendFeatures::default(),
            MinimalCustomPresenter::new(),
            minimal_cfg,
        )
        .expect("construct minimal presenter program");
        minimal_prog.run().expect("run minimal presenter program");
        let minimal_frames = minimal_prog.into_presenter().frames;
        assert_eq!(
            minimal_frames.len(),
            2,
            "minimal custom presenter in Inline mode must render both initial frame and final dirty frame on Cmd::quit()"
        );
        assert_eq!(
            (minimal_frames[0].0, minimal_frames[0].1),
            (INITIAL_COLS, INLINE_UI_HEIGHT)
        );
        assert_eq!(
            (minimal_frames[1].0, minimal_frames[1].1),
            (INITIAL_COLS, INLINE_UI_HEIGHT)
        );
        assert_eq!(
            first_frame_divergence(
                &expected_frame_rows(
                    0,
                    INITIAL_COLS,
                    INLINE_UI_HEIGHT,
                    (INITIAL_COLS, INITIAL_ROWS)
                ),
                &minimal_frames[0].2
            ),
            None
        );
        assert_eq!(
            first_frame_divergence(
                &expected_frame_rows(
                    1,
                    INITIAL_COLS,
                    INLINE_UI_HEIGHT,
                    (INITIAL_COLS, INITIAL_ROWS)
                ),
                &minimal_frames[1].2
            ),
            None
        );
    }

    // 1c. Direct headless step/shutdown fault propagation on new_headless_with_presenter.
    {
        let cfg = fixture_program_config(ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        })
        .with_forced_size(INITIAL_COLS, INITIAL_ROWS);
        let mut p = Program::new_headless_with_presenter(
            Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
            cfg,
            RecordingPresenter::new(FailAt::BeginShutdown),
        )
        .expect("construct headless shutdown-fault program");
        p.init_headless(Duration::from_secs(2))
            .expect("init before shutdown fault");
        let err = p
            .shutdown_headless()
            .expect_err("shutdown_headless must propagate begin_shutdown fault");
        assert!(err.to_string().contains("ucr11-injected-shutdown-fault"));
        assert_eq!(p.model().shutdown_calls, 1);
        assert!(
            p.model()
                .errors
                .iter()
                .any(|m| m.contains("ucr11-injected-shutdown-fault")),
            "shutdown_headless fault must invoke Model::on_error"
        );
    }

    // 1d. Full Program::run() loop with Inline mode verifies set_screen_mode
    // propagation and Inline effective_frame_height (48x4 -> 52x4).
    let events = ScriptedEventSource::new(
        INITIAL_COLS,
        INITIAL_ROWS,
        [
            Event::Key(KeyEvent::new(KeyCode::Char('+'))),
            Event::Resize {
                width: RESIZED_COLS,
                height: RESIZED_ROWS,
            },
            Event::Key(KeyEvent::new(KeyCode::Char('q'))),
        ],
    );
    let inline_cfg = fixture_program_config(ScreenMode::Inline {
        ui_height: INLINE_UI_HEIGHT,
    });
    let mut run_prog = Program::with_event_source(
        Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        events,
        BackendFeatures::default(),
        RecordingPresenter::new(FailAt::None),
        inline_cfg,
    )
    .expect("with_event_source");
    run_prog.run().expect("Program::run completes cleanly");
    assert_eq!(run_prog.model().shutdown_calls, 1);
    assert!(run_prog.model().errors.is_empty());

    let run_presenter = run_prog.into_presenter();
    assert_eq!(
        run_presenter.screen_mode_calls,
        vec![ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT
        }]
    );
    assert!(
        run_presenter.frames.len() >= 2,
        "expected initial + post-resize frames, got {}",
        run_presenter.frames.len()
    );
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(
                0,
                INITIAL_COLS,
                INLINE_UI_HEIGHT,
                (INITIAL_COLS, INITIAL_ROWS)
            ),
            &run_presenter.frames[0].lines
        ),
        None
    );
    let last_frame = run_presenter.frames.last().expect("final frame");
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(
                1,
                RESIZED_COLS,
                INLINE_UI_HEIGHT,
                (RESIZED_COLS, RESIZED_ROWS)
            ),
            &last_frame.lines
        ),
        None
    );
    assert_eq!(run_presenter.begin_shutdown_calls, 1);

    // 1e. Presenter failure propagation across every presenter hook.
    for (fault, expected_needle) in [
        (FailAt::Present, "ucr11-injected-present-fault"),
        (FailAt::Log, "ucr11-injected-log-fault"),
        (FailAt::Osc52, "ucr11-injected-osc52-fault"),
        (FailAt::Flush, "ucr11-injected-flush-fault"),
        (FailAt::BeginShutdown, "ucr11-injected-shutdown-fault"),
    ] {
        let events = ScriptedEventSource::new(
            INITIAL_COLS,
            INITIAL_ROWS,
            [
                Event::Key(KeyEvent::new(KeyCode::Char('+'))),
                Event::Key(KeyEvent::new(KeyCode::Char('q'))),
            ],
        );
        let cfg = fixture_program_config(ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        });
        let mut failing = Program::with_event_source(
            Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
            events,
            BackendFeatures::default(),
            RecordingPresenter::new(fault),
            cfg,
        )
        .expect("construct failing program");
        let err = match failing.run() {
            Ok(()) => panic!("fault {fault:?} must propagate out of Program::run"),
            Err(err) => err,
        };
        assert!(
            err.to_string().contains(expected_needle),
            "fault {fault:?}: expected '{expected_needle}' in '{err}'"
        );
        assert_eq!(
            failing.model().shutdown_calls,
            1,
            "fault {fault:?}: on_shutdown must still run once"
        );
        assert!(
            failing
                .model()
                .errors
                .iter()
                .any(|msg| msg.contains(expected_needle)),
            "fault {fault:?}: on_error must observe '{expected_needle}', got {:?}",
            failing.model().errors
        );
        assert_eq!(
            failing.presenter().begin_shutdown_calls,
            1,
            "fault {fault:?}: presenter.begin_shutdown must still execute"
        );
    }

    // 1f. Isolated subprocess confirms zero stdout/stderr escape on headless host.
    assert_isolated_host_has_no_output_escape("headless");
}

#[test]
fn failing_controls_detect_cell_divergence_and_host_escape() {
    // Control 1: 1-cell mutation is caught at the exact (x, y) coordinate.
    let expected = expected_frame_rows(
        1,
        INITIAL_COLS,
        INLINE_UI_HEIGHT,
        (INITIAL_COLS, INITIAL_ROWS),
    );
    let mut mutated = expected.clone();
    mutated[1].replace_range(12..13, "X");
    let div = first_frame_divergence(&expected, &mutated)
        .expect("mutated frame control must report divergence");
    assert_eq!(div.x, 12);
    assert_eq!(div.y, 1);
    assert_eq!(div.observed, 'X');

    // Control 2: plain leaked host bytes are caught at the exact byte offset.
    let clean = b"running 1 test\n.\ntest result: ok. 1 passed\n";
    assert_eq!(detect_host_output_escape(clean), None);
    let leaked = b"prefix-bytes UCR11-LOG-STEP:1 suffix";
    let esc =
        detect_host_output_escape(leaked).expect("leaked host output control must report escape");
    assert_eq!(esc.byte_offset, 13);
    assert_eq!(esc.sentinel, "UCR11-LOG");

    // Control 3: ANSI-interleaved sentinel leak and stray CSI presentation
    // escape cannot evade the host-output escape detector.
    let styled_leak = b"ok UCR11-\x1b[31mFRAME:\x1b[0mcount=1";
    let styled_esc = detect_host_output_escape(styled_leak)
        .expect("ANSI-interleaved sentinel leak must be detected");
    assert_eq!(styled_esc.byte_offset, 3);
    assert_eq!(styled_esc.sentinel, "UCR11-FRAME");

    let csi_leak = b"clean \x1b[?2026h body";
    let csi_esc =
        detect_host_output_escape(csi_leak).expect("stray CSI sync-output escape must be detected");
    assert_eq!(csi_esc.byte_offset, 6);
    assert_eq!(csi_esc.sentinel, "CSI-SYNC-BEGIN");

    // Control 4: UTF-8 characters containing 0x9b/0x9c/0x9d continuation bytes
    // (” = E2 80 9D, ▛ = E2 96 9B) and 3-byte ECMA-48 nF escapes (ESC ( B) must
    // not mask a trailing ANSI-interleaved sentinel leak.
    let utf8_and_nf_leak = "prefix \u{201d} \u{259b} UCR11\x1b(B-FRAME:count=1".as_bytes();
    let utf8_esc = detect_host_output_escape(utf8_and_nf_leak)
        .expect("UTF-8 continuation bytes and ESC(B must not mask interleaved sentinel leak");
    assert_eq!(utf8_esc.sentinel, "UCR11-FRAME");
}

// =============================================================================
// Host 2: Dedicated RenderThreadPresenter (Mode B)
// =============================================================================

#[cfg(feature = "render-thread")]
#[test]
fn render_thread_host_presenter_coverage_and_fault_propagation() {
    use std::sync::{Arc, Mutex};

    use ftui::{RenderThreadPresenter, TerminalWriter, UiAnchor};
    use ftui_pty::virtual_terminal::VirtualTerminal;

    #[derive(Clone)]
    struct SharedSink {
        bytes: Arc<Mutex<Vec<u8>>>,
        fail_writes: bool,
    }

    impl io::Write for SharedSink {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.fail_writes {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "ucr11-render-thread-sink-fault",
                ));
            }
            self.bytes
                .lock()
                .expect("lock sink bytes")
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            if self.fail_writes {
                return Err(io::Error::new(
                    io::ErrorKind::BrokenPipe,
                    "ucr11-render-thread-sink-fault",
                ));
            }
            Ok(())
        }
    }

    // 2a. AltScreen path: decode emitted ANSI bytes via VirtualTerminal and
    // verify rendered rows against the independent expected-result oracle.
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let mut caps = TerminalCapabilities::basic();
    caps.osc52_clipboard = true;
    let writer = TerminalWriter::new(
        SharedSink {
            bytes: Arc::clone(&bytes),
            fail_writes: false,
        },
        ScreenMode::AltScreen,
        UiAnchor::Bottom,
        caps,
    );
    let presenter = RenderThreadPresenter::start(writer).expect("start RenderThreadPresenter");
    let events = ScriptedEventSource::new(
        INITIAL_COLS,
        INITIAL_ROWS,
        [
            Event::Key(KeyEvent::new(KeyCode::Char('+'))),
            Event::Key(KeyEvent::new(KeyCode::Char('q'))),
        ],
    );
    let mut prog = Program::with_event_source(
        Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        events,
        BackendFeatures::default(),
        presenter,
        fixture_program_config(ScreenMode::AltScreen),
    )
    .expect("construct render-thread program");
    prog.run().expect("render-thread program runs cleanly");
    assert_eq!(prog.model().shutdown_calls, 1);
    assert!(prog.model().errors.is_empty());

    let raw_ansi = bytes.lock().expect("lock captured ANSI").clone();
    let mut vt = VirtualTerminal::new(INITIAL_COLS, INITIAL_ROWS);
    vt.feed(&raw_ansi);
    let vt_rows: Vec<String> = (0..INITIAL_ROWS)
        .map(|y| {
            let mut line = vt.row_text(y);
            let target = usize::from(INITIAL_COLS);
            let current = line.chars().count();
            if current < target {
                line.extend(std::iter::repeat_n(' ', target - current));
            }
            line
        })
        .collect();
    assert_eq!(
        first_frame_divergence(
            &expected_frame_rows(1, INITIAL_COLS, INITIAL_ROWS, (INITIAL_COLS, INITIAL_ROWS)),
            &vt_rows
        ),
        None,
        "render-thread VT screen diverged from independent oracle:\n{vt_rows:?}"
    );
    let raw_lossy = String::from_utf8_lossy(&raw_ansi);
    assert!(
        raw_lossy.contains(SENTINEL_CLIP_1_BASE64),
        "render-thread output missing OSC 52 payload"
    );

    // 2b. Inline path: verify log delivery, Strip/SgrOnly sanitization, resize,
    // and on_shutdown log emission through RenderThreadPresenter.
    let inline_bytes = Arc::new(Mutex::new(Vec::new()));
    let inline_writer = TerminalWriter::new(
        SharedSink {
            bytes: Arc::clone(&inline_bytes),
            fail_writes: false,
        },
        ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        },
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    let inline_presenter =
        RenderThreadPresenter::start(inline_writer).expect("start inline RenderThreadPresenter");
    let inline_events = ScriptedEventSource::new(
        INITIAL_COLS,
        INITIAL_ROWS,
        [
            Event::Key(KeyEvent::new(KeyCode::Char('+'))),
            Event::Resize {
                width: RESIZED_COLS,
                height: RESIZED_ROWS,
            },
            Event::Key(KeyEvent::new(KeyCode::Char('q'))),
        ],
    );
    let mut inline_prog = Program::with_event_source(
        Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        inline_events,
        BackendFeatures::default(),
        inline_presenter,
        fixture_program_config(ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        }),
    )
    .expect("construct inline render-thread program");
    inline_prog
        .run()
        .expect("inline render-thread program runs cleanly");
    let inline_raw = inline_bytes.lock().expect("lock inline ANSI").clone();
    let inline_lossy = String::from_utf8_lossy(&inline_raw);
    assert!(
        inline_lossy.contains(SENTINEL_LOG_INIT_CLEAN),
        "inline render-thread missing init log"
    );
    assert!(
        inline_lossy.contains(SENTINEL_LOG_STEP_1),
        "inline render-thread missing step log"
    );
    assert!(
        inline_lossy.contains(SENTINEL_LOG_SGR_CLEAN),
        "inline render-thread missing SGR-sanitized log"
    );
    assert!(
        !inline_lossy.contains(SENTINEL_LOG_INIT_RAW),
        "inline render-thread failed to strip CSI 2J from Cmd::log"
    );
    assert!(
        inline_lossy.contains(SENTINEL_SHUTDOWN),
        "inline render-thread missing on_shutdown log"
    );
    assert!(
        inline_lossy.contains("52x4 state=52x8"),
        "inline render-thread missing post-resize frame"
    );

    // 2c. Fault propagation: write failure on background render thread surfaces
    // the exact injected sink error through Program::run(), invokes on_error,
    // and still executes on_shutdown.
    let failing_writer = TerminalWriter::new(
        SharedSink {
            bytes: Arc::new(Mutex::new(Vec::new())),
            fail_writes: true,
        },
        ScreenMode::AltScreen,
        UiAnchor::Bottom,
        TerminalCapabilities::basic(),
    );
    let failing_presenter =
        RenderThreadPresenter::start(failing_writer).expect("start failing RenderThreadPresenter");
    let failing_events = ScriptedEventSource::new(
        INITIAL_COLS,
        INITIAL_ROWS,
        [
            Event::Key(KeyEvent::new(KeyCode::Char('+'))),
            Event::Key(KeyEvent::new(KeyCode::Char('q'))),
        ],
    );
    let mut failing_prog = Program::with_event_source(
        Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS)),
        failing_events,
        BackendFeatures::default(),
        failing_presenter,
        fixture_program_config(ScreenMode::AltScreen),
    )
    .expect("construct failing render-thread program");
    let err = failing_prog
        .run()
        .expect_err("render-thread writer failure must propagate");
    assert!(
        err.to_string().contains("ucr11-render-thread-sink-fault"),
        "expected injected sink fault message, got: {err}"
    );
    assert_eq!(failing_prog.model().shutdown_calls, 1);
    assert!(
        failing_prog
            .model()
            .errors
            .iter()
            .any(|m| m.contains("ucr11-render-thread-sink-fault")),
        "render-thread fault must report sink error to Model::on_error, got {:?}",
        failing_prog.model().errors
    );

    // 2d. Isolated subprocess confirms zero stdout/stderr escape on render-thread host.
    assert_isolated_host_has_no_output_escape("render_thread");
}

// =============================================================================
// Hosts 3 & 4: Live Unix PTY hosts (`native-tty` and `crossterm`)
// =============================================================================

#[cfg(all(unix, any(feature = "native-backend", feature = "crossterm")))]
mod unix_pty_hosts {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::Instant;

    use ftui_pty::{PtyConfig, spawn_command};
    use portable_pty::{CommandBuilder, PtySize};

    const ENV_HOST: &str = "FTUI_UCR11_CHILD_HOST";
    const ENV_ADDR: &str = "FTUI_UCR11_CONTROL_ADDR";
    const ENV_FAIL_AT: &str = "FTUI_UCR11_FAIL_AT";
    const ENV_LEAK_CONTROL: &str = "FTUI_UCR11_LEAK_CONTROL";

    fn encode_wire(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for ch in s.chars() {
            match ch {
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                '\x1b' => out.push_str("\\e"),
                c => out.push(c),
            }
        }
        out
    }

    fn decode_wire(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        let mut chars = s.chars();
        while let Some(ch) = chars.next() {
            if ch == '\\' {
                match chars.next() {
                    Some('\\') => out.push('\\'),
                    Some('n') => out.push('\n'),
                    Some('r') => out.push('\r'),
                    Some('t') => out.push('\t'),
                    Some('e') => out.push('\x1b'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => out.push('\\'),
                }
            } else {
                out.push(ch);
            }
        }
        out
    }

    fn send_summary(
        stream: &mut TcpStream,
        run_result: &io::Result<()>,
        model: &Ucr11FixtureModel,
        presenter: &RecordingPresenter,
    ) {
        for (cols, rows) in &presenter.resizes {
            let _ = writeln!(stream, "RESIZE {cols} {rows}");
        }
        for frame in &presenter.frames {
            let encoded_lines: Vec<String> = frame.lines.iter().map(|l| encode_wire(l)).collect();
            let _ = writeln!(
                stream,
                "FRAME {} {} {}",
                frame.cols,
                frame.rows,
                encoded_lines.join("\t")
            );
        }
        for log in &presenter.logs {
            let _ = writeln!(stream, "LOG {}", encode_wire(log));
        }
        for (_, data) in &presenter.osc52_sets {
            let _ = writeln!(
                stream,
                "OSC52 {}",
                encode_wire(&String::from_utf8_lossy(data))
            );
        }
        for err in &model.errors {
            let _ = writeln!(stream, "MODEL_ERROR {}", encode_wire(err));
        }
        let _ = writeln!(
            stream,
            "COUNTS {} {}",
            model.shutdown_calls, presenter.begin_shutdown_calls
        );
        match run_result {
            Ok(()) => {
                let _ = writeln!(stream, "RESULT OK");
            }
            Err(err) => {
                let _ = writeln!(stream, "RESULT ERR {}", encode_wire(&err.to_string()));
            }
        }
        let _ = writeln!(stream, "END");
        let _ = stream.flush();
    }

    #[test]
    #[ignore = "entry point: spawned inside a live PTY by native/crossterm host coverage tests"]
    fn ucr11_pty_child_entry() {
        let host = std::env::var(ENV_HOST).expect("FTUI_UCR11_CHILD_HOST");
        let addr = std::env::var(ENV_ADDR).expect("FTUI_UCR11_CONTROL_ADDR");
        let fail_at = FailAt::from_env(&std::env::var(ENV_FAIL_AT).unwrap_or_default());
        let leak_control = std::env::var(ENV_LEAK_CONTROL).as_deref() == Ok("1");

        let stream = TcpStream::connect(&addr).expect("connect to UCR-11 control listener");
        let mut summary_stream = stream.try_clone().expect("clone control stream");

        let mut model = Ucr11FixtureModel::new((INITIAL_COLS, INITIAL_ROWS));
        model.leak_control_to_stdout = leak_control;
        let presenter = RecordingPresenter::new(fail_at).with_control_stream(stream);
        let cfg = fixture_program_config(ScreenMode::Inline {
            ui_height: INLINE_UI_HEIGHT,
        });

        match host.as_str() {
            #[cfg(feature = "native-backend")]
            "native" => {
                let mut prog = Program::with_native_backend_presenter(model, cfg, presenter)
                    .expect("open native PTY program with presenter");
                let res = prog.run();
                send_summary(&mut summary_stream, &res, prog.model(), prog.presenter());
            }
            "default_open" => {
                let mut prog = Program::open_with_presenter(model, cfg, presenter)
                    .expect("open default backend program with presenter");
                let res = prog.run();
                send_summary(&mut summary_stream, &res, prog.model(), prog.presenter());
            }
            #[cfg(feature = "crossterm")]
            "crossterm" => {
                let mut prog = Program::with_config_presenter(model, cfg, presenter)
                    .expect("open crossterm PTY program with presenter");
                let res = prog.run();
                send_summary(&mut summary_stream, &res, prog.model(), prog.presenter());
            }
            other => panic!("unsupported or disabled UCR-11 PTY child host: {other}"),
        }
    }

    struct PtyRunReport {
        resizes: Vec<(u16, u16)>,
        frames: Vec<RecordedFrame>,
        logs: Vec<String>,
        osc52: Vec<String>,
        model_errors: Vec<String>,
        model_shutdown_calls: usize,
        presenter_shutdown_calls: usize,
        run_result: Result<(), String>,
        pty_bytes: Vec<u8>,
    }

    fn run_pty_host_scenario(host: &str, fail_at: FailAt, leak_control: bool) -> PtyRunReport {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
        let addr = listener.local_addr().expect("listener addr");

        let mut cmd = CommandBuilder::new(std::env::current_exe().expect("test binary path"));
        cmd.args([
            "--ignored",
            "--exact",
            "unix_pty_hosts::ucr11_pty_child_entry",
            "--nocapture",
            "--test-threads=1",
            "-q",
        ]);
        cmd.env(ENV_HOST, host);
        cmd.env(ENV_ADDR, addr.to_string());
        cmd.env(ENV_FAIL_AT, fail_at.as_str());
        cmd.env(ENV_LEAK_CONTROL, if leak_control { "1" } else { "0" });
        for name in [
            "TMUX",
            "TMUX_PANE",
            "STY",
            "ZELLIJ",
            "ZELLIJ_SESSION_NAME",
            "WEZTERM_UNIX_SOCKET",
            "WEZTERM_PANE",
            "KITTY_WINDOW_ID",
            "FTUI_CAPS_PROBE",
        ] {
            cmd.env_remove(name);
        }

        let mut session = spawn_command(
            PtyConfig::default()
                .with_size(INITIAL_COLS, INITIAL_ROWS)
                .with_term("xterm-256color")
                .logging(false),
            cmd,
        )
        .expect("spawn UCR-11 PTY child");

        listener
            .set_nonblocking(true)
            .expect("set listener nonblocking");
        let accept_deadline = Instant::now() + Duration::from_secs(20);
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    assert!(
                        Instant::now() < accept_deadline,
                        "timed out waiting for PTY child ({host}) to connect; PTY output:\n{}",
                        String::from_utf8_lossy(&session.read_output())
                    );
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("accept failed: {err}"),
            }
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(20)))
            .expect("set control stream read timeout");
        let mut reader = BufReader::new(stream);

        let mut resizes = Vec::new();
        let mut frames = Vec::new();
        let mut logs = Vec::new();
        let mut osc52 = Vec::new();
        let mut model_errors = Vec::new();
        let mut model_shutdown_calls = 0;
        let mut presenter_shutdown_calls = 0;
        let mut run_result = Err("child did not send RESULT".to_owned());

        let mut sent_plus = false;
        let mut sent_resize = false;
        let mut sent_quit = false;

        let mut line = String::new();
        loop {
            line.clear();
            let n = match reader.read_line(&mut line) {
                Ok(n) => n,
                Err(err) => panic!(
                    "read control line failed ({host}, fail_at={fail_at:?}): {err}\nPTY output:\n{}",
                    String::from_utf8_lossy(&session.read_output())
                ),
            };
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if let Some(rest) = trimmed.strip_prefix("EVENT_FRAME ") {
                let parts: Vec<&str> = rest.split_whitespace().collect();
                let frame_idx: usize = parts[0].parse().expect("frame idx");
                let cols: u16 = parts[1].parse().expect("cols");
                let count_tag = parts.get(3).copied().unwrap_or("");
                if fail_at == FailAt::None {
                    if frame_idx == 0 && !sent_plus {
                        sent_plus = true;
                        session.send_input(b"+").expect("send '+'");
                    } else if count_tag == "1" && !sent_resize {
                        sent_resize = true;
                        session
                            .master()
                            .resize(PtySize {
                                rows: RESIZED_ROWS,
                                cols: RESIZED_COLS,
                                pixel_width: 0,
                                pixel_height: 0,
                            })
                            .expect("resize PTY");
                    } else if sent_resize && cols == RESIZED_COLS && !sent_quit {
                        sent_quit = true;
                        session.send_input(b"q").expect("send 'q'");
                    }
                } else if !sent_quit {
                    // For Osc52/Flush/BeginShutdown faults, drive '+' then 'q' so
                    // the target presenter hook executes cleanly.
                    if !sent_plus {
                        sent_plus = true;
                        let _ = session.send_input(b"+");
                    }
                    sent_quit = true;
                    let _ = session.send_input(b"q");
                }
            } else if let Some(rest) = trimmed.strip_prefix("RESIZE ") {
                let mut parts = rest.split_whitespace();
                let c: u16 = parts.next().unwrap().parse().unwrap();
                let r: u16 = parts.next().unwrap().parse().unwrap();
                resizes.push((c, r));
            } else if let Some(rest) = trimmed.strip_prefix("FRAME ") {
                let mut parts = rest.splitn(3, ' ');
                let cols: u16 = parts.next().unwrap().parse().unwrap();
                let rows: u16 = parts.next().unwrap().parse().unwrap();
                let payload = parts.next().unwrap_or("");
                let lines = payload.split('\t').map(decode_wire).collect();
                frames.push(RecordedFrame { cols, rows, lines });
            } else if let Some(rest) = trimmed.strip_prefix("LOG ") {
                logs.push(decode_wire(rest));
            } else if let Some(rest) = trimmed.strip_prefix("OSC52 ") {
                osc52.push(decode_wire(rest));
            } else if let Some(rest) = trimmed.strip_prefix("MODEL_ERROR ") {
                model_errors.push(decode_wire(rest));
            } else if let Some(rest) = trimmed.strip_prefix("COUNTS ") {
                let mut parts = rest.split_whitespace();
                model_shutdown_calls = parts.next().unwrap().parse().unwrap();
                presenter_shutdown_calls = parts.next().unwrap().parse().unwrap();
            } else if trimmed == "RESULT OK" {
                run_result = Ok(());
            } else if let Some(rest) = trimmed.strip_prefix("RESULT ERR ") {
                run_result = Err(decode_wire(rest));
            } else if trimmed == "END" {
                break;
            }
        }

        let status = session
            .wait_and_drain(Duration::from_secs(5))
            .expect("wait PTY child exit");
        let pty_bytes = session.read_output();
        assert!(
            status.success(),
            "PTY child ({host}, fail_at={fail_at:?}) exited non-zero: {status:?}\n{}",
            String::from_utf8_lossy(&pty_bytes)
        );

        PtyRunReport {
            resizes,
            frames,
            logs,
            osc52,
            model_errors,
            model_shutdown_calls,
            presenter_shutdown_calls,
            run_result,
            pty_bytes,
        }
    }

    fn verify_live_pty_host(host: &str) {
        // 1. Happy path: frame content vs oracle, logs, OSC 52, resize, teardown,
        //    and ZERO fixture escape into host PTY bytes.
        let report = run_pty_host_scenario(host, FailAt::None, false);
        assert_eq!(
            report.run_result,
            Ok(()),
            "{host}: expected clean Program::run()"
        );
        assert_eq!(report.model_shutdown_calls, 1, "{host}: on_shutdown count");
        assert_eq!(
            report.presenter_shutdown_calls, 1,
            "{host}: presenter.begin_shutdown count"
        );
        assert!(
            report.model_errors.is_empty(),
            "{host}: unexpected model errors: {:?}",
            report.model_errors
        );
        assert!(
            report.resizes.first() == Some(&(INITIAL_COLS, INITIAL_ROWS))
                && report.resizes.last() == Some(&(RESIZED_COLS, RESIZED_ROWS)),
            "{host}: unexpected resize sequence: {:?}",
            report.resizes
        );
        assert!(
            report.frames.len() >= 3,
            "{host}: expected at least 3 frames (init, '+', resize), got {}",
            report.frames.len()
        );
        assert_eq!(
            first_frame_divergence(
                &expected_frame_rows(
                    0,
                    INITIAL_COLS,
                    INLINE_UI_HEIGHT,
                    (INITIAL_COLS, INITIAL_ROWS)
                ),
                &report.frames[0].lines
            ),
            None,
            "{host}: initial frame diverged from oracle"
        );
        let expected_after_plus = expected_frame_rows(
            1,
            INITIAL_COLS,
            INLINE_UI_HEIGHT,
            (INITIAL_COLS, INITIAL_ROWS),
        );
        assert!(
            report.frames.iter().any(|frame| {
                frame.cols == INITIAL_COLS
                    && frame.rows == INLINE_UI_HEIGHT
                    && first_frame_divergence(&expected_after_plus, &frame.lines).is_none()
            }),
            "{host}: missing intermediate post-'+' 48x4 frame matching oracle"
        );
        let final_frame = report.frames.last().expect("final frame");
        assert_eq!(
            first_frame_divergence(
                &expected_frame_rows(
                    1,
                    RESIZED_COLS,
                    INLINE_UI_HEIGHT,
                    (RESIZED_COLS, RESIZED_ROWS)
                ),
                &final_frame.lines
            ),
            None,
            "{host}: post-resize frame diverged from oracle"
        );
        assert_eq!(
            report.logs,
            vec![
                SENTINEL_LOG_INIT_CLEAN,
                SENTINEL_LOG_STEP_1,
                SENTINEL_LOG_SGR_CLEAN,
                SENTINEL_SHUTDOWN,
            ],
            "{host}: recorded logs diverged"
        );
        assert_eq!(
            report.osc52,
            vec![SENTINEL_CLIP_1],
            "{host}: OSC 52 mismatch"
        );
        assert_eq!(
            detect_host_output_escape(&report.pty_bytes),
            None,
            "{host}: fixture payload escaped to host PTY output! bytes={:?}",
            String::from_utf8_lossy(&report.pty_bytes)
        );

        // 2. Presenter failure propagation inside live PTY across all five hooks.
        for (fault, needle) in [
            (FailAt::Present, "ucr11-injected-present-fault"),
            (FailAt::Log, "ucr11-injected-log-fault"),
            (FailAt::Osc52, "ucr11-injected-osc52-fault"),
            (FailAt::Flush, "ucr11-injected-flush-fault"),
            (FailAt::BeginShutdown, "ucr11-injected-shutdown-fault"),
        ] {
            let fault_report = run_pty_host_scenario(host, fault, false);
            let err_msg = match fault_report.run_result {
                Ok(()) => panic!("{host}: fault {fault:?} must return Err"),
                Err(msg) => msg,
            };
            assert!(
                err_msg.contains(needle),
                "{host}: fault {fault:?} expected '{needle}' in '{err_msg}'"
            );
            assert_eq!(fault_report.model_shutdown_calls, 1);
            assert_eq!(fault_report.presenter_shutdown_calls, 1);
            assert!(
                fault_report.model_errors.iter().any(|m| m.contains(needle)),
                "{host}: fault {fault:?} on_error missed '{needle}': {:?}",
                fault_report.model_errors
            );
            assert_eq!(
                detect_host_output_escape(&fault_report.pty_bytes),
                None,
                "{host}: fault {fault:?} leaked fixture bytes into PTY"
            );
        }

        // 3. Failing control inside live PTY: deliberate leak to stdout MUST be
        //    caught by the host-output escape detector.
        let leak_report = run_pty_host_scenario(host, FailAt::None, true);
        let Some(escape) = detect_host_output_escape(&leak_report.pty_bytes) else {
            panic!("{host}: failing leak control MUST be detected by escape detector");
        };
        assert_eq!(escape.sentinel, "UCR11-FRAME");
    }

    #[cfg(feature = "native-backend")]
    #[test]
    fn native_tty_pty_host_presenter_coverage_escape_detector_and_failing_control() {
        verify_live_pty_host("native");
        verify_live_pty_host("default_open");
    }

    #[cfg(feature = "crossterm")]
    #[test]
    fn crossterm_pty_host_presenter_coverage_escape_detector_and_failing_control() {
        verify_live_pty_host("crossterm");
        #[cfg(not(feature = "native-backend"))]
        verify_live_pty_host("default_open");
    }
}
