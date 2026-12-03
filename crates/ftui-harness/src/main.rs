#![forbid(unsafe_code)]

//! Agent Harness Reference Application
//!
//! This is the PRIMARY reference application for FrankenTUI, demonstrating:
//! - Inline mode with streaming logs and stable UI chrome
//! - Elm/Bubbletea-style Model/Update/View pattern
//! - LogViewer, StatusLine, TextInput, and Spinner widgets
//! - No flicker, no cursor corruption, reliable cleanup
//!
//! # Running
//!
//! ```sh
//! cargo run -p ftui-harness
//! ```
//!
//! # Controls
//!
//! - Type to enter text in the input field
//! - Enter: Submit command (echoed to log)
//! - Escape: Clear input (if text present), cancel task (if running), or close overlay
//! - Esc Esc: Toggle tree view overlay (double-tap within 250ms)
//! - Ctrl+C: Clear input (if text present), cancel task (if running), or quit
//! - Ctrl+D: Soft quit (cancel task if running, otherwise quit)
//! - Ctrl+Q: Hard quit (immediate exit)
//! - Ctrl+T: Cycle theme
//! - Page Up/Down: Scroll log viewer
//!
//! # Keybinding Policy
//!
//! This harness implements the Pi-style keybinding policy (bd-2vne.1) using the
//! ActionMapper from ftui-core. See `docs/spec/keybinding-policy.md` for details.

use std::cell::RefCell;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use ftui_core::event::{
    Event, KeyCode, KeyEvent, KeyEventKind, Modifiers, MouseEvent, MouseEventKind, PasteEvent,
};
use ftui_core::geometry::Rect;
use ftui_core::input_parser::InputParser;
use ftui_core::keybinding::{Action, ActionMapper, AppState};
use ftui_core::terminal_session::{SessionOptions, TerminalSession};
use ftui_extras::theme;
use ftui_harness::asciicast::{AsciicastRecorder, RecordConfig};
use ftui_harness::flicker_detection;
use ftui_layout::{Constraint, Flex, Grid, GridArea};
use ftui_render::cell::Cell;
use ftui_render::frame::{Frame, HitId, HitRegion, WidgetSignal};
#[cfg(feature = "telemetry")]
use ftui_runtime::TelemetryConfig;
use ftui_runtime::cancellation::CancellationToken;
use ftui_runtime::locale::{Locale, LocaleContext, detect_system_locale, set_locale};
use ftui_runtime::{
    Cmd, ConformalConfig, Every, EvidenceSinkConfig, Model, MouseCapturePolicy, Program,
    ProgramConfig, RenderTraceConfig, ScreenMode, StopSignal, Subscription, SubscriptionSender,
    TaskSpec,
};
use ftui_style::Style;
use ftui_text::WrapMode;
use ftui_widgets::block::Alignment;
use ftui_widgets::block::Block;
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::input::TextInput;
use ftui_widgets::inspector::{InspectorMode, InspectorOverlay, InspectorState, WidgetInfo};
use ftui_widgets::list::{List, ListState};
use ftui_widgets::log_viewer::{LogViewer, LogViewerState};
use ftui_widgets::paragraph::Paragraph;
use ftui_widgets::spinner::{DOTS, Spinner, SpinnerState};
use ftui_widgets::status_line::{StatusItem, StatusLine};
use ftui_widgets::table::{Row, Table, TableState};
use ftui_widgets::tree::{Tree, TreeNode};
use ftui_widgets::{Budgeted, StatefulWidget, Widget};

/// Application state for the agent harness.
struct AgentHarness {
    /// Log viewer for streaming output.
    log_viewer: LogViewer,
    /// State for log viewer scrolling.
    log_state: RefCell<LogViewerState>,
    /// Text input for user commands.
    input: TextInput,
    /// Spinner state for animation.
    spinner_state: SpinnerState,
    /// Current model name (simulated).
    model_name: String,
    /// Current tool being run (if any).
    current_tool: Option<String>,
    /// Command count for demo purposes.
    command_count: usize,
    /// Whether a simulated task is running.
    task_running: bool,
    /// Tick counter for simulated task progress.
    task_tick_count: u32,
    /// Auto-quit countdown in 100ms ticks, or presented frames for trace fixtures.
    auto_quit_ticks: Option<u32>,
    /// Which view layout to render.
    view_mode: HarnessView,
    /// Whether to log key events to the log viewer.
    log_keys: bool,
    /// Keybinding action mapper (handles Esc sequences, Ctrl+C priority, etc).
    action_mapper: ActionMapper,
    /// Whether the tree view overlay is visible.
    tree_view_open: bool,
    /// Enable stress mode for the UI inspector (large widget trees).
    inspector_stress: bool,
    /// Grid columns for inspector stress tree.
    #[allow(dead_code)]
    inspector_grid_cols: u16,
    /// Grid rows for inspector stress tree.
    #[allow(dead_code)]
    inspector_grid_rows: u16,
    /// Depth for nested inspector widgets in stress mode.
    #[allow(dead_code)]
    inspector_depth: u8,
    /// Optional locale override for the locale context view.
    locale_override: Option<Locale>,
    /// Countdown ticks before switching the base locale.
    locale_switch_ticks: Option<u32>,
    /// Target locale to switch to after the countdown.
    locale_switch_target: Option<Locale>,
    /// Whether effect-queue tasks have been enqueued.
    effect_queue_seeded: bool,
    /// Advance traced fixtures only after a successful presentation.
    trace_fixture_clock: Option<TraceFixtureClock>,
}

/// Messages for the agent harness.
#[derive(Debug)]
#[allow(dead_code)]
enum Msg {
    /// A key was pressed.
    Key(KeyEvent),
    /// Tick for spinner animation.
    SpinnerTick,
    /// Successful presentation recorded by the traced fixture.
    TraceFramePresented(u64),
    /// A log line was received.
    LogLine(String),
    /// Terminal resized.
    Resize { width: u16, height: u16 },
    /// Mouse event observed.
    Mouse(MouseEvent),
    /// Paste event observed.
    Paste(PasteEvent),
    /// Focus changed.
    Focus(bool),
    /// Simulated tool started.
    ToolStart(String),
    /// Simulated tool finished.
    ToolEnd,
    /// Quit the application.
    Quit,
    /// Ignored event.
    Noop,
}

impl From<Event> for Msg {
    fn from(event: Event) -> Self {
        match event {
            Event::Key(key) => Msg::Key(key),
            Event::Resize { width, height } => Msg::Resize { width, height },
            Event::Mouse(mouse) => Msg::Mouse(mouse),
            Event::Paste(paste) => Msg::Paste(paste),
            Event::Focus(focused) => Msg::Focus(focused),
            _ => Msg::Noop,
        }
    }
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum HarnessView {
    Default,
    LayoutFlexRow,
    LayoutFlexCol,
    LayoutGrid,
    LayoutNested,
    WidgetBlock,
    WidgetParagraph,
    WidgetTable,
    WidgetList,
    WidgetInput,
    WidgetInspector,
    WidgetBudget,
    TileSkip,
    SpanDiff,
    SelectorStorm,
    EffectQueue,
    LocaleContext,
}

// The trace writer records only successful presentations. Using those records
// prevents timer batching or budget retries from skipping fixture states.
#[derive(Clone)]
struct TraceFixtureClock {
    path: PathBuf,
    failure: Arc<Mutex<Option<String>>>,
}

impl TraceFixtureClock {
    fn from_config(view: HarnessView, trace: &RenderTraceConfig) -> io::Result<Option<Self>> {
        if !trace.enabled
            || !matches!(
                view,
                HarnessView::SpanDiff
                    | HarnessView::SelectorStorm
                    | HarnessView::TileSkip
                    | HarnessView::WidgetBudget
            )
        {
            return Ok(None);
        }
        if !trace.flush_on_write {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "traced fixtures require FTUI_HARNESS_RENDER_TRACE_FLUSH=1",
            ));
        }
        Ok(Some(Self {
            path: trace.output_path.clone(),
            failure: Arc::new(Mutex::new(None)),
        }))
    }

    fn fail(&self, error: impl ToString) {
        self.failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get_or_insert_with(|| error.to_string());
    }

    fn check(&self) -> io::Result<()> {
        match self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
        {
            Some(error) => Err(io::Error::other(error.clone())),
            None => Ok(()),
        }
    }

    fn follow(
        &self,
        send: impl FnMut(Msg) -> Result<(), mpsc::SendError<Msg>>,
        stop: &CancellationToken,
    ) -> io::Result<()> {
        let file = std::fs::File::open(&self.path)?;
        Self::follow_reader(&mut io::BufReader::new(file), send, stop)
    }

    fn follow_reader(
        reader: &mut impl BufRead,
        mut send: impl FnMut(Msg) -> Result<(), mpsc::SendError<Msg>>,
        stop: &CancellationToken,
    ) -> io::Result<()> {
        let mut records = TraceFixtureRecords::default();
        while !stop.is_cancelled() {
            if let Some(frame_idx) = records.read_next(reader)? {
                if send(Msg::TraceFramePresented(frame_idx)).is_err() {
                    return Ok(());
                }
            } else {
                stop.wait_timeout(Duration::from_millis(25));
            }
        }
        Ok(())
    }
}

impl Subscription<Msg> for TraceFixtureClock {
    fn id(&self) -> u64 {
        0x4654_5549_5452_4143 // "FTUITRAC"
    }

    fn run(&self, sender: SubscriptionSender<Msg>, stop: StopSignal) {
        if let Err(error) = self.follow(|message| sender.send(message), stop.cancellation_token()) {
            self.fail(format!(
                "trace fixture clock {}: {error}",
                self.path.display()
            ));
            let _ = sender.send(Msg::Quit);
        }
    }
}

#[derive(Default)]
struct TraceFixtureRecords {
    pending: Vec<u8>,
    saw_header: bool,
    finished: bool,
    next_frame: u64,
}

impl TraceFixtureRecords {
    fn read_next(&mut self, reader: &mut impl BufRead) -> io::Result<Option<u64>> {
        const MAX_LINE_BYTES: usize = 64 * 1024;
        loop {
            let limit = (MAX_LINE_BYTES + 1 - self.pending.len()) as u64;
            let read = (&mut *reader)
                .take(limit)
                .read_until(b'\n', &mut self.pending)?;
            if self.pending.len() > MAX_LINE_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "trace record exceeds 64 KiB",
                ));
            }
            if read == 0 {
                return Ok(None);
            }
            if !self.pending.ends_with(b"\n") {
                continue;
            }
            let value: serde_json::Value = serde_json::from_slice(&self.pending)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
            self.pending.clear();
            if self.finished {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "record after trace summary",
                ));
            }
            match value.get("event").and_then(serde_json::Value::as_str) {
                Some("trace_header") if !self.saw_header => {
                    if value
                        .get("schema_version")
                        .and_then(serde_json::Value::as_str)
                        != Some(ftui_runtime::RENDER_TRACE_SCHEMA_VERSION)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "unexpected trace schema",
                        ));
                    }
                    self.saw_header = true;
                }
                Some("frame") if self.saw_header => {
                    let frame_idx = value.get("frame_idx").and_then(serde_json::Value::as_u64);
                    if frame_idx != Some(self.next_frame) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!(
                                "expected trace frame {}, got {frame_idx:?}",
                                self.next_frame
                            ),
                        ));
                    }
                    let frame_idx = self.next_frame;
                    self.next_frame = self.next_frame.checked_add(1).ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "trace frame index overflow")
                    })?;
                    return Ok(Some(frame_idx));
                }
                Some("trace_summary") if self.saw_header => {
                    if value
                        .get("total_frames")
                        .and_then(serde_json::Value::as_u64)
                        != Some(self.next_frame)
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "trace summary frame count mismatch",
                        ));
                    }
                    self.finished = true;
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "unexpected trace record",
                    ));
                }
            }
        }
    }
}

struct BudgetCardSpec {
    widget_id: u64,
    title: &'static str,
    body: &'static str,
    essential: bool,
    priority: f32,
    staleness_ms: u64,
    cost_us: f32,
    focus_boost: f32,
    interaction_boost: f32,
}

struct BudgetCard {
    title: &'static str,
    body: &'static str,
    essential: bool,
}

impl Widget for BudgetCard {
    fn render(&self, area: Rect, frame: &mut Frame) {
        let block = Block::new()
            .title(self.title)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let inner = block.inner(area);
        block.render(area, frame);

        let paragraph = Paragraph::new(self.body)
            .alignment(Alignment::Center)
            .wrap(WrapMode::Word);
        paragraph.render(inner, frame);
    }

    fn is_essential(&self) -> bool {
        self.essential
    }
}

impl AgentHarness {
    fn new(view_mode: HarnessView, log_keys: bool) -> Self {
        let suppress_welcome = std::env::var("FTUI_HARNESS_SUPPRESS_WELCOME")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let mut log_viewer = LogViewer::new(10_000);
        if !suppress_welcome {
            log_viewer.push("Welcome to the Agent Harness Reference Application");
            log_viewer.push("---");
            log_viewer.push("This demonstrates FrankenTUI's inline mode with:");
            log_viewer.push("  - Streaming log output without flicker");
            log_viewer.push("  - Stable UI chrome (status bar, input line)");
            log_viewer.push("  - Elm/Bubbletea-style architecture");
            log_viewer.push("---");
            log_viewer.push("Type a command and press Enter. Use Ctrl+C to quit.");
            log_viewer.push("");
        }

        let markup_enabled = std::env::var("FTUI_HARNESS_LOG_MARKUP")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

        if let Ok(path) = std::env::var("FTUI_HARNESS_LOG_FILE")
            && let Ok(contents) = std::fs::read_to_string(path)
        {
            for line in contents.lines() {
                if markup_enabled {
                    match ftui_text::markup::parse_markup(line) {
                        Ok(text) => log_viewer.push(text),
                        Err(_) => log_viewer.push(line),
                    }
                } else {
                    log_viewer.push(line);
                }
            }
        }

        let extra_logs = std::env::var("FTUI_HARNESS_LOG_LINES")
            .ok()
            .and_then(|value| value.parse::<usize>().ok())
            .unwrap_or(0);

        for idx in 1..=extra_logs {
            log_viewer.push(format!("Log line {}", idx));
        }

        let auto_quit_ticks = std::env::var("FTUI_HARNESS_EXIT_AFTER_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .and_then(|ms| {
                if ms == 0 {
                    None
                } else {
                    Some(ms.div_ceil(100) as u32)
                }
            });

        let inspector_stress = std::env::var("FTUI_HARNESS_INSPECTOR_STRESS")
            .ok()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));
        let inspector_grid_cols = std::env::var("FTUI_HARNESS_INSPECTOR_GRID_COLS")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(12)
            .max(1);
        let inspector_grid_rows = std::env::var("FTUI_HARNESS_INSPECTOR_GRID_ROWS")
            .ok()
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(8)
            .max(1);
        let inspector_depth = std::env::var("FTUI_HARNESS_INSPECTOR_DEPTH")
            .ok()
            .and_then(|value| value.parse::<u8>().ok())
            .unwrap_or(3)
            .max(1);

        let locale_override =
            std::env::var("FTUI_HARNESS_LOCALE_OVERRIDE")
                .ok()
                .and_then(|value| {
                    let trimmed = value.trim();
                    if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_string())
                    }
                });

        let locale_switch_target = std::env::var("FTUI_HARNESS_LOCALE_SWITCH_TO")
            .ok()
            .and_then(|value| {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    None
                } else {
                    Some(trimmed.to_string())
                }
            });

        let locale_switch_ticks = std::env::var("FTUI_HARNESS_LOCALE_SWITCH_TICKS")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .or_else(|| {
                std::env::var("FTUI_HARNESS_LOCALE_SWITCH_MS")
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .and_then(|ms| {
                        if ms == 0 {
                            None
                        } else {
                            Some(ms.div_ceil(100) as u32)
                        }
                    })
            });

        Self {
            log_viewer,
            log_state: RefCell::new(LogViewerState::default()),
            input: TextInput::new()
                .with_placeholder("Enter command...")
                .with_style(Style::new())
                .with_focused(true),
            spinner_state: SpinnerState::default(),
            model_name: "claude-3.5".to_string(),
            current_tool: None,
            command_count: 0,
            task_running: false,
            task_tick_count: 0,
            auto_quit_ticks,
            view_mode,
            log_keys,
            action_mapper: ActionMapper::from_env(),
            tree_view_open: false,
            inspector_stress,
            inspector_grid_cols,
            inspector_grid_rows,
            inspector_depth,
            locale_override,
            locale_switch_ticks,
            locale_switch_target,
            effect_queue_seeded: false,
            trace_fixture_clock: None,
        }
    }

    /// Get the current application state for keybinding resolution.
    fn app_state(&self) -> AppState {
        AppState::new()
            .with_input(!self.input.value().is_empty())
            .with_task(self.task_running)
            .with_modal(false) // No modals in current harness
            .with_overlay(self.tree_view_open)
    }

    fn handle_key(&mut self, key: KeyEvent) -> Cmd<Msg> {
        if self.log_keys {
            let mods = format_modifiers(key.modifiers);
            self.log_viewer.push(format!(
                "Key: code={:?} kind={:?} mods={}",
                key.code, key.kind, mods
            ));
        }

        // Only handle Press events
        if key.kind != KeyEventKind::Press {
            return Cmd::None;
        }

        // Ctrl+T for theme cycling (harness-specific, not part of keybinding spec)
        if key.modifiers.contains(Modifiers::CTRL)
            && matches!(key.code, KeyCode::Char('t') | KeyCode::Char('T'))
        {
            let next = theme::cycle_theme();
            self.log_viewer.push(format!("Theme: {}", next.name()));
            return Cmd::None;
        }

        // Use the ActionMapper for keybinding resolution. A key that ends a
        // pending Esc yields the Esc's action first, then its own; none while
        // a lone Esc waits (the tick's timeout check resolves it) or for Noop.
        let state = self.app_state();
        let now = Instant::now();
        let commands = self
            .action_mapper
            .map(&key, &state, now)
            .into_iter()
            .map(|action| match action {
                Action::PassThrough => self.handle_raw_key(key),
                action => self.handle_action(action),
            })
            .collect();
        Cmd::sequence(commands)
    }

    /// Handle a resolved keybinding action.
    fn handle_action(&mut self, action: Action) -> Cmd<Msg> {
        match action {
            Action::ClearInput => {
                if !self.input.value().is_empty() {
                    self.input.clear();
                    self.log_viewer.push("(Input cleared)");
                }
                Cmd::None
            }
            Action::CancelTask => {
                if self.task_running {
                    self.task_running = false;
                    self.current_tool = None;
                    self.log_viewer.push("(Task cancelled)");
                }
                Cmd::None
            }
            Action::DismissModal => {
                // No modals in current harness; treat as no-op
                Cmd::None
            }
            Action::CloseOverlay => {
                if self.tree_view_open {
                    self.tree_view_open = false;
                    self.log_viewer.push("(Tree view closed)");
                }
                Cmd::None
            }
            Action::ToggleTreeView => {
                self.tree_view_open = !self.tree_view_open;
                let status = if self.tree_view_open {
                    "opened"
                } else {
                    "closed"
                };
                self.log_viewer.push(format!("(Tree view {})", status));
                Cmd::None
            }
            Action::Quit | Action::HardQuit => Cmd::Quit,
            Action::SoftQuit => {
                // Soft quit: cancel task if running, otherwise quit
                if self.task_running {
                    self.task_running = false;
                    self.current_tool = None;
                    self.log_viewer.push("(Task cancelled via Ctrl+D)");
                    Cmd::None
                } else {
                    Cmd::Quit
                }
            }
            Action::Bell => {
                // Emit terminal bell (BEL character)
                // The runtime should handle this, but we can log it
                self.log_viewer.push("(Bell)");
                Cmd::None
            }
            Action::PassThrough => {
                // PassThrough should be handled in handle_key, not here
                // This case exists for exhaustive matching
                Cmd::None
            }
        }
    }

    /// Handle raw key input for passthrough cases.
    fn handle_raw_key(&mut self, key: KeyEvent) -> Cmd<Msg> {
        match key.code {
            KeyCode::Enter => {
                let command = self.input.value().to_string();
                if !command.is_empty() {
                    self.command_count += 1;
                    self.log_viewer.push(format!("> {}", command));
                    self.input.clear();

                    // Simulate different commands
                    match command.as_str() {
                        "help" => {
                            self.log_viewer.push("Available commands:");
                            self.log_viewer.push("  help      - Show this help");
                            self.log_viewer.push("  search    - Simulate a search task");
                            self.log_viewer.push("  status    - Show current status");
                            self.log_viewer.push("  clear     - Clear the log");
                            self.log_viewer.push("  quit      - Exit the application");
                            self.log_viewer.push("  tree      - Toggle tree view");
                        }
                        "search" => {
                            self.task_running = true;
                            self.task_tick_count = 0;
                            self.current_tool = Some("grep".to_string());
                            self.log_viewer.push("Starting search...");
                            return Cmd::Batch(vec![
                                Cmd::Msg(Msg::LogLine("Searching for patterns...".to_string())),
                                Cmd::Tick(Duration::from_millis(500)),
                            ]);
                        }
                        "status" => {
                            self.log_viewer.push(format!(
                                "Model: {} | Commands: {} | Task: {} | Tree: {}",
                                self.model_name,
                                self.command_count,
                                if self.task_running { "Running" } else { "Idle" },
                                if self.tree_view_open {
                                    "Open"
                                } else {
                                    "Closed"
                                }
                            ));
                        }
                        "clear" => {
                            self.log_viewer.clear();
                            self.log_viewer.push("Log cleared.");
                        }
                        "tree" => {
                            self.tree_view_open = !self.tree_view_open;
                            let status = if self.tree_view_open {
                                "opened"
                            } else {
                                "closed"
                            };
                            self.log_viewer.push(format!("Tree view {}.", status));
                        }
                        "quit" => return Cmd::Quit,
                        _ => {
                            self.log_viewer.push(format!(
                                "Unknown command: '{}'. Type 'help' for available commands.",
                                command
                            ));
                        }
                    }
                }
            }
            KeyCode::PageUp => {
                let log_state = self.log_state.borrow();
                self.log_viewer.page_up(&log_state);
            }
            KeyCode::PageDown => {
                let log_state = self.log_state.borrow();
                self.log_viewer.page_down(&log_state);
            }
            _ => {
                // Forward to input widget
                self.input.handle_event(&Event::Key(key));
            }
        }
        Cmd::None
    }
}

fn format_modifiers(mods: Modifiers) -> String {
    if mods.is_empty() {
        return "none".to_string();
    }
    let mut parts = Vec::new();
    if mods.contains(Modifiers::SHIFT) {
        parts.push("shift");
    }
    if mods.contains(Modifiers::ALT) {
        parts.push("alt");
    }
    if mods.contains(Modifiers::CTRL) {
        parts.push("ctrl");
    }
    if mods.contains(Modifiers::SUPER) {
        parts.push("super");
    }
    parts.join("+")
}

fn parse_exit_after() -> Option<Duration> {
    std::env::var("FTUI_HARNESS_EXIT_AFTER_MS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .and_then(|ms| {
            if ms == 0 {
                None
            } else {
                Some(Duration::from_millis(ms))
            }
        })
}

fn run_input_trace(exit_after: Option<Duration>) -> io::Result<()> {
    let _session = TerminalSession::new(SessionOptions {
        kitty_keyboard: true,
        ..Default::default()
    })?;
    let mut parser = InputParser::new();
    let start = Instant::now();
    let mut stdout = io::stdout();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let poll_timeout = Duration::from_millis(50);

    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut buf = [0u8; 4096];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) => break,
                Ok(count) => {
                    if tx.send(buf[..count].to_vec()).is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
    });

    loop {
        if let Some(limit) = exit_after
            && start.elapsed() >= limit
        {
            break;
        }

        match rx.recv_timeout(poll_timeout) {
            Ok(bytes) => {
                for event in parser.parse(&bytes) {
                    match event {
                        Event::Key(key) => {
                            let mods = format_modifiers(key.modifiers);
                            writeln!(
                                stdout,
                                "Key: code={:?} kind={:?} mods={}",
                                key.code, key.kind, mods
                            )?;
                        }
                        Event::Paste(paste) => {
                            // Keep diagnostics bounded even when exercising the paste
                            // size limit. Character boundaries preserve valid UTF-8.
                            let prefix_end = paste
                                .text
                                .char_indices()
                                .nth(64)
                                .map_or(paste.text.len(), |(index, _)| index);
                            let suffix_start = paste
                                .text
                                .char_indices()
                                .rev()
                                .nth(63)
                                .map_or(0, |(index, _)| index);
                            writeln!(
                                stdout,
                                "Paste: bytes={} prefix={:?} suffix={:?}",
                                paste.text.len(),
                                &paste.text[..prefix_end],
                                &paste.text[suffix_start..]
                            )?;
                        }
                        _ => {}
                    }
                }
                stdout.flush()?;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    Ok(())
}

impl Model for AgentHarness {
    type Message = Msg;

    fn init(&mut self) -> Cmd<Self::Message> {
        if matches!(self.view_mode, HarnessView::EffectQueue) && !self.effect_queue_seeded {
            self.effect_queue_seeded = true;
            return self.seed_effect_queue_cmd();
        }
        Cmd::None
    }

    fn update(&mut self, msg: Self::Message) -> Cmd<Self::Message> {
        match msg {
            Msg::Key(key) => self.handle_key(key),
            Msg::TraceFramePresented(frame_idx) => {
                let Some(clock) = self.trace_fixture_clock.as_ref() else {
                    return Cmd::None;
                };
                if frame_idx != self.spinner_state.current_frame as u64 {
                    clock.fail(format!(
                        "trace frame {frame_idx} does not acknowledge fixture frame {}",
                        self.spinner_state.current_frame
                    ));
                    return Cmd::Quit;
                }
                self.update(Msg::SpinnerTick)
            }
            Msg::SpinnerTick => {
                self.spinner_state.tick();

                let mut fire_locale_switch = false;
                if let Some(ticks) = self.locale_switch_ticks.as_mut() {
                    if *ticks > 0 {
                        *ticks = ticks.saturating_sub(1);
                    }
                    if *ticks == 0 {
                        fire_locale_switch = true;
                    }
                }
                if fire_locale_switch {
                    if let Some(target) = self.locale_switch_target.clone() {
                        self.locale_override = None;
                        ftui_runtime::locale::set_direction(None);
                        set_locale(target.clone());
                        self.log_viewer.push(format!("Locale switch -> {}", target));
                    }
                    self.locale_switch_ticks = None;
                }

                // Check for pending Esc timeout (Esc Esc detection)
                let state = self.app_state();
                let now = Instant::now();
                if let Some(action) = self.action_mapper.check_timeout(&state, now) {
                    let cmd = self.handle_action(action);
                    if !matches!(cmd, Cmd::None) {
                        return cmd;
                    }
                }

                if let Some(ticks) = self.auto_quit_ticks.as_mut() {
                    if *ticks > 0 {
                        *ticks = ticks.saturating_sub(1);
                    }

                    if *ticks == 0 {
                        return Cmd::Quit;
                    }
                }

                // Simulate task progress
                if self.task_running {
                    self.task_tick_count += 1;
                    if self.task_tick_count >= 10 {
                        self.task_tick_count = 0;
                        self.task_running = false;
                        self.current_tool = None;
                        self.log_viewer.push("Search complete. Found 42 matches.");
                    }
                }
                Cmd::None
            }
            Msg::LogLine(line) => {
                self.log_viewer.push(line);
                Cmd::None
            }
            Msg::Resize { width, height } => {
                self.log_viewer
                    .push(format!("Resize: {}x{}", width, height));
                Cmd::None
            }
            Msg::Mouse(mouse) => {
                let kind = match mouse.kind {
                    MouseEventKind::Down(button) => format!("Down({button:?})"),
                    MouseEventKind::Up(button) => format!("Up({button:?})"),
                    MouseEventKind::Drag(button) => format!("Drag({button:?})"),
                    MouseEventKind::Moved => "Moved".to_string(),
                    MouseEventKind::ScrollUp => "ScrollUp".to_string(),
                    MouseEventKind::ScrollDown => "ScrollDown".to_string(),
                    MouseEventKind::ScrollLeft => "ScrollLeft".to_string(),
                    MouseEventKind::ScrollRight => "ScrollRight".to_string(),
                };
                let msg = if let Some((px, py)) = mouse.pixel {
                    format!(
                        "Mouse: {} @ {},{} pixel=({}, {})",
                        kind, mouse.x, mouse.y, px, py
                    )
                } else {
                    format!("Mouse: {} @ {},{}", kind, mouse.x, mouse.y)
                };
                self.log_viewer.push(msg);
                Cmd::None
            }
            Msg::Paste(paste) => {
                self.log_viewer.push(format!("Paste: {}", paste.text));
                Cmd::None
            }
            Msg::Focus(focused) => {
                self.log_viewer.push(if focused {
                    "Focus: gained"
                } else {
                    "Focus: lost"
                });
                Cmd::None
            }
            Msg::ToolStart(name) => {
                self.current_tool = Some(name);
                self.task_running = true;
                Cmd::None
            }
            Msg::ToolEnd => {
                self.current_tool = None;
                self.task_running = false;
                Cmd::None
            }
            Msg::Quit => Cmd::Quit,
            Msg::Noop => Cmd::None,
        }
    }

    fn view(&self, frame: &mut Frame) {
        self.apply_theme_base(frame);

        // If tree view is open, render it as an overlay
        if self.tree_view_open {
            self.view_tree_overlay(frame);
            return;
        }

        match self.view_mode {
            HarnessView::Default => self.view_default(frame),
            HarnessView::LayoutFlexRow => self.view_layout_flex_row(frame),
            HarnessView::LayoutFlexCol => self.view_layout_flex_col(frame),
            HarnessView::LayoutGrid => self.view_layout_grid(frame),
            HarnessView::LayoutNested => self.view_layout_nested(frame),
            HarnessView::WidgetBlock => self.view_widget_block(frame),
            HarnessView::WidgetParagraph => self.view_widget_paragraph(frame),
            HarnessView::WidgetTable => self.view_widget_table(frame),
            HarnessView::WidgetList => self.view_widget_list(frame),
            HarnessView::WidgetInput => self.view_widget_input(frame),
            HarnessView::WidgetInspector => self.view_widget_inspector(frame),
            HarnessView::WidgetBudget => self.view_widget_budget(frame),
            HarnessView::TileSkip => self.view_tile_skip(frame),
            HarnessView::SpanDiff => self.view_span_diff(frame),
            HarnessView::SelectorStorm => self.view_selector_storm(frame),
            HarnessView::EffectQueue => self.view_effect_queue(frame),
            HarnessView::LocaleContext => self.view_locale_context(frame),
        }
    }

    fn subscriptions(&self) -> Vec<Box<dyn Subscription<Self::Message>>> {
        if let Some(clock) = self.trace_fixture_clock.as_ref() {
            return vec![Box::new(clock.clone())];
        }
        // Tick every 100ms for spinner animation
        vec![Box::new(Every::new(Duration::from_millis(100), || {
            Msg::SpinnerTick
        }))]
    }
}

impl AgentHarness {
    fn apply_theme_base(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        frame.buffer.fill(
            area,
            Cell::default()
                .with_bg(theme::bg::DEEP.into())
                .with_fg(theme::fg::PRIMARY.into()),
        );
    }

    fn view_default(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());

        // Layout: Status bar (1), Log viewer (fill), Input (3)
        let chunks = Flex::vertical()
            .constraints([
                Constraint::Fixed(1), // Status bar
                Constraint::Min(3),   // Log viewer
                Constraint::Fixed(3), // Input with border
            ])
            .split(area);

        // --- Status Bar ---
        let tool_status = match &self.current_tool {
            Some(tool) => format!("Running: {}", tool),
            None => "Idle".to_string(),
        };

        let status = StatusLine::new()
            .style(
                Style::new()
                    .bg(theme::alpha::OVERLAY)
                    .fg(theme::fg::SECONDARY),
            )
            .separator("  ")
            .left(StatusItem::text(&self.model_name))
            .center(StatusItem::text(&tool_status))
            .right(StatusItem::text(theme::current_theme_name()))
            .right(StatusItem::key_hint("^T", "Theme"))
            .right(StatusItem::key_hint("^C", "Quit"));

        status.render(chunks[0], frame);

        // --- Log Viewer ---
        let log_block = Block::new()
            .title(" Log ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));

        let inner = log_block.inner(chunks[1]);
        log_block.render(chunks[1], frame);

        // Render log viewer (need mutable state)
        let mut log_state = self.log_state.borrow_mut();
        self.log_viewer.render(inner, frame, &mut log_state);

        // --- Input Line ---
        let input_block = Block::new()
            .title(" Command ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));

        let input_inner = input_block.inner(chunks[2]);
        input_block.render(chunks[2], frame);

        // Render input
        self.input.render(input_inner, frame);

        // Spinner in bottom-right corner if task running
        if self.task_running {
            let spinner_area = Rect::new(
                area.width.saturating_sub(3),
                area.height.saturating_sub(2),
                2,
                1,
            );
            let spinner = Spinner::new().frames(DOTS);
            let mut spinner_state = self.spinner_state.clone();
            StatefulWidget::render(&spinner, spinner_area, frame, &mut spinner_state);
        }
    }

    fn span_positions(frame_idx: u16, width: u16, height: u16) -> [(u16, u16); 4] {
        let w = width.max(1);
        let h = height.max(1);
        let band = w.saturating_sub(8).max(1);
        let base = frame_idx.wrapping_mul(3) % band;
        let x0 = base.saturating_add(2).min(w.saturating_sub(1));
        let x1 = x0.saturating_add(3).min(w.saturating_sub(1));
        let x2 = x0.saturating_add(5).min(w.saturating_sub(1));
        let row_a = (h / 3).min(h.saturating_sub(1));
        let row_b = (h.saturating_mul(2) / 3).min(h.saturating_sub(1));
        [(x0, row_a), (x1, row_a), (x0, row_b), (x2, row_b)]
    }

    fn tile_skip_spans(frame_idx: u16, width: u16, height: u16) -> Vec<(u16, u16, u16)> {
        let w = width.max(1) as usize;
        let h = height.max(1) as usize;
        let total_cells = w.saturating_mul(h);
        let target_cells = (total_cells.saturating_mul(2) / 100).max(1); // ~2% changes
        let span_len = (w / 10).max(1);
        let mut rows = (target_cells / span_len).max(1);
        rows = rows.min(h);
        let row_stride = (h / rows).max(1);
        let base_row = (frame_idx as usize).wrapping_mul(3) % h;
        let base_col = (frame_idx as usize).wrapping_mul(7) % w;

        let mut spans = Vec::with_capacity(rows);
        for i in 0..rows {
            let y = (base_row + i * row_stride) % h;
            let x0 = (base_col + i * 11) % w;
            let x1 = (x0 + span_len).min(w);
            let len = (x1.saturating_sub(x0)).max(1);
            spans.push((x0 as u16, y as u16, len as u16));
        }
        spans
    }

    fn view_tile_skip(&self, frame: &mut Frame) {
        self.apply_theme_base(frame);
        frame.buffer.clear_dirty();

        let width = frame.buffer.width();
        let height = frame.buffer.height();
        if width == 0 || height == 0 {
            return;
        }

        let frame_idx = self.spinner_state.current_frame as u16;
        let prev_idx = frame_idx.wrapping_sub(1);
        let prev_spans = Self::tile_skip_spans(prev_idx, width, height);
        let curr_spans = Self::tile_skip_spans(frame_idx, width, height);

        // The previous frame also painted a default-colored erase trail. Its
        // return to the theme base changes cells outside the two spans below.
        let base = *frame.buffer.get_unchecked(0, 0);
        for (x, y, len) in Self::tile_skip_spans(prev_idx.wrapping_sub(1), width, height) {
            for dx in 0..len {
                frame.buffer.set_raw(x.saturating_add(dx), y, base);
            }
        }

        for (x, y, len) in prev_spans {
            for dx in 0..len {
                frame
                    .buffer
                    .set_raw(x.saturating_add(dx), y, Cell::default());
            }
        }

        for (x, y, len) in curr_spans {
            for dx in 0..len {
                frame
                    .buffer
                    .set_raw(x.saturating_add(dx), y, Cell::from_char('X'));
            }
        }
    }

    fn view_span_diff(&self, frame: &mut Frame) {
        self.apply_theme_base(frame);
        frame.buffer.clear_dirty();

        let width = frame.buffer.width();
        let height = frame.buffer.height();
        if width == 0 || height == 0 {
            return;
        }

        let frame_idx = self.spinner_state.current_frame as u16;
        let prev_idx = frame_idx.wrapping_sub(1);
        let prev_positions = Self::span_positions(prev_idx, width, height);
        let curr_positions = Self::span_positions(frame_idx, width, height);

        // The previous frame also painted a default-colored erase trail. Its
        // return to the theme base changes cells outside the two sets below.
        let base = *frame.buffer.get_unchecked(0, 0);
        for (x, y) in Self::span_positions(prev_idx.wrapping_sub(1), width, height) {
            frame.buffer.set_raw(x, y, base);
        }

        for (x, y) in prev_positions {
            frame.buffer.set_raw(x, y, Cell::default());
        }

        for (x, y) in curr_positions {
            frame.buffer.set_raw(x, y, Cell::from_char('X'));
        }
    }

    fn view_selector_storm(&self, frame: &mut Frame) {
        self.apply_theme_base(frame);
        frame.buffer.clear_dirty();

        let width = frame.buffer.width();
        let height = frame.buffer.height();
        if width == 0 || height == 0 {
            return;
        }

        let frame_idx = self.spinner_state.current_frame as u16;
        let phase_len = 6_u16;

        // Dirty hints must cover erased cells as well as newly drawn ones.
        // Re-mark the previous phase's footprint with the unchanged theme base
        // before painting this phase. This keeps sparse frames sparse while
        // covering the border and interior erasures at phase transitions.
        let base = *frame.buffer.get_unchecked(0, 0);
        for (phase_frame, erase) in [(frame_idx.wrapping_sub(1), true), (frame_idx, false)] {
            let phase = (phase_frame / phase_len) % 2;
            if phase == 0 {
                let cell = if erase { base } else { Cell::from_char('x') };
                let span_len = (width / 10).clamp(2, 12);
                let rows = [0, height / 2, height.saturating_sub(1)];
                for (i, row) in rows.iter().enumerate() {
                    let offset = phase_frame.wrapping_add((i as u16).saturating_mul(7));
                    let start = offset % width;
                    for dx in 0..span_len {
                        let x = start.saturating_add(dx);
                        if x >= width {
                            break;
                        }
                        frame.buffer.set_raw(x, *row, cell);
                    }
                }
            } else {
                let fill_char = if phase_frame.is_multiple_of(2) {
                    '#'
                } else {
                    '@'
                };
                let cell = if erase {
                    base
                } else {
                    Cell::from_char(fill_char)
                };
                if width <= 1 || height <= 1 {
                    frame.buffer.set_raw(0, 0, cell);
                    continue;
                }
                let x_end = width.saturating_sub(1);
                let y_end = height.saturating_sub(1);
                for y in 1..y_end {
                    for x in 1..x_end {
                        frame.buffer.set_raw(x, y, cell);
                    }
                }
            }
        }
    }

    fn seed_effect_queue_cmd(&self) -> Cmd<Msg> {
        let jobs = [
            ("high_weight_short", 5.0_f64, 20.0_f64),
            ("mid_weight_mid", 2.0_f64, 50.0_f64),
            ("low_weight_long", 1.0_f64, 120.0_f64),
            ("high_weight_long", 4.0_f64, 200.0_f64),
        ];

        let mut cmds = Vec::new();
        for (name, weight, estimate_ms) in jobs {
            let spec = TaskSpec::new(weight, estimate_ms).with_name(name);
            let label = format!("EffectQueue done: {name}");
            cmds.push(Cmd::task_with_spec(spec, move || Msg::LogLine(label)));
        }

        Cmd::Batch(cmds)
    }

    fn view_effect_queue(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let text = [
            "Effect Queue Scheduling",
            "Enqueued tasks: high/medium/low weights",
            "Check evidence JSONL for effect_queue_select ordering",
        ]
        .join("\n");
        Paragraph::new(text).render(area, frame);
    }

    fn render_label_block(&self, frame: &mut Frame, area: Rect, title: &str, body: &str) {
        let block = Block::new()
            .title(title)
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let inner = block.inner(area);
        block.render(area, frame);

        let paragraph = Paragraph::new(body)
            .alignment(Alignment::Center)
            .wrap(WrapMode::Word);
        paragraph.render(inner, frame);
    }

    fn view_layout_flex_row(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let chunks = Flex::horizontal()
            .constraints([
                Constraint::Percentage(30.0),
                Constraint::Percentage(40.0),
                Constraint::Percentage(30.0),
            ])
            .split(area);

        self.render_label_block(frame, chunks[0], " Left ", "LEFT");
        self.render_label_block(frame, chunks[1], " Center ", "CENTER");
        self.render_label_block(frame, chunks[2], " Right ", "RIGHT");
    }

    fn view_layout_flex_col(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let chunks = Flex::vertical()
            .constraints([
                Constraint::Fixed(3),
                Constraint::Min(3),
                Constraint::Fixed(3),
            ])
            .split(area);

        self.render_label_block(frame, chunks[0], " Top ", "TOP");
        self.render_label_block(frame, chunks[1], " Middle ", "MIDDLE");
        self.render_label_block(frame, chunks[2], " Bottom ", "BOTTOM");
    }

    fn view_layout_grid(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let grid = Grid::new()
            .rows([
                Constraint::Fixed(3),
                Constraint::Min(4),
                Constraint::Fixed(3),
            ])
            .columns([Constraint::Percentage(30.0), Constraint::Min(10)])
            .row_gap(0)
            .col_gap(1)
            .area("header", GridArea::span(0, 0, 1, 2))
            .area("sidebar", GridArea::cell(1, 0))
            .area("content", GridArea::cell(1, 1))
            .area("footer", GridArea::span(2, 0, 1, 2));

        let layout = grid.split(area);
        if let Some(area) = layout.area("header") {
            self.render_label_block(frame, area, " Header ", "HEADER");
        }
        if let Some(area) = layout.area("sidebar") {
            self.render_label_block(frame, area, " Sidebar ", "SIDEBAR");
        }
        if let Some(area) = layout.area("content") {
            self.render_label_block(frame, area, " Content ", "CONTENT");
        }
        if let Some(area) = layout.area("footer") {
            self.render_label_block(frame, area, " Footer ", "FOOTER");
        }
    }

    fn view_layout_nested(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let outer = Flex::vertical()
            .constraints([Constraint::Percentage(60.0), Constraint::Percentage(40.0)])
            .split(area);

        let top = Flex::horizontal()
            .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
            .split(outer[0]);

        self.render_label_block(frame, top[0], " A ", "LEFT");
        self.render_label_block(frame, top[1], " B ", "RIGHT");
        self.render_label_block(frame, outer[1], " Bottom ", "BOTTOM");
    }

    fn view_widget_block(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        self.render_label_block(frame, area, " Block ", "BLOCK");
    }

    fn view_widget_paragraph(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let block = Block::new()
            .title(" Paragraph ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let inner = block.inner(area);
        block.render(area, frame);

        let paragraph =
            Paragraph::new("This paragraph wraps long text across multiple lines for testing.")
                .wrap(WrapMode::Word)
                .alignment(Alignment::Left);
        paragraph.render(inner, frame);
    }

    fn view_widget_table(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let rows = vec![
            Row::new(["Alpha", "1"]),
            Row::new(["Beta", "2"]),
            Row::new(["Gamma", "3"]),
        ];
        let header = Row::new(["Name", "Value"]).style(
            Style::new()
                .bg(theme::alpha::OVERLAY)
                .fg(theme::fg::PRIMARY)
                .bold(),
        );
        let table = Table::new(
            rows,
            [Constraint::Percentage(70.0), Constraint::Percentage(30.0)],
        )
        .header(header)
        .block(
            Block::new()
                .title(" Table ")
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .style(Style::new().bg(theme::alpha::SURFACE))
                .border_style(Style::new().fg(theme::fg::MUTED)),
        )
        .highlight_style(
            Style::new()
                .fg(theme::bg::DEEP)
                .bg(theme::accent::PRIMARY)
                .bold(),
        );

        let mut state = TableState::default();
        state.select(Some(1));
        StatefulWidget::render(&table, area, frame, &mut state);
    }

    fn view_widget_list(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let items = vec!["Item one", "Item two", "Item three", "Item four"];
        let list = List::new(items)
            .block(
                Block::new()
                    .title(" List ")
                    .borders(Borders::ALL)
                    .border_type(BorderType::Rounded)
                    .style(Style::new().bg(theme::alpha::SURFACE))
                    .border_style(Style::new().fg(theme::fg::MUTED)),
            )
            .highlight_style(
                Style::new()
                    .fg(theme::bg::DEEP)
                    .bg(theme::accent::PRIMARY)
                    .bold(),
            )
            .highlight_symbol("> ");

        let mut state = ListState::default();
        state.select(Some(2));
        StatefulWidget::render(&list, area, frame, &mut state);
    }

    fn view_widget_budget(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let rows = Flex::vertical()
            .constraints([
                Constraint::Percentage(33.4),
                Constraint::Percentage(33.3),
                Constraint::Percentage(33.3),
            ])
            .split(area);

        let specs = [
            BudgetCardSpec {
                widget_id: 1,
                title: " Essential ",
                body: "Core status",
                essential: true,
                priority: 1.0,
                staleness_ms: 0,
                cost_us: 1_500.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
            BudgetCardSpec {
                widget_id: 2,
                title: " Search ",
                body: "Hot path",
                essential: false,
                priority: 1.2,
                staleness_ms: 200,
                cost_us: 2_000.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
            BudgetCardSpec {
                widget_id: 3,
                title: " Starved ",
                body: "Needs refresh",
                essential: false,
                priority: 0.5,
                staleness_ms: 4_000,
                cost_us: 1_200.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
            BudgetCardSpec {
                widget_id: 4,
                title: " Charts ",
                body: "Analytics",
                essential: false,
                priority: 0.9,
                staleness_ms: 600,
                cost_us: 2_500.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
            BudgetCardSpec {
                widget_id: 5,
                title: " Logs ",
                body: "Low pri",
                essential: false,
                priority: 0.2,
                staleness_ms: 500,
                cost_us: 500.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
            BudgetCardSpec {
                widget_id: 6,
                title: " Preview ",
                body: "Inline view",
                essential: false,
                priority: 0.7,
                staleness_ms: 900,
                cost_us: 1_800.0,
                focus_boost: 0.0,
                interaction_boost: 0.0,
            },
        ];

        let mut idx = 0usize;
        for row in rows {
            let cols = Flex::horizontal()
                .constraints([Constraint::Percentage(50.0), Constraint::Percentage(50.0)])
                .split(row);
            for col in cols {
                if let Some(spec) = specs.get(idx) {
                    let card = BudgetCard {
                        title: spec.title,
                        body: spec.body,
                        essential: spec.essential,
                    };
                    let mut signal = WidgetSignal::new(spec.widget_id);
                    signal.priority = spec.priority;
                    signal.staleness_ms = spec.staleness_ms;
                    signal.cost_estimate_us = spec.cost_us;
                    // Synthetic fixtures have no measured cost history; use the estimate.
                    signal.recent_cost_us = 0.0;
                    signal.focus_boost = spec.focus_boost;
                    signal.interaction_boost = spec.interaction_boost;

                    Budgeted::new(spec.widget_id, card)
                        .with_signal(signal)
                        .render(col, frame);
                }
                idx = idx.saturating_add(1);
            }
        }
    }

    fn view_widget_input(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let block = Block::new()
            .title(" Input ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let inner = block.inner(area);
        block.render(area, frame);
        self.input.render(inner, frame);
    }

    fn view_widget_inspector(&self, frame: &mut Frame) {
        frame.enable_hit_testing();

        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let chunks = Flex::horizontal()
            .constraints([Constraint::Percentage(55.0), Constraint::Percentage(45.0)])
            .split(area);

        let left_block = Block::new()
            .title(" Logs ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let left_inner = left_block.inner(chunks[0]);
        left_block.render(chunks[0], frame);

        let log_text = Paragraph::new("Search results\n- hit: button\n- hit: list\n- hit: panel")
            .wrap(WrapMode::Word);
        log_text.render(left_inner, frame);

        let right_block = Block::new()
            .title(" Actions ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let right_inner = right_block.inner(chunks[1]);
        right_block.render(chunks[1], frame);

        let details = Paragraph::new("Hover + selection\nshould show in\nInspector panel.")
            .alignment(Alignment::Left)
            .wrap(WrapMode::Word);
        details.render(right_inner, frame);

        let button_hit = Rect::new(
            right_inner.x + 2,
            right_inner.y + 1,
            right_inner.width.saturating_sub(4),
            3,
        );
        frame.register_hit(button_hit, HitId::new(2), HitRegion::Button, 7);
        frame.register_hit(left_inner, HitId::new(1), HitRegion::Content, 0);

        let mut inspector = InspectorState::new();
        inspector.mode = InspectorMode::Full;
        inspector.show_detail_panel = true;
        if self.inspector_stress {
            self.populate_inspector_stress(area, frame, &mut inspector);
        } else {
            inspector.selected = Some(HitId::new(1));
            inspector.hover_pos = Some((button_hit.x + 1, button_hit.y + 1));

            let mut root = WidgetInfo::new("Harness", area).with_depth(0);
            let mut left_info = WidgetInfo::new("LogPanel", chunks[0])
                .with_depth(1)
                .with_hit_id(HitId::new(1));
            left_info.add_child(WidgetInfo::new("LogText", left_inner).with_depth(2));
            let mut right_info = WidgetInfo::new("ActionPanel", chunks[1])
                .with_depth(1)
                .with_hit_id(HitId::new(2));
            right_info.add_child(WidgetInfo::new("PrimaryButton", button_hit).with_depth(2));
            root.add_child(left_info);
            root.add_child(right_info);
            inspector.register_widget(root);
        }

        InspectorOverlay::new(&inspector).render(area, frame);
    }

    fn view_locale_context(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());
        let block = Block::new()
            .title(" Locale Context ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let inner = block.inner(area);
        block.render(area, frame);

        let ctx = LocaleContext::global();
        let base_locale = ctx.base_locale();
        let version = ctx.version();
        let system_locale = detect_system_locale();
        let override_label = self.locale_override.as_deref().unwrap_or("none");
        let switch_target = self.locale_switch_target.as_deref().unwrap_or("none");
        let switch_ticks = self
            .locale_switch_ticks
            .map(|ticks| ticks.to_string())
            .unwrap_or_else(|| "none".to_string());

        let _override_guard = self
            .locale_override
            .as_ref()
            .map(|override_locale| ctx.push_override(override_locale.clone()));
        frame.text_direction = ctx.direction().into();
        let current_locale = ctx.current_locale();

        let dir = match ctx.direction() {
            ftui_runtime::locale::TextDirection::Ltr => "LTR",
            ftui_runtime::locale::TextDirection::Rtl => "RTL",
        };

        let info_text = format!(
            "Base locale: {base}\nCurrent locale: {current}\nDirection: {dir}\nOverride: {override_label}\nSystem locale: {system}\nLocale version: {version}\nSwitch target: {switch_target}\nSwitch countdown: {switch_ticks}",
            base = base_locale,
            current = current_locale,
            dir = dir,
            override_label = override_label,
            system = system_locale,
            version = version,
            switch_target = switch_target,
            switch_ticks = switch_ticks,
        );

        let info = Paragraph::new(info_text)
            .wrap(WrapMode::Word)
            .alignment(Alignment::Left);
        info.render(inner, frame);
    }

    fn populate_inspector_stress(
        &self,
        area: Rect,
        frame: &mut Frame,
        inspector: &mut InspectorState,
    ) {
        let cols = self.inspector_grid_cols.max(1);
        let rows = self.inspector_grid_rows.max(1);
        let cell_width = (area.width / cols).max(1);
        let cell_height = (area.height / rows).max(1);

        let mut root = WidgetInfo::new("HarnessStress", area).with_depth(0);
        let mut id_counter: u32 = 1;
        let mut selected_set = false;

        for row in 0..rows {
            let y = area.y.saturating_add(row.saturating_mul(cell_height));
            if y >= area.bottom() {
                break;
            }
            let height = area.bottom().saturating_sub(y).min(cell_height);
            if height == 0 {
                continue;
            }

            for col in 0..cols {
                let x = area.x.saturating_add(col.saturating_mul(cell_width));
                if x >= area.right() {
                    break;
                }
                let width = area.right().saturating_sub(x).min(cell_width);
                if width == 0 {
                    continue;
                }

                let rect = Rect::new(x, y, width, height);
                let mut widget = self.build_inspector_chain(
                    format!("Cell {col},{row}"),
                    rect,
                    1,
                    self.inspector_depth,
                );
                widget.hit_id = Some(HitId::new(id_counter));

                frame.register_hit(
                    rect,
                    HitId::new(id_counter),
                    HitRegion::Content,
                    u64::from(id_counter),
                );

                if !selected_set {
                    inspector.selected = Some(HitId::new(id_counter));
                    inspector.hover_pos = Some((
                        rect.x.saturating_add(rect.width / 2),
                        rect.y.saturating_add(rect.height / 2),
                    ));
                    selected_set = true;
                }

                root.add_child(widget);
                id_counter = id_counter.saturating_add(1);
            }
        }

        inspector.register_widget(root);
    }

    fn build_inspector_chain(
        &self,
        name: String,
        area: Rect,
        depth: u8,
        max_depth: u8,
    ) -> WidgetInfo {
        let mut widget = WidgetInfo::new(name, area).with_depth(depth);

        if depth < max_depth {
            let next_depth = depth.saturating_add(1);
            let child_area = Rect::new(
                area.x.saturating_add(1),
                area.y.saturating_add(1),
                area.width.saturating_sub(2),
                area.height.saturating_sub(2),
            );
            if !child_area.is_empty() {
                let child = self.build_inspector_chain(
                    format!("Depth {}", next_depth),
                    child_area,
                    next_depth,
                    max_depth,
                );
                widget.add_child(child);
            }
        }

        widget
    }

    /// Render the tree view overlay (toggled via Esc Esc).
    fn view_tree_overlay(&self, frame: &mut Frame) {
        let area = Rect::from_size(frame.buffer.width(), frame.buffer.height());

        // Layout: Tree view (70%), Info panel (30%)
        let chunks = Flex::horizontal()
            .constraints([Constraint::Percentage(70.0), Constraint::Percentage(30.0)])
            .split(area);

        // Create a demo tree representing the harness state
        // TreeNode is expanded by default, so no need to call with_expanded(true)
        let tree_root = TreeNode::new("Harness State")
            .child(
                TreeNode::new("Model")
                    .child(TreeNode::new(format!("name: {}", self.model_name)))
                    .child(TreeNode::new(format!("commands: {}", self.command_count))),
            )
            .child(
                TreeNode::new("Task")
                    .child(TreeNode::new(format!("running: {}", self.task_running)))
                    .child(TreeNode::new(format!(
                        "tool: {}",
                        self.current_tool.as_deref().unwrap_or("none")
                    ))),
            )
            .child(
                TreeNode::new("View")
                    .child(TreeNode::new(format!("mode: {:?}", self.view_mode)))
                    .child(TreeNode::new("tree_open: true")),
            )
            .child(
                TreeNode::new("Input")
                    .child(TreeNode::new(format!("value: \"{}\"", self.input.value())))
                    .child(TreeNode::new(format!("cursor: {}", self.input.cursor()))),
            );

        // Render block first, then tree inside it
        let tree_block = Block::new()
            .title(" Tree View (Esc Esc to close) ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::accent::SECONDARY));
        let tree_inner = tree_block.inner(chunks[0]);
        tree_block.render(chunks[0], frame);

        let tree = Tree::new(tree_root);
        tree.render(tree_inner, frame);

        // Info panel
        let info_text = format!(
            "Tree View Overlay\n\n\
             Press Esc Esc to toggle\n\n\
             This shows the harness state:\n\
             - Model configuration\n\
             - Task status\n\
             - View mode\n\
             - Input state\n\n\
             Log lines: {}",
            self.log_viewer.line_count()
        );

        let info_block = Block::new()
            .title(" Info ")
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .style(Style::new().bg(theme::alpha::SURFACE))
            .border_style(Style::new().fg(theme::fg::MUTED));
        let info_inner = info_block.inner(chunks[1]);
        info_block.render(chunks[1], frame);

        let info_paragraph = Paragraph::new(info_text)
            .wrap(WrapMode::Word)
            .alignment(Alignment::Left);
        info_paragraph.render(info_inner, frame);
    }
}

fn env_flag(name: &str) -> Option<bool> {
    let value = std::env::var(name).ok()?;
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    let enabled = matches!(
        trimmed,
        "1" | "true" | "TRUE" | "True" | "yes" | "YES" | "on" | "ON"
    );
    Some(enabled)
}

fn env_u64(name: &str) -> Option<u64> {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
}

fn env_string(name: &str) -> Option<String> {
    std::env::var(name).ok().and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    })
}

fn default_minimized_trace_path(trace_path: &Path) -> PathBuf {
    trace_path.with_extension("min.jsonl")
}

fn default_minimize_report_path(trace_path: &Path) -> PathBuf {
    trace_path.with_extension("min.report.json")
}

fn default_minimize_ledger_path(trace_path: &Path) -> PathBuf {
    trace_path.with_extension("min.report.jsonl")
}

/// Deterministic, externally handshaken PTY scenario for the public log APIs.
/// The environment selects this harness scenario only; it cannot change the
/// library's default sanitization policy.
fn run_log_injection(mode: &str) -> io::Result<()> {
    use ftui_core::terminal_capabilities::TerminalCapabilities;
    use ftui_render::buffer::Buffer;
    use ftui_runtime::{TerminalPresenter, TerminalWriter, UiAnchor};

    let command_mode = mode.starts_with("cmd-");
    let mode = mode.strip_prefix("cmd-").unwrap_or(mode);
    if !matches!(mode, "strip" | "sgr" | "raw" | "control") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "unknown log mode",
        ));
    }
    let scroll = match std::env::var("FTUI_HARNESS_LOG_STRATEGY").as_deref() {
        Ok("scroll") => true,
        Ok("overlay") => false,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown log strategy",
            ));
        }
    };
    let anchor = match std::env::var("FTUI_HARNESS_LOG_ANCHOR").as_deref() {
        Ok("top") => UiAnchor::Top,
        Ok("bottom") => UiAnchor::Bottom,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown log anchor",
            ));
        }
    };

    // The parent observes cooked attributes before allowing raw-mode entry.
    println!("LOG_BASELINE");
    io::stdout().flush()?;
    let mut ack = String::new();
    io::stdin().read_line(&mut ack)?;
    if ack != "go\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing start acknowledgement",
        ));
    }
    {
        let session = TerminalSession::new(SessionOptions {
            alternate_screen: false,
            mouse_capture: false,
            bracketed_paste: false,
            focus_events: false,
            kitty_keyboard: false,
            intercept_signals: false,
            pixel_mouse: false,
        })?;
        let (width, height) = session.size()?;
        let mut caps = TerminalCapabilities::basic();
        caps.scroll_region = scroll;
        let mut writer = TerminalWriter::new(
            io::stdout(),
            ScreenMode::Inline { ui_height: 3 },
            anchor,
            caps,
        );
        let payload: String = ftui_harness::ADVERSARIAL_PAYLOADS
            .iter()
            .map(|&(input, expected)| if mode == "control" { expected } else { input })
            .collect();
        if command_mode {
            struct LogCommandModel {
                command: Option<Cmd<Event>>,
            }
            impl Model for LogCommandModel {
                type Message = Event;

                fn update(&mut self, event: Event) -> Cmd<Event> {
                    if !matches!(event, Event::Key(key) if key.is_char('g')) {
                        return Cmd::none();
                    }
                    Cmd::sequence(vec![
                        self.command.take().unwrap_or_default(),
                        Cmd::quit(),
                        Cmd::log("COMMAND_AFTER_QUIT_MUST_NOT_APPEAR"),
                    ])
                }

                fn view(&self, frame: &mut Frame) {
                    // The parent acknowledges this real Program render before
                    // sending the key that causes update() to return the log.
                    for (x, ch) in (0u16..).zip("CHROME LOG_ACTIVE".chars()) {
                        frame.buffer.set(x, 0, Cell::from_char(ch));
                    }
                }
            }
            let command = match mode {
                "strip" | "control" => Cmd::log(payload),
                "sgr" => Cmd::log_sgr_only(payload),
                "raw" => Cmd::log_raw(payload),
                _ => unreachable!("mode validated above"),
            };
            let features = ftui_runtime::BackendFeatures::default();
            let events = ftui_runtime::CrosstermEventSource::new(session, features);
            let config = ProgramConfig {
                screen_mode: ScreenMode::Inline { ui_height: 3 },
                ui_anchor: anchor,
                ..ProgramConfig::default()
            }
            .with_signal_interception(false);
            Program::with_event_source(
                LogCommandModel {
                    command: Some(command),
                },
                events,
                features,
                TerminalPresenter::new(writer),
                config,
            )?
            .run()?;
        } else {
            writer.set_size(width, height);
            let mut frame = Buffer::new(width, 3);
            for (x, ch) in (0u16..).zip("CHROME".chars()) {
                frame.set(x, 0, Cell::from_char(ch));
            }
            writer.present_ui(&frame, None, false)?;
            if writer.scroll_region_active() != scroll {
                return Err(io::Error::other("requested inline strategy is not active"));
            }
            writer.write_log("LOG_ACTIVE")?;
            // Overlay log lines are batched until a present or flush; the
            // parent waits for this marker before acknowledging.
            writer.flush()?;
            let mut ack = [0];
            io::stdin().read_exact(&mut ack)?;
            if ack != *b"g" {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "missing raw acknowledgement",
                ));
            }
            match mode {
                "strip" | "control" => writer.write_log(&payload)?,
                "sgr" => writer.write_log_sgr_only(&payload)?,
                "raw" => writer.write_log_raw(&payload)?,
                _ => unreachable!("mode validated above"),
            }
            writer.flush()?;
        }
        // Writer drops before the session and restores its scroll region.
    }
    println!("LOG_RESTORED");
    io::stdout().flush()?;
    // Keep the slave alive while the parent reads back the restored attributes.
    let mut ack = String::new();
    io::stdin().read_line(&mut ack)?;
    if ack != "done\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing finish acknowledgement",
        ));
    }
    Ok(())
}

/// Run generated writer operations inside the real terminal lifecycle owner.
fn run_writer_session(mode: &str) -> io::Result<()> {
    use ftui_core::terminal_capabilities::{TerminalCapabilities, TerminalProfile};
    use ftui_harness::proptest_support::WriterOperation;
    use ftui_render::{
        buffer::Buffer,
        cell::{CellAttrs, StyleFlags},
    };
    use ftui_runtime::{TerminalWriter, UiAnchor};

    let screen_mode = match mode {
        "alt" => ScreenMode::AltScreen,
        "inline" => ScreenMode::InlineAuto {
            min_height: 1,
            max_height: 10,
        },
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown session mode",
            ));
        }
    };
    let profile = match std::env::var("FTUI_HARNESS_WRITER_PROFILE").as_deref() {
        Ok("kitty") => TerminalProfile::Kitty,
        Ok("xterm") => TerminalProfile::Xterm256Color,
        Ok("tmux") => TerminalProfile::Tmux,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown session profile",
            ));
        }
    };
    let anchor = match std::env::var("FTUI_HARNESS_WRITER_ANCHOR").as_deref() {
        Ok("top") => UiAnchor::Top,
        Ok("bottom") => UiAnchor::Bottom,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "unknown session anchor",
            ));
        }
    };
    println!("SESSION_BASELINE");
    io::stdout().flush()?;
    let mut ack = String::new();
    io::stdin().read_line(&mut ack)?;
    if ack != "go\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing start acknowledgement",
        ));
    }
    {
        let session = TerminalSession::new(SessionOptions {
            alternate_screen: mode == "alt",
            mouse_capture: false,
            bracketed_paste: false,
            focus_events: false,
            kitty_keyboard: false,
            intercept_signals: false,
            pixel_mouse: false,
        })?;
        // OSC markers cannot be forged by the sanitized logs or ASCII frames.
        io::stdout().write_all(b"\x1b]777;SESSION_ACTIVE\x07")?;
        io::stdout().flush()?;
        let mut request = String::new();
        io::stdin()
            .lock()
            .take(256 * 1024)
            .read_line(&mut request)?;
        if !request.ends_with('\n') {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "missing or oversized operation request",
            ));
        }
        let operations: Vec<WriterOperation> = serde_json::from_str(&request)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        if operations.is_empty()
            || operations.len() > 200
            || operations
                .iter()
                .any(|(kind, cols, rows, height, fragment, bytes, cells)| {
                    *kind > 4
                        || !(20..=200).contains(cols)
                        || !(5..=60).contains(rows)
                        || !(1..=10).contains(height)
                        || *fragment >= ftui_harness::ADVERSARIAL_PAYLOADS.len()
                        || bytes.len() > 32
                        || cells.len() > 32
                        || cells.iter().any(|(x, y, ch, _)| {
                            *x >= 200 || *y >= 10 || !(0x20..=0x7e).contains(ch)
                        })
                })
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "operation outside generator bounds",
            ));
        }
        let (mut width, mut rows) = session.size()?;
        let mut writer = TerminalWriter::new(
            io::stdout(),
            screen_mode,
            anchor,
            TerminalCapabilities::from_profile(profile),
        );
        writer.set_size(width, rows);
        for (kind, cols, new_rows, height, fragment, bytes, cells) in operations {
            match kind {
                0 => {
                    let mut frame = Buffer::new(width, writer.ui_height().min(10));
                    for (x, y, ch, bold) in cells {
                        let flags = if bold {
                            StyleFlags::BOLD
                        } else {
                            StyleFlags::empty()
                        };
                        frame.set(
                            x % width,
                            y % frame.height(),
                            Cell::from_char(char::from(ch)).with_attrs(CellAttrs::new(flags, 0)),
                        );
                    }
                    writer.present_ui(&frame, None, false)?;
                }
                1 => {
                    width = cols;
                    rows = new_rows;
                    // This changes writer geometry; the parent test does not
                    // claim to emulate physical terminal resize/reflow.
                    writer.set_size(width, rows);
                }
                2 | 3 => {
                    let text = format!(
                        "{}{}\n",
                        ftui_harness::ADVERSARIAL_PAYLOADS[fragment].0,
                        String::from_utf8_lossy(&bytes)
                    );
                    if kind == 2 {
                        writer.write_log(&text)?;
                    } else {
                        writer.write_log_sgr_only(&text)?;
                    }
                }
                _ => writer.set_auto_ui_height(height),
            }
            writer.flush()?;
        }
    }
    io::stdout().write_all(b"\x1b]777;SESSION_RESTORED\x07")?;
    io::stdout().flush()?;
    let mut ack = String::new();
    io::stdin().read_line(&mut ack)?;
    if ack != "done\n" {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "missing finish acknowledgement",
        ));
    }
    Ok(())
}

/// Convert a raw terminal output stream (file or stdin) into an asciicast v2
/// recording using [`AsciicastRecorder`].
fn record_asciicast_from_reader<R: Read, W: Write>(
    mut reader: R,
    writer: W,
    config: RecordConfig,
    chunk_bytes: usize,
) -> io::Result<u64> {
    let mut recorder = AsciicastRecorder::new(writer, config)?;
    let mut buf = vec![0u8; chunk_bytes.max(1)];
    loop {
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        recorder.record_output(&buf[..n])?;
    }
    let events = recorder.event_count();
    recorder.finish()?;
    Ok(events)
}

fn try_run_record_cast_cli(args: &[String]) -> Option<io::Result<()>> {
    if !args.iter().skip(1).any(|arg| arg == "--record-cast") {
        return None;
    }

    let mut out_path: Option<PathBuf> = None;
    let mut input_path: Option<PathBuf> = None;
    let mut width: u16 = 80;
    let mut height: u16 = 24;
    let mut title: Option<String> = None;
    let mut chunk_bytes: usize = 4096;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--record-cast" => {
                i += 1;
                let Some(val) = args.get(i).filter(|s| !s.is_empty()) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--record-cast requires a non-empty output path",
                    )));
                };
                out_path = Some(PathBuf::from(val));
            }
            "--input" => {
                i += 1;
                let Some(val) = args.get(i).filter(|s| !s.is_empty()) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--input requires a non-empty file path",
                    )));
                };
                input_path = Some(PathBuf::from(val));
            }
            "--width" => {
                i += 1;
                let parsed = args.get(i).and_then(|v| v.parse::<u16>().ok());
                let Some(w) = parsed.filter(|&w| w > 0) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--width requires a positive u16",
                    )));
                };
                width = w;
            }
            "--height" => {
                i += 1;
                let parsed = args.get(i).and_then(|v| v.parse::<u16>().ok());
                let Some(h) = parsed.filter(|&h| h > 0) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--height requires a positive u16",
                    )));
                };
                height = h;
            }
            "--title" => {
                i += 1;
                let Some(val) = args.get(i) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--title requires a string",
                    )));
                };
                title = Some(val.clone());
            }
            "--chunk-bytes" => {
                i += 1;
                let parsed = args.get(i).and_then(|v| v.parse::<usize>().ok());
                let Some(sz) = parsed.filter(|&sz| sz > 0) else {
                    return Some(Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "--chunk-bytes requires a positive integer",
                    )));
                };
                chunk_bytes = sz;
            }
            other => {
                return Some(Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown --record-cast argument: {other}"),
                )));
            }
        }
        i += 1;
    }

    let out_path = out_path?;
    let mut config = RecordConfig::new(width, height);
    if let Some(t) = title {
        config = config.with_title(t);
    }

    let result = (|| -> io::Result<()> {
        // Open input (and reject same-path clobbering) BEFORE creating/truncating output.
        let in_file = if let Some(ref in_path) = input_path {
            let same_path = if in_path == &out_path {
                true
            } else if let (Ok(cin), Ok(cout)) = (
                std::fs::canonicalize(in_path),
                std::fs::canonicalize(&out_path),
            ) {
                cin == cout
            } else {
                false
            };
            if same_path {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "--input and --record-cast output path must differ",
                ));
            }
            Some(std::fs::File::open(in_path)?)
        } else {
            None
        };
        let out_file = std::fs::File::create(&out_path)?;
        let writer = io::BufWriter::new(out_file);
        let events = if let Some(in_file) = in_file {
            record_asciicast_from_reader(in_file, writer, config, chunk_bytes)?
        } else {
            let stdin = io::stdin();
            record_asciicast_from_reader(stdin.lock(), writer, config, chunk_bytes)?
        };
        eprintln!(
            "asciicast recorded: events={events} output={}",
            out_path.display()
        );
        Ok(())
    })();
    Some(result)
}

fn main() -> std::io::Result<()> {
    let cli_args: Vec<String> = std::env::args().collect();
    if let Some(res) = try_run_record_cast_cli(&cli_args) {
        return res;
    }
    if let Ok(mode) = std::env::var("FTUI_HARNESS_WRITER_SESSION") {
        return run_writer_session(&mode);
    }
    if let Ok(mode) = std::env::var("FTUI_HARNESS_LOG_INJECTION") {
        return run_log_injection(&mode);
    }
    if std::env::var("FTUI_HARNESS_FLICKER_ANALYZE").is_ok() {
        let input_path = std::env::var("FTUI_HARNESS_FLICKER_INPUT").map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "FTUI_HARNESS_FLICKER_INPUT must be set",
            )
        })?;
        let run_id =
            std::env::var("FTUI_HARNESS_FLICKER_RUN_ID").unwrap_or_else(|_| "flicker".into());
        let bytes = std::fs::read(&input_path)?;
        let analysis = flicker_detection::analyze_stream_with_id(&run_id, &bytes);

        if let Ok(output_path) = std::env::var("FTUI_HARNESS_FLICKER_JSONL") {
            std::fs::write(&output_path, analysis.jsonl.as_bytes())?;
        } else {
            print!("{}", analysis.jsonl);
        }

        if !analysis.flicker_free {
            std::process::exit(2);
        }

        return Ok(());
    }

    if let Ok(trace_path) = std::env::var("FTUI_HARNESS_MINIMIZE_TRACE") {
        let trace_path = PathBuf::from(trace_path);
        let output_path = env_string("FTUI_HARNESS_MINIMIZE_OUT")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minimized_trace_path(&trace_path));
        let report_path = env_string("FTUI_HARNESS_MINIMIZE_REPORT")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minimize_report_path(&trace_path));
        let ledger_path = env_string("FTUI_HARNESS_MINIMIZE_LEDGER")
            .map(PathBuf::from)
            .unwrap_or_else(|| default_minimize_ledger_path(&trace_path));

        let mut options = ftui_harness::trace_replay::MinimizeOptions::default();
        if let Some(value) = env_u64("FTUI_HARNESS_MINIMIZE_MAX_ATTEMPTS")
            && let Ok(parsed) = usize::try_from(value)
        {
            options.max_attempts = parsed;
        }
        if let Some(value) = env_u64("FTUI_HARNESS_MINIMIZE_MAX_MS") {
            options.max_duration = Some(Duration::from_millis(value));
        }
        if env_flag("FTUI_HARNESS_MINIMIZE_NO_TIMEOUT").unwrap_or(false) {
            options.max_duration = None;
        }

        match ftui_harness::trace_replay::minimize_failing_trace(&trace_path, &output_path, options)
        {
            Ok(report) => {
                ftui_harness::trace_replay::write_minimization_report_json(&report_path, &report)?;
                ftui_harness::trace_replay::write_minimization_report_jsonl(&ledger_path, &report)?;
                eprintln!(
                    "trace minimize OK: input_lines={} minimized_lines={} attempts={} output={} report={} ledger={}",
                    report.original_lines,
                    report.minimized_lines,
                    report.attempts,
                    output_path.display(),
                    report_path.display(),
                    ledger_path.display()
                );
                return Ok(());
            }
            Err(err) => {
                eprintln!("trace minimize failed: {err}");
                std::process::exit(2);
            }
        }
    }

    if let Ok(trace_path) = std::env::var("FTUI_HARNESS_REPLAY_TRACE") {
        match ftui_harness::trace_replay::replay_trace(Path::new(&trace_path)) {
            Ok(summary) => {
                eprintln!(
                    "trace replay OK: frames={} last_checksum={}",
                    summary.frames,
                    summary
                        .last_checksum
                        .map(|v| format!("{v:016x}"))
                        .unwrap_or_else(|| "none".to_string())
                );
                return Ok(());
            }
            Err(err) => {
                eprintln!("trace replay failed: {err}");
                std::process::exit(2);
            }
        }
    }

    let input_mode = std::env::var("FTUI_HARNESS_INPUT_MODE")
        .unwrap_or_else(|_| "runtime".to_string())
        .to_ascii_lowercase();

    if input_mode == "parser" || input_mode == "input-parser" || input_mode == "input_parser" {
        return run_input_trace(parse_exit_after());
    }

    #[cfg(feature = "telemetry")]
    let _telemetry_guard = match TelemetryConfig::from_env().install() {
        Ok(guard) => Some(guard),
        Err(err) => {
            eprintln!("Telemetry init failed: {err}");
            None
        }
    };

    let ui_height = std::env::var("FTUI_HARNESS_UI_HEIGHT")
        .ok()
        .and_then(|value| value.parse::<u16>().ok())
        .unwrap_or(10);

    let auto_ui_height = std::env::var("FTUI_HARNESS_AUTO_UI_HEIGHT")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let screen_mode = match std::env::var("FTUI_HARNESS_SCREEN_MODE") {
        Ok(value) => match value.to_ascii_lowercase().as_str() {
            "alt" | "altscreen" | "alt-screen" | "alt_screen" => ScreenMode::AltScreen,
            _ => {
                if auto_ui_height {
                    ScreenMode::InlineAuto {
                        min_height: ui_height,
                        max_height: u16::MAX,
                    }
                } else {
                    ScreenMode::Inline { ui_height }
                }
            }
        },
        Err(_) => {
            if auto_ui_height {
                ScreenMode::InlineAuto {
                    min_height: ui_height,
                    max_height: u16::MAX,
                }
            } else {
                ScreenMode::Inline { ui_height }
            }
        }
    };

    let view_mode = match std::env::var("FTUI_HARNESS_VIEW")
        .unwrap_or_else(|_| "default".to_string())
        .to_ascii_lowercase()
        .as_str()
    {
        "layout-flex-row" | "layout_flex_row" | "flex_row" => HarnessView::LayoutFlexRow,
        "layout-flex-col" | "layout_flex_col" | "flex_col" => HarnessView::LayoutFlexCol,
        "layout-grid" | "layout_grid" | "grid" => HarnessView::LayoutGrid,
        "layout-nested" | "layout_nested" | "nested" => HarnessView::LayoutNested,
        "widget-block" | "widget_block" | "block" => HarnessView::WidgetBlock,
        "widget-paragraph" | "widget_paragraph" | "paragraph" => HarnessView::WidgetParagraph,
        "widget-table" | "widget_table" | "table" => HarnessView::WidgetTable,
        "widget-list" | "widget_list" | "list" => HarnessView::WidgetList,
        "widget-input" | "widget_input" | "input" => HarnessView::WidgetInput,
        "widget-inspector" | "widget_inspector" | "inspector" => HarnessView::WidgetInspector,
        "widget-budget" | "widget_budget" | "budget" => HarnessView::WidgetBudget,
        "tile-skip" | "tile_skip" | "tile" => HarnessView::TileSkip,
        "span-diff" | "span_diff" | "span" => HarnessView::SpanDiff,
        "selector-storm" | "selector_storm" | "selector" => HarnessView::SelectorStorm,
        "effect-queue" | "effect_queue" => HarnessView::EffectQueue,
        "locale-context" | "locale_context" | "locale" => HarnessView::LocaleContext,
        _ => HarnessView::Default,
    };

    let mouse_env = std::env::var("FTUI_HARNESS_ENABLE_MOUSE").ok();
    let pixel_mouse = mouse_env
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("pixel") || v == "1016");
    let enable_mouse = pixel_mouse
        || mouse_env
            .as_deref()
            .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let enable_focus = std::env::var("FTUI_HARNESS_ENABLE_FOCUS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let enable_kitty_keyboard = std::env::var("FTUI_HARNESS_ENABLE_KITTY_KEYBOARD")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let locale_base = std::env::var("FTUI_HARNESS_LOCALE").ok().and_then(|value| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        }
    });

    let locale_override = std::env::var("FTUI_HARNESS_LOCALE_OVERRIDE")
        .ok()
        .and_then(|value| {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        });

    let mut config = ProgramConfig {
        screen_mode,
        mouse_capture_policy: if enable_mouse {
            MouseCapturePolicy::On
        } else {
            MouseCapturePolicy::Off
        },
        pixel_mouse,
        focus_reporting: enable_focus,
        kitty_keyboard: enable_kitty_keyboard,
        ..Default::default()
    };
    if let Ok(stderr_path) = std::env::var("FTUI_HARNESS_STDERR_FILE") {
        if let Ok(file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&stderr_path)
        {
            let _ = tracing_subscriber::fmt()
                .with_writer(file)
                .with_ansi(false)
                .with_env_filter(
                    tracing_subscriber::EnvFilter::try_from_default_env()
                        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
                )
                .try_init();
        }
    } else if std::env::var("RUST_LOG").is_ok() {
        let _ = tracing_subscriber::fmt()
            .with_writer(std::io::stderr)
            .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
            .try_init();
    }

    if let Some(locale) = locale_base {
        config = config.with_locale(locale);
    }
    if let Some(ref override_locale) = locale_override {
        let dir = ftui_runtime::locale::TextDirection::for_locale(override_locale);
        ftui_runtime::locale::set_direction(Some(dir));
    }
    if let Some(enabled) = env_flag("FTUI_HARNESS_DIFF_BAYESIAN") {
        config.diff_config = config.diff_config.with_bayesian_enabled(enabled);
    }
    if matches!(view_mode, HarnessView::TileSkip) {
        // This fixture exercises the tile path; certified row scans bypass it.
        config.diff_config.certified_skips = false;
    }
    if let Some(enabled) = env_flag("FTUI_HARNESS_BOCPD") {
        config.resize_coalescer = if enabled {
            config.resize_coalescer.with_bocpd()
        } else {
            config.resize_coalescer.without_bocpd()
        };
    }
    if let Some(enabled) = env_flag("FTUI_HARNESS_CONFORMAL") {
        if enabled {
            config = config.with_conformal_config(ConformalConfig::default());
        } else {
            config = config.without_conformal();
        }
    }
    if let Some(total_us) = env_u64("FTUI_HARNESS_FRAME_BUDGET_US") {
        config.budget.total = Duration::from_micros(total_us);
    }
    if let Some(render_us) = env_u64("FTUI_HARNESS_RENDER_BUDGET_US") {
        config.budget.phase_budgets.render = Duration::from_micros(render_us);
        let phase_total = config.budget.phase_budgets.diff
            + config.budget.phase_budgets.present
            + config.budget.phase_budgets.render;
        if phase_total > config.budget.total {
            config.budget.total = phase_total;
        }
    }
    if let Ok(path) = std::env::var("FTUI_HARNESS_EVIDENCE_JSONL") {
        let trimmed = path.trim();
        if !trimmed.is_empty() {
            config = config.with_evidence_sink(EvidenceSinkConfig::enabled_file(trimmed));
            config.resize_coalescer = config.resize_coalescer.with_logging(true);
        }
    }
    if let Some(path) = env_string("FTUI_HARNESS_RENDER_TRACE_JSONL") {
        let mut trace_config = RenderTraceConfig::enabled_file(path);
        if let Some(run_id) = env_string("FTUI_HARNESS_RENDER_TRACE_RUN_ID") {
            trace_config = trace_config.with_run_id(run_id);
        }
        if let Some(seed) = env_u64("FTUI_HARNESS_RENDER_TRACE_SEED") {
            trace_config = trace_config.with_seed(seed);
        }
        if let Some(module) = env_string("FTUI_HARNESS_RENDER_TRACE_MODULE") {
            trace_config = trace_config.with_test_module(module);
        }
        if let Some(enabled) = env_flag("FTUI_HARNESS_RENDER_TRACE_FLUSH") {
            trace_config = trace_config.with_flush_on_write(enabled);
        }
        if let Some(enabled) = env_flag("FTUI_HARNESS_RENDER_TRACE_START_TS_MS") {
            trace_config = trace_config.with_start_ts_ms(enabled);
        }
        config.render_trace = trace_config;
    }

    // Run the agent harness in inline mode
    let log_keys = std::env::var("FTUI_HARNESS_LOG_KEYS")
        .ok()
        .is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"));

    let clock = TraceFixtureClock::from_config(view_mode, &config.render_trace)?;
    let mut model = AgentHarness::new(view_mode, log_keys);
    model.trace_fixture_clock = clock.clone();
    let backend = std::env::var("FTUI_DEMO_BACKEND").ok();
    let backend = backend.as_deref().map(str::trim).filter(|s| !s.is_empty());

    #[cfg(all(unix, feature = "native-backend"))]
    match backend {
        Some("crossterm") => {
            let mut program = Program::with_config(model, config)?;
            program.run()?;
        }
        _ => {
            let mut program = Program::with_native_backend(model, config)?;
            program.run()?;
        }
    }

    #[cfg(not(all(unix, feature = "native-backend")))]
    {
        let _ = backend;
        let mut program = Program::with_config(model, config)?;
        program.run()?;
    }
    if let Some(clock) = clock {
        clock.check()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trace_fixture_header() -> String {
        format!(
            "{{\"event\":\"trace_header\",\"schema_version\":\"{}\"}}\n",
            ftui_runtime::RENDER_TRACE_SCHEMA_VERSION
        )
    }

    #[test]
    fn record_cast_writes_valid_asciicast_v2_from_raw_stream() {
        let raw = b"hello\x1b[32m world\x1b[0m\r\nline two\r\n";
        let mut out = Vec::new();
        let cfg = RecordConfig::new(80, 24).with_title("Harness Capture");
        let events = record_asciicast_from_reader(&raw[..], &mut out, cfg, 16).unwrap();
        assert_eq!(events, 2);

        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 3, "header + 2 chunked output events");
        assert!(lines[0].starts_with("{\"version\":2,\"width\":80,\"height\":24,"));
        assert!(lines[0].contains("\"title\":\"Harness Capture\""));
        assert!(lines[1].contains("\"o\""));
        assert!(lines[2].contains("line two"));
    }

    #[test]
    fn record_cast_cli_ignores_unrelated_invocations_and_rejects_unknown_flags() {
        let unrelated = vec![
            "ftui-harness".to_string(),
            "--width".to_string(),
            "not-a-number".to_string(),
        ];
        assert!(
            try_run_record_cast_cli(&unrelated).is_none(),
            "CLI invocations without --record-cast must pass through untouched"
        );

        let typo = vec![
            "ftui-harness".to_string(),
            "--record-cast".to_string(),
            "out.cast".to_string(),
            "--wdiht".to_string(),
            "80".to_string(),
        ];
        let err = try_run_record_cast_cli(&typo)
            .expect("--record-cast mode must handle argv")
            .expect_err("unknown flag in --record-cast mode must return InvalidInput");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        // Identical --input and --record-cast paths must be rejected before truncating.
        let same_path = vec![
            "ftui-harness".to_string(),
            "--record-cast".to_string(),
            "same.cast".to_string(),
            "--input".to_string(),
            "same.cast".to_string(),
        ];
        let same_err = try_run_record_cast_cli(&same_path)
            .expect("--record-cast mode must handle argv")
            .expect_err("identical input and output path must return InvalidInput");
        assert_eq!(same_err.kind(), io::ErrorKind::InvalidInput);

        // Missing --input must fail without creating the output file.
        let pid = std::process::id();
        let out = std::env::temp_dir().join(format!("ftui_harness_record_cast_out_{pid}.cast"));
        let missing_in =
            std::env::temp_dir().join(format!("ftui_harness_record_cast_missing_{pid}.raw"));
        let missing_args = vec![
            "ftui-harness".to_string(),
            "--record-cast".to_string(),
            out.to_string_lossy().into_owned(),
            "--input".to_string(),
            missing_in.to_string_lossy().into_owned(),
        ];
        let missing_err = try_run_record_cast_cli(&missing_args)
            .expect("--record-cast mode must handle argv")
            .expect_err("missing --input must return NotFound");
        assert_eq!(missing_err.kind(), io::ErrorKind::NotFound);
        assert!(
            !out.exists(),
            "failed --input open must not create or truncate --record-cast output"
        );
    }

    #[test]
    fn trace_fixture_waits_for_complete_records() {
        let mut reader = io::Cursor::new(trace_fixture_header().into_bytes());
        let mut records = TraceFixtureRecords::default();
        assert_eq!(records.read_next(&mut reader).unwrap(), None);
        reader
            .get_mut()
            .extend_from_slice(b"{\"event\":\"frame\",\"frame_idx\":0");
        assert_eq!(records.read_next(&mut reader).unwrap(), None);
        reader.get_mut().extend_from_slice(b"}");
        assert_eq!(records.read_next(&mut reader).unwrap(), None);
        reader.get_mut().extend_from_slice(b"\n");
        assert_eq!(records.read_next(&mut reader).unwrap(), Some(0));
        assert_eq!(records.read_next(&mut reader).unwrap(), None);
        reader.get_mut().extend_from_slice(
            b"{\"event\":\"frame\",\"frame_idx\":1}\n{\"event\":\"trace_summary\",\"total_frames\":2}\n",
        );
        assert_eq!(records.read_next(&mut reader).unwrap(), Some(1));
        assert_eq!(records.read_next(&mut reader).unwrap(), None);
    }

    #[test]
    fn trace_fixture_rejects_malformed_and_out_of_order_records() {
        let header = trace_fixture_header();
        for input in [
            "{\"event\":\"frame\",\"frame_idx\":0}\n".to_string(),
            format!("{header}invalid json\n"),
            format!("{header}{header}"),
            "{\"event\":\"trace_header\",\"schema_version\":\"unknown\"}\n".to_string(),
            format!("{header}{{\"event\":\"frame\"}}\n"),
            format!("{header}{{\"event\":\"frame\",\"frame_idx\":-1}}\n"),
            format!("{header}{{\"event\":\"frame\",\"frame_idx\":1}}\n"),
            format!(
                "{header}{{\"event\":\"frame\",\"frame_idx\":0}}\n{{\"event\":\"frame\",\"frame_idx\":0}}\n"
            ),
            format!("{header}{{\"event\":\"trace_summary\",\"total_frames\":2}}\n"),
            format!(
                "{header}{{\"event\":\"trace_summary\",\"total_frames\":0}}\n{{\"event\":\"frame\",\"frame_idx\":0}}\n"
            ),
            format!("{header}{}", "x".repeat(64 * 1024 + 1)),
        ] {
            let mut reader = io::Cursor::new(input.as_bytes());
            let mut records = TraceFixtureRecords::default();
            loop {
                match records.read_next(&mut reader) {
                    Ok(Some(_)) => {}
                    Ok(None) => panic!("invalid trace was accepted: {input}"),
                    Err(error) => {
                        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn trace_fixture_cancellation_stops_waiting_on_partial_record() {
        let source = ftui_runtime::cancellation::CancellationSource::new();
        let stop = source.token();
        let (sender, receiver) = mpsc::channel();
        let input = format!(
            "{}{{\"event\":\"frame\",\"frame_idx\":0}}\n{{\"event\":\"frame\",\"frame_idx\":1",
            trace_fixture_header()
        );
        let worker = std::thread::spawn(move || {
            let mut reader = io::Cursor::new(input.into_bytes());
            TraceFixtureClock::follow_reader(&mut reader, |message| sender.send(message), &stop)
        });
        assert!(matches!(
            receiver.recv().unwrap(),
            Msg::TraceFramePresented(0)
        ));
        source.cancel();
        worker
            .join()
            .expect("clock worker")
            .expect("cancel cleanly");
        assert!(
            receiver.try_recv().is_err(),
            "partial frame must not advance"
        );
    }

    #[test]
    fn trace_fixture_requires_flushing_only_for_selected_traced_views() {
        let mut trace = RenderTraceConfig::enabled_file("unused-trace.jsonl");
        for view in [
            HarnessView::SpanDiff,
            HarnessView::SelectorStorm,
            HarnessView::TileSkip,
            HarnessView::WidgetBudget,
        ] {
            trace.enabled = true;
            trace.flush_on_write = true;
            assert!(
                TraceFixtureClock::from_config(view, &trace)
                    .unwrap()
                    .is_some()
            );
            trace.flush_on_write = false;
            assert!(TraceFixtureClock::from_config(view, &trace).is_err());
            trace.enabled = false;
            assert!(
                TraceFixtureClock::from_config(view, &trace)
                    .unwrap()
                    .is_none()
            );
        }
        trace.enabled = true;
        assert!(
            TraceFixtureClock::from_config(HarnessView::Default, &trace)
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn trace_fixture_propagates_missing_trace_error() {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "ftui-trace-fixture-missing-{}-{nonce}.jsonl",
            std::process::id()
        ));
        assert!(!path.exists());
        let trace = RenderTraceConfig::enabled_file(path);
        let clock = TraceFixtureClock::from_config(HarnessView::SpanDiff, &trace)
            .unwrap()
            .unwrap();
        let source = ftui_runtime::cancellation::CancellationSource::new();
        let (sender, _receiver) = mpsc::channel();
        let error = clock
            .follow(|message| sender.send(message), &source.token())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        clock.fail(error);
        assert!(clock.check().is_err());
    }

    #[test]
    fn trace_fixture_advances_once_per_acknowledgment_and_preserves_frame_limits() {
        let trace = RenderTraceConfig::enabled_file("unused-trace.jsonl");
        for (view, frame_count) in [
            (HarnessView::SpanDiff, 12),
            (HarnessView::TileSkip, 12),
            (HarnessView::SelectorStorm, 18),
            (HarnessView::WidgetBudget, 12),
        ] {
            let mut app = AgentHarness::new(view, false);
            let clock = TraceFixtureClock::from_config(view, &trace)
                .unwrap()
                .unwrap();
            app.trace_fixture_clock = Some(clock.clone());
            app.auto_quit_ticks = Some(frame_count);
            for frame_idx in 0..frame_count {
                let cmd = app.update(Msg::TraceFramePresented(u64::from(frame_idx)));
                assert_eq!(matches!(cmd, Cmd::Quit), frame_idx + 1 == frame_count);
                assert_eq!(app.spinner_state.current_frame, frame_idx as usize + 1);
            }
            clock.check().unwrap();
        }
        let mut app = AgentHarness::new(HarnessView::SpanDiff, false);
        let clock = TraceFixtureClock::from_config(HarnessView::SpanDiff, &trace)
            .unwrap()
            .unwrap();
        app.trace_fixture_clock = Some(clock.clone());
        assert!(matches!(app.update(Msg::TraceFramePresented(1)), Cmd::Quit));
        assert_eq!(app.spinner_state.current_frame, 0);
        assert!(clock.check().is_err());
    }

    #[test]
    fn tile_skip_dirty_diff_matches_full_including_erase_trail() {
        use ftui_render::buffer::Buffer;
        use ftui_render::diff::BufferDiff;
        use ftui_render::grapheme_pool::GraphemePool;

        let _theme = theme::ScopedThemeLock::new(theme::ThemeId::CyberpunkAurora);
        let mut app = AgentHarness::new(HarnessView::TileSkip, false);
        for (width, height) in [
            (0, 0),
            (0, 7),
            (7, 0),
            (1, 1),
            (1, 7),
            (7, 1),
            (2, 2),
            (7, 5),
            (200, 60),
            (201, 61),
        ] {
            for first_tick in [0, usize::from(u16::MAX) - 1] {
                let mut pool = GraphemePool::new();
                let mut previous: Option<Buffer> = None;
                for tick in first_tick..first_tick + 25 {
                    app.spinner_state.current_frame = tick;
                    let mut frame = Frame::new(width, height, &mut pool);
                    app.view_tile_skip(&mut frame);
                    if let Some(old) = previous.as_ref() {
                        let full = BufferDiff::compute(old, &frame.buffer);
                        let dirty = BufferDiff::compute_dirty(old, &frame.buffer);
                        assert_eq!(
                            dirty.changes(),
                            full.changes(),
                            "dirty hints omitted changes at tick {tick} for {width}x{height}"
                        );
                        if (width, height) == (200, 60) {
                            let stats = dirty.last_tile_stats().expect("tile statistics");
                            assert!(stats.fallback.is_none(), "tile path must run: {stats:?}");
                            assert!(stats.skipped_tiles > 0, "clean tiles must remain skippable");
                            assert!(frame.buffer.dirty_row_count() < usize::from(height));
                        }
                    }
                    if (width, height) == (200, 60) && tick <= 1 {
                        // These are the original fixture's captured full-frame
                        // checksums, including its default-colored erase trail.
                        let expected = if tick == 0 {
                            0x4a13_d7da_c3f7_0bf2
                        } else {
                            0x5c83_3a94_f1c3_8165
                        };
                        assert_eq!(
                            ftui_runtime::render_trace::checksum_buffer(&frame.buffer, frame.pool),
                            expected
                        );
                    }
                    previous = Some(frame.buffer);
                }
            }
        }
    }

    #[test]
    fn selector_storm_dirty_diff_matches_full_across_phases() {
        use ftui_render::buffer::Buffer;
        use ftui_render::diff::BufferDiff;
        use ftui_render::grapheme_pool::GraphemePool;

        let _theme = theme::ScopedThemeLock::new(theme::ThemeId::CyberpunkAurora);
        let mut app = AgentHarness::new(HarnessView::SelectorStorm, false);
        for (width, height) in [
            (0, 0),
            (0, 7),
            (7, 0),
            (1, 1),
            (1, 7),
            (7, 1),
            (2, 2),
            (7, 5),
            (160, 60),
        ] {
            let mut pool = GraphemePool::new();
            let mut previous: Option<Buffer> = None;
            for tick in 0..25 {
                app.spinner_state.current_frame = tick;
                let mut frame = Frame::new(width, height, &mut pool);
                app.view_selector_storm(&mut frame);
                if let Some(old) = previous.as_ref() {
                    let full = BufferDiff::compute(old, &frame.buffer);
                    let dirty = BufferDiff::compute_dirty(old, &frame.buffer);
                    assert_eq!(
                        dirty.changes(),
                        full.changes(),
                        "dirty hints omitted changes at tick {tick} for {width}x{height}"
                    );
                }
                if (width, height) == (160, 60) {
                    if tick == 6 || tick == 8 {
                        // Captured full-frame checksum from the original fixture;
                        // fixing dirty hints must preserve its intended rendering.
                        assert_eq!(
                            ftui_runtime::render_trace::checksum_buffer(&frame.buffer, frame.pool),
                            0x0b3f_e445_a66a_26d1
                        );
                    }
                    if tick > 0 && (tick / 6) % 2 == 0 && ((tick - 1) / 6) % 2 == 0 {
                        assert_eq!(frame.buffer.dirty_row_count(), 3);
                    }
                }
                previous = Some(frame.buffer);
            }
        }
    }

    #[test]
    fn theme_cycle_advances_and_restores() {
        let original = theme::current_theme();
        let next = theme::cycle_theme();
        assert_ne!(original, next);
        theme::set_theme(original);
        assert_eq!(theme::current_theme(), original);
    }

    #[test]
    fn status_line_style_has_fg_and_bg() {
        let style = Style::new()
            .bg(theme::alpha::OVERLAY)
            .fg(theme::fg::SECONDARY);
        assert!(style.bg.is_some());
        assert!(style.fg.is_some());
    }
}
