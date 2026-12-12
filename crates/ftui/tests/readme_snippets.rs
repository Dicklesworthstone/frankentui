//! The README's API snippets, compiled against the published facade and
//! checked byte-for-byte against `README.md`, so the two cannot drift apart
//! silently. Each snippet lives between `// README-SNIPPET: <name>` and
//! `// README-SNIPPET-END: <name>` markers; the test dedents that region and
//! asserts the README contains it verbatim. Change the code here first, run
//! `cargo fmt`, then paste the formatted region into the README block.
//!
//! The Minimal API Example is checked against `examples/minimal_inline.rs`
//! (which `scripts/consumer_smoke_e2e.sh` also runs under a real PTY).

#![cfg(feature = "runtime")]

use std::cell::RefCell;
use std::time::Duration;

use ftui::layout::{Constraint, Flex};
use ftui::prelude::*;
use ftui::runtime::{
    AccessibilityFrame, EffectQueueConfig, ProgramConfig, RolloutPolicy, RuntimeLane,
    ScreenReaderPolicy,
};
use ftui::widgets::list::{List, ListState};
use ftui::widgets::paragraph::Paragraph;

const README: &str = include_str!("../../../README.md");
const SELF: &str = include_str!("readme_snippets.rs");

/// Extract the dedented text between the markers for `name`.
fn snippet(name: &str) -> String {
    let start_marker = format!("// README-SNIPPET: {name}\n");
    let end_marker = format!("// README-SNIPPET-END: {name}");
    let start = SELF
        .find(&start_marker)
        .unwrap_or_else(|| panic!("missing start marker for `{name}`"))
        + start_marker.len();
    let end = SELF[start..]
        .find(&end_marker)
        .unwrap_or_else(|| panic!("missing end marker for `{name}`"))
        + start;
    let mut lines: Vec<&str> = SELF[start..end].lines().collect();
    while lines.last().is_some_and(|l| l.trim().is_empty()) {
        lines.pop();
    }
    let indent = lines
        .iter()
        .filter(|l| !l.trim().is_empty())
        .map(|l| l.len() - l.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|l| {
            if l.trim().is_empty() {
                ""
            } else {
                &l[indent..]
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Assert the README carries the snippet (one or more regions joined by a
/// blank line) exactly as compiled here.
fn assert_in_readme(regions: &[&str]) {
    let text = regions
        .iter()
        .map(|r| snippet(r))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        README.contains(&text),
        "README.md drifted from the compiled snippet {regions:?}; expected this block verbatim:\n\
         ```rust\n{text}\n```"
    );
}

// README-SNIPPET: not_in_readme
// This region is deliberately absent from README.md; it proves the checker bites.
// README-SNIPPET-END: not_in_readme

/// A region the README does not carry must fail the identity check, so a
/// green run means every pinned block really is in the README.
#[test]
#[should_panic(expected = "drifted")]
fn readme_checker_fails_on_a_missing_snippet() {
    assert_in_readme(&["not_in_readme"]);
}

/// README tells users to `cargo run -p ftui-harness` and `cargo run -p
/// ftui-demo-showcase`. Both crates ship several binaries, so without a
/// `default-run` key cargo refuses ("could not determine which binary to
/// run"), as `ftui-harness` did through v0.9.0 (bd-g00-root-epic-ewths.40.4).
#[test]
fn readme_cargo_run_commands_resolve_a_binary() {
    for (package, manifest) in [
        (
            "ftui-harness",
            include_str!("../../ftui-harness/Cargo.toml"),
        ),
        (
            "ftui-demo-showcase",
            include_str!("../../ftui-demo-showcase/Cargo.toml"),
        ),
    ] {
        assert!(
            README.contains(&format!("cargo run -p {package}")),
            "README no longer documents `cargo run -p {package}`; update this test"
        );
        assert!(
            manifest.contains(&format!("default-run = \"{package}\"")),
            "`cargo run -p {package}` needs `default-run` in its Cargo.toml"
        );
    }
}

#[test]
fn readme_minimal_example_is_the_shipped_example() {
    const EXAMPLE: &str = include_str!("../examples/minimal_inline.rs");
    assert!(
        README.contains(EXAMPLE.trim_end()),
        "README Minimal API Example must equal crates/ftui/examples/minimal_inline.rs"
    );
}

/// `docs/getting-started.md`'s inline program is `examples/getting_started.rs`
/// (compiled with the facade's tests), so the guide cannot drift from a
/// program that builds.
#[test]
fn getting_started_example_is_the_shipped_example() {
    const GUIDE: &str = include_str!("../../../docs/getting-started.md");
    const EXAMPLE: &str = include_str!("../examples/getting_started.rs");
    assert!(
        GUIDE.contains(EXAMPLE.trim_end()),
        "docs/getting-started.md example must equal crates/ftui/examples/getting_started.rs"
    );
}

// ---------------------------------------------------------------------------
// Shared model types used by several snippets
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Msg {
    Tick,
    Quit,
    LoadData,
    ConfigChanged(FileEvent),
}

impl From<Event> for Msg {
    fn from(e: Event) -> Self {
        match e {
            Event::Key(k) if k.is_char('q') => Msg::Quit,
            _ => Msg::Tick,
        }
    }
}

// README-SNIPPET: stateful_struct
// State lives in your Model; `view(&self)` borrows it mutably through a RefCell
struct MyModel {
    items: Vec<String>,
    list_state: RefCell<ListState>,
}
// README-SNIPPET-END: stateful_struct

impl Default for MyModel {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            list_state: RefCell::new(ListState::default()),
        }
    }
}

impl MyModel {
    /// The README's harness fences build models through `MyModel::new`, which
    /// is the shape a consumer's own model would have.
    fn new() -> Self {
        Self::default()
    }
}

impl Model for MyModel {
    type Message = Msg;

    fn update(&mut self, msg: Msg) -> Cmd<Msg> {
        match msg {
            Msg::LoadData => {
                self.items = (0..42).map(|i| format!("item {i}")).collect();
                Cmd::none()
            }
            Msg::Quit => Cmd::quit(),
            Msg::ConfigChanged(event) => Cmd::log(format!("config file {event:?}")),
            Msg::Tick => Cmd::none(),
        }
    }

    // README-SNIPPET: stateful_view
    fn view(&self, frame: &mut Frame) {
        let list = List::new(self.items.iter().map(String::as_str));
        frame.render_stateful_widget(&list, frame.area(), &mut self.list_state.borrow_mut());
    }
    // README-SNIPPET-END: stateful_view

    // README-SNIPPET: subscriptions
    fn subscriptions(&self) -> Vec<Box<dyn Subscription<Msg>>> {
        vec![
            tick_every(Duration::from_millis(16), || Msg::Tick), // 60fps timer
            file_watcher("config.toml", Msg::ConfigChanged), // FileEvent::{Created, Modified, Removed}
        ]
    }
    // README-SNIPPET-END: subscriptions
}

struct Dashboard {
    sidebar: Paragraph<'static>,
    main_content: Paragraph<'static>,
}

impl Model for Dashboard {
    type Message = Msg;

    fn update(&mut self, _msg: Msg) -> Cmd<Msg> {
        Cmd::none()
    }

    // README-SNIPPET: composition
    fn view(&self, frame: &mut Frame) {
        let chunks = Flex::horizontal()
            .constraints([Constraint::Percentage(30.0), Constraint::Percentage(70.0)])
            .split(frame.area());

        frame.render_widget(&self.sidebar, chunks[0]);
        frame.render_widget(&self.main_content, chunks[1]);
    }
    // README-SNIPPET-END: composition
}

// ---------------------------------------------------------------------------
// Snippets that only need to compile (they would open a terminal if run)
// ---------------------------------------------------------------------------

/// A model that mirrors the runtime's screen-reader announcements into its
/// own state (the README's accessibility hook example).
struct Announcer {
    announcements: Vec<String>,
}

impl Model for Announcer {
    type Message = Msg;

    fn update(&mut self, _msg: Msg) -> Cmd<Msg> {
        Cmd::none()
    }

    fn view(&self, frame: &mut Frame) {
        frame.render_widget(&Paragraph::new("hello"), frame.area());
    }

    // README-SNIPPET: accessibility_hook
    fn on_accessibility(&mut self, a11y: AccessibilityFrame<'_>) -> Cmd<Msg> {
        // Runs after each frame whose tree changed. Forward the bounded
        // announcements to a host bridge, a log, or an on-screen live region.
        self.announcements
            .extend(a11y.announcements.iter().map(|a| a.text.clone()));
        Cmd::none()
    }
    // README-SNIPPET-END: accessibility_hook
}

#[allow(dead_code)]
fn evidence_sink_example(model: MyModel) -> std::io::Result<()> {
    // README-SNIPPET: evidence_sink
    use ftui::runtime::EvidenceSinkConfig;

    App::new(model)
        .with_evidence_sink(
            EvidenceSinkConfig::enabled_file("evidence.jsonl").with_flush_on_write(true),
        )
        .run()
    // README-SNIPPET-END: evidence_sink
}

// ---------------------------------------------------------------------------
// Snippets that run
// ---------------------------------------------------------------------------

#[test]
fn readme_model_snippets_match() {
    assert_in_readme(&["stateful_struct", "stateful_view"]);
    assert_in_readme(&["composition"]);
    assert_in_readme(&["subscriptions"]);
    assert_in_readme(&["evidence_sink"]);

    let mut dashboard = Dashboard {
        sidebar: Paragraph::new("Sidebar"),
        main_content: Paragraph::new("Main"),
    };
    let _ = dashboard.update(Msg::Tick);
    let subs = MyModel::default().subscriptions();
    assert_eq!(subs.len(), 2);
}

#[test]
fn readme_runtime_lanes_snippet() {
    // README-SNIPPET: runtime_lanes
    // Operator workflow: Off → Shadow → Evaluate → Enable → Monitor → Rollback
    let config = ProgramConfig::default()
        .with_lane(RuntimeLane::Structured) // Current execution backend
        .with_rollout_policy(RolloutPolicy::Shadow) // Shadow‑compare before enabling
        .with_env_overrides(); // FTUI_RUNTIME_LANE, FTUI_ROLLOUT_POLICY
    // README-SNIPPET-END: runtime_lanes
    let _ = config;
    assert_in_readme(&["runtime_lanes"]);
}

#[test]
fn readme_effect_queue_snippet() {
    // README-SNIPPET: effect_queue
    // Configure backpressure bounds
    let config = ProgramConfig::default().with_effect_queue(
        EffectQueueConfig::default()
            .with_enabled(true)
            .with_max_queue_depth(64), // Drop tasks beyond this depth
    );

    // Monitor queue health at runtime
    let snap = ftui::runtime::effect_system::queue_telemetry();
    // snap.enqueued, snap.processed, snap.dropped, snap.high_water, snap.in_flight
    // README-SNIPPET-END: effect_queue
    let _ = (config, snap.in_flight);
    assert_in_readme(&["effect_queue"]);
}

#[test]
fn readme_evidence_short_snippet() {
    use ftui::runtime::EvidenceSinkConfig;
    // README-SNIPPET: evidence_short
    let config = ProgramConfig::default()
        .with_evidence_sink(EvidenceSinkConfig::enabled_file("evidence.jsonl"));
    // README-SNIPPET-END: evidence_short
    let _ = config;
    assert_in_readme(&["evidence_short"]);
}

#[test]
fn readme_accessibility_snippets() {
    use ftui::a11y::node::LiveRegion;
    use ftui::a11y::tree::{A11yTreeBuilder, AnnouncementReason, ScreenReaderAnnouncement};

    // README-SNIPPET: accessibility_config
    let config = ProgramConfig::default().with_accessibility(ScreenReaderPolicy::default());
    // README-SNIPPET-END: accessibility_config
    assert!(config.accessibility.is_some());
    assert!(ProgramConfig::default().accessibility.is_none());
    assert_in_readme(&["accessibility_config"]);
    assert_in_readme(&["accessibility_hook"]);

    // The hook receives the frame's tree and its announcements.
    let tree = A11yTreeBuilder::new().build();
    let announcements = [ScreenReaderAnnouncement {
        node_id: Some(7),
        urgency: LiveRegion::Polite,
        reason: AnnouncementReason::FocusChanged,
        text: "button: OK. focused".to_string(),
    }];
    let mut announcer = Announcer {
        announcements: Vec::new(),
    };
    let _ = announcer.on_accessibility(AccessibilityFrame {
        frame_idx: 1,
        tree: &tree,
        order: &[],
        announcements: &announcements,
        dropped: 0,
    });
    assert_eq!(announcer.announcements, ["button: OK. focused"]);
}

#[test]
fn readme_table_theme_snippet() {
    // README-SNIPPET: table_theme
    // Ten built-in presets (Aurora, Graphite, Neon, Slate, Solar, Orchard, Paper,
    // Midnight, TerminalClassic, Modern), each a complete set of header / stripe /
    // selection / hover styles
    let theme = TableTheme::preset(TablePresetId::Aurora);
    let resolver = theme.effect_resolver();
    // README-SNIPPET-END: table_theme
    let _ = resolver;
    assert_in_readme(&["table_theme"]);
}

#[test]
fn readme_stylesheet_snippet() {
    // README-SNIPPET: stylesheet
    use ftui::render::cell::PackedRgba;
    use ftui::style::stylesheet::StyleSheet;

    let sheet = StyleSheet::new();
    let heading = Style::new().bold().fg(PackedRgba::rgb(80, 160, 255));
    let error = Style::new().bold().fg(PackedRgba::rgb(220, 60, 60));
    sheet.define("heading", heading);
    sheet.define("error", error);
    sheet.define("muted", Style::new().fg(PackedRgba::rgb(128, 128, 128)));

    // Resolve by name anywhere in the widget tree; compose layers left to right
    let resolved = sheet.get_or_default("heading");
    let loud_error = sheet.compose(&["heading", "error"]);
    // README-SNIPPET-END: stylesheet
    let _ = (resolved, loud_error);
    assert!(sheet.contains("muted"));
    assert_in_readme(&["stylesheet"]);
}

/// The README's `Model` fence marks `init`, `subscriptions` and `on_gesture`
/// as defaulted and only `update`/`view` as required. That is a claim about
/// what a consumer must write, so compile it: this impl provides exactly the
/// two required methods and nothing else. If a default is ever removed, this
/// stops building and the README is wrong in the same commit.
///
/// (An earlier README showed all four as required, which would have had every
/// new consumer writing `init` and `subscriptions` they did not need.)
#[test]
fn readme_model_trait_requires_only_update_and_view() {
    struct Minimal;

    impl Model for Minimal {
        type Message = Msg;

        fn update(&mut self, _msg: Msg) -> Cmd<Msg> {
            Cmd::none()
        }

        fn view(&self, _frame: &mut Frame) {}
    }

    let mut model = Minimal;
    // The defaults are reachable and behave as the README documents them.
    assert!(matches!(model.init(), Cmd::None));
    assert!(model.subscriptions().is_empty());
}

#[cfg(feature = "experimental")]
#[test]
fn readme_lens_snippet() {
    // README-SNIPPET: lens
    use ftui::runtime::lens::{Lens, field_lens};

    struct Config {
        volume: u8,
        brightness: u8,
    }

    // A lens focuses on one part of a larger structure
    let volume = field_lens(|c: &Config| c.volume, |c: &mut Config, v| c.volume = v);

    // Laws: GetPut (setting what you just read is a no-op),
    //       PutGet (you read back exactly what you set)
    let mut config = Config {
        volume: 75,
        brightness: 50,
    };
    assert_eq!(volume.view(&config), 75);
    volume.set(&mut config, 100);
    assert_eq!(config.volume, 100);
    assert_eq!(config.brightness, 50); // other fields untouched
    // README-SNIPPET-END: lens
    assert_in_readme(&["lens"]);
}

#[test]
fn readme_persistence_snippet() {
    // README-SNIPPET: persistence
    use ftui::runtime::{PersistenceConfig, StateRegistry};
    use std::sync::Arc;

    // In-memory registry needs no feature; `StateRegistry::with_file(path)` (JSON on
    // disk, atomic writes) needs ftui-runtime's `state-persistence` feature.
    let registry = Arc::new(StateRegistry::in_memory());
    let config = ProgramConfig::default().with_persistence(
        PersistenceConfig::with_registry(registry)
            .auto_load(true)
            .auto_save(true)
            .checkpoint_every(Duration::from_secs(30)),
    );
    // README-SNIPPET-END: persistence
    let _ = config;
    assert_in_readme(&["persistence"]);
}

#[test]
fn readme_simulator_snippet() {
    // README-SNIPPET: simulator
    use ftui::runtime::ProgramSimulator;

    let mut sim = ProgramSimulator::new(MyModel::default());
    sim.init();
    sim.send(Msg::LoadData);
    sim.tick();

    // Capture rendered output without a terminal
    let frame = sim.capture_frame(80, 24);
    assert_eq!(frame.width(), 80);
    assert_eq!(sim.model().items.len(), 42);
    assert!(sim.is_running());
    // README-SNIPPET-END: simulator
    assert_in_readme(&["simulator"]);
}

// ── Advanced Features ───────────────────────────────────────────────────
//
// The blocks below were fences the README carried but nothing compiled. Each
// one now either proves the API is real or fails the build; there is no third
// outcome where the README quietly describes something that does not exist.

#[test]
fn readme_hyperlink_snippet() {
    use ftui::render::cell::Cell;
    use ftui::render::frame::Frame;
    use ftui::render::grapheme_pool::GraphemePool;

    let mut pool = GraphemePool::new();
    let mut frame = Frame::new(20, 3, &mut pool);

    // README-SNIPPET: hyperlinks
    let link_id = frame.register_link("https://example.com");
    let mut cell = Cell::from_char('x');
    cell.attrs = cell.attrs.with_link(link_id);
    // Emits OSC 8 hyperlink sequences for supporting terminals
    // README-SNIPPET-END: hyperlinks

    assert_eq!(cell.attrs.link_id(), link_id);
    assert_in_readme(&["hyperlinks"]);
}

#[test]
fn readme_focus_graph_snippet() {
    use ftui::widgets::focus::{FocusManager, FocusNode, NavDirection};

    let input1_area = Rect::new(0, 0, 10, 1);
    let input2_area = Rect::new(0, 2, 10, 1);
    let mut focus = FocusManager::new();

    // README-SNIPPET: focus_graph
    // Declarative focus graph: FocusManager owns a FocusGraph of nodes and nav edges
    let graph = focus.graph_mut();
    let input1 = graph.insert(FocusNode::new(1, input1_area));
    let input2 = graph.insert(FocusNode::new(2, input2_area));
    graph.connect(input1, NavDirection::Next, input2); // Tab order

    // Navigation
    focus.focus_next(); // Tab
    focus.focus_prev(); // Shift+Tab
    // README-SNIPPET-END: focus_graph

    assert_ne!(input1, input2);
    assert_in_readme(&["focus_graph"]);
}

#[test]
fn readme_accessibility_program_config_snippet() {
    // README-SNIPPET: accessibility_program_config
    use ftui::{ProgramConfig, ScreenReaderPolicy};

    let config = ProgramConfig::default().with_accessibility(ScreenReaderPolicy::default());
    // README-SNIPPET-END: accessibility_program_config

    let _ = config;
    assert_in_readme(&["accessibility_program_config"]);
}

#[test]
fn readme_contrast_ratio_snippet() {
    use ftui::style::color::{Rgb, contrast_ratio};

    // README-SNIPPET: contrast_ratio
    let ratio = contrast_ratio(Rgb::new(220, 220, 220), Rgb::new(30, 30, 30));
    // WCAG AA: ratio ≥ 4.5 for normal text, ≥ 3.0 for large text
    // WCAG AAA: ratio ≥ 7.0 for normal text, ≥ 4.5 for large text
    // README-SNIPPET-END: contrast_ratio

    // Light-on-dark at these values clears AAA, which is what makes the
    // thresholds in the comment worth quoting next to the call.
    assert!(ratio > 7.0, "expected AAA contrast, got {ratio}");
    assert_in_readme(&["contrast_ratio"]);
}

#[test]
fn readme_queue_telemetry_snippet() {
    // README-SNIPPET: queue_telemetry
    let snap = ftui_runtime::effect_system::queue_telemetry();
    // QueueTelemetry {
    //   enqueued: 1042,          -- total tasks submitted
    //   processed: 1038,         -- total tasks completed
    //   dropped: 2,              -- tasks dropped (backpressure/shutdown)
    //   high_water: 12,          -- peak queue depth observed
    //   in_flight: 2,            -- enqueued − processed: accepted, not finished (process-wide)
    // }
    // README-SNIPPET-END: queue_telemetry

    // The counters are monotonic, so processed can never outrun enqueued.
    assert!(snap.processed <= snap.enqueued);
    assert_in_readme(&["queue_telemetry"]);
}

// ── Harness claims from the comparison table ────────────────────────────
//
// "Shadow-run validation harness" and "Snapshot/time-travel harness" are rows
// in the README's How FrankenTUI Compares table, i.e. competitive claims. They
// are compiled here so the table cannot outlive the API it advertises.
// ftui-harness is a dev-dependency for exactly this reason.

#[test]
fn readme_shadow_run_snippet() {
    // README-SNIPPET: shadow_run
    use ftui_harness::{ShadowRun, ShadowRunConfig, ShadowVerdict};

    let config = ShadowRunConfig::new("migration_test", "tick_counter", 42).viewport(80, 24);
    let result = ShadowRun::compare(config, MyModel::new, |session| {
        session.init();
        session.tick();
        session.capture_frame();
    });
    assert_eq!(result.verdict, ShadowVerdict::Match);
    // README-SNIPPET-END: shadow_run

    assert_in_readme(&["shadow_run"]);
}

#[test]
fn readme_rollout_scorecard_snippet() {
    use ftui_harness::{ShadowRun, ShadowRunConfig};

    // The snippet's `min_shadow_scenarios(3)` means three matching scenarios
    // are what a Go verdict costs. Supplying exactly that makes the README's
    // `assert_eq!(.., RolloutVerdict::Go)` a claim this test actually proves,
    // rather than a line that merely type-checks.
    let shadow_results: Vec<_> = ["tick_counter", "resize", "quit"]
        .into_iter()
        .enumerate()
        .map(|(i, scenario)| {
            ShadowRun::compare(
                ShadowRunConfig::new("rollout_doc", scenario, 7 + i as u64).viewport(80, 24),
                MyModel::new,
                |session| {
                    session.init();
                    session.tick();
                    session.capture_frame();
                },
            )
        })
        .collect();

    // README-SNIPPET: rollout_scorecard
    use ftui_harness::{
        RolloutEvidenceBundle, RolloutScorecard, RolloutScorecardConfig, RolloutVerdict,
    };

    let mut scorecard =
        RolloutScorecard::new(RolloutScorecardConfig::default().min_shadow_scenarios(3));
    for shadow_result in shadow_results {
        scorecard.add_shadow_result(shadow_result);
    }
    assert_eq!(scorecard.evaluate(), RolloutVerdict::Go);

    // Machine-readable JSON evidence for CI gates
    let bundle = RolloutEvidenceBundle {
        scorecard: scorecard.summary(),
        queue_telemetry: Some(ftui_runtime::effect_system::queue_telemetry()),
        requested_lane: "structured".to_string(),
        resolved_lane: "structured".to_string(),
        rollout_policy: "shadow".to_string(),
    };
    println!("{}", bundle.to_json()); // Self-contained release decision artifact
    // README-SNIPPET-END: rollout_scorecard

    assert!(bundle.to_json().contains("\"requested_lane\""));
    assert_in_readme(&["rollout_scorecard"]);
}

#[test]
fn readme_time_travel_snippet() {
    use ftui::render::frame::Frame;
    use ftui::render::grapheme_pool::GraphemePool;
    use ftui_harness::time_travel::{FrameMetadata, TimeTravel};

    let mut pool = GraphemePool::new();
    let frame = Frame::new(20, 3, &mut pool);
    let (frame_number, render_time, frame_index) = (0_u64, std::time::Duration::ZERO, 0_usize);

    // README-SNIPPET: time_travel
    // Record frames for debugging (ftui-harness; delta-compressed ring of 256 frames)
    let mut history = TimeTravel::new(256);
    history.record(&frame.buffer, FrameMetadata::new(frame_number, render_time));

    // Replay
    let historical_frame = history.get(frame_index);
    // README-SNIPPET-END: time_travel

    assert!(
        historical_frame.is_some(),
        "the frame just recorded is there"
    );
    assert_in_readme(&["time_travel"]);
}

#[test]
fn readme_frame_arena_snippet() {
    use ftui::render::arena::FrameArena;

    let (done, total, value) = (3_u32, 10_u32, 42_u32);

    // Two regions rather than one: the borrows below end where the assertions
    // do, which is what lets `reset` take `&mut` straight afterwards. The
    // checker rejoins them with the blank line the README already has between
    // the allocation block and the frame boundary.
    // README-SNIPPET: frame_arena_alloc
    let mut arena = FrameArena::new(256 * 1024); // 256 KB initial

    // During frame rendering: bump-allocate transient strings
    let label: &str = arena.alloc_str(&format!("{done}/{total}"));
    let cell_text: &str = arena.alloc_fmt(format_args!("{value:>8}"));
    // README-SNIPPET-END: frame_arena_alloc

    assert_eq!(label, "3/10");
    assert_eq!(cell_text, "      42");

    // README-SNIPPET: frame_arena_reset
    // At frame boundary:
    arena.reset(); // O(1), no individual deallocations
    // README-SNIPPET-END: frame_arena_reset

    // The arena is still usable after the reset, which is the other half of
    // the claim: reset recycles the bump, it does not retire the allocator.
    assert_eq!(arena.alloc_str("reused"), "reused");
    assert_in_readme(&["frame_arena_alloc", "frame_arena_reset"]);
}

#[test]
fn readme_keybinding_snippet() {
    use ftui::core::event::{KeyCode, KeyEvent};
    use std::time::Instant;

    // README-SNIPPET: keybinding_system
    let mut map = KeyMap::new();
    let editor = map.context("editor");
    map.bind(Chord::parse("g g").unwrap(), "scroll_to_top");
    map.bind_in(
        Chord::parse("Ctrl+x Ctrl+s").unwrap(),
        "save",
        Priority::Mode,
        Some(editor),
    );
    // README-SNIPPET-END: keybinding_system

    let mut disp = KeyDispatcher::new(map);
    let t0 = Instant::now();
    let g = KeyEvent::new(KeyCode::Char('g'));
    assert!(matches!(
        disp.feed(&g, t0).as_slice(),
        [Dispatch::Pending { .. }]
    ));
    assert!(matches!(
        disp.feed(&g, t0 + Duration::from_millis(120)).as_slice(),
        [Dispatch::Action {
            action: "scroll_to_top",
            ..
        }]
    ));
    assert_in_readme(&["keybinding_system"]);
}

/// Every version `README.md`, `docs/getting-started.md`, or `docs/telemetry.md`
/// quotes (or names via `target X.Y.Z`) for a workspace crate must be this
/// workspace's version.
///
/// This exists because the drift is real and recent: a 0.8.0 -> 0.9.0 bump
/// updated all 20 manifests and four of the five README version references,
/// leaving `ftui-runtime = { version = "0.8" }` in the experimental-modules
/// snippet and `0.7.0` pins in `docs/getting-started.md` and `docs/telemetry.md`.
/// A reader copying that line pins a version that no longer matches the crate
/// they are reading about, and nothing failed.
///
/// Both forms are accepted, since the docs legitimately use each:
/// a full `0.9.0` pin and a `0.9` minor-series requirement.
#[test]
fn readme_versions_match_the_workspace() {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const GETTING_STARTED: &str = include_str!("../../../docs/getting-started.md");
    const TELEMETRY: &str = include_str!("../../../docs/telemetry.md");
    let (major_minor, _) = VERSION
        .rsplit_once('.')
        .expect("crate version should be major.minor.patch");

    let is_version_token = |token: &str| {
        token
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
            && token.contains('.')
    };

    for (doc_name, doc_text, min_expected) in [
        ("README.md", README, 2_usize),
        ("docs/getting-started.md", GETTING_STARTED, 7_usize),
        ("docs/telemetry.md", TELEMETRY, 6_usize),
    ] {
        let mut checked = 0;
        for (line_no, line) in doc_text.lines().enumerate() {
            // 1. Quoted pins: `ftui... = "=0.9.0"` / `version = "0.9.0"` / `version = "0.9"`
            for quoted in line.split('"').skip(1).step_by(2) {
                let candidate = quoted.trim_start_matches('=');
                if !is_version_token(candidate)
                    || !(line.contains("ftui") || line.contains("replace `version"))
                {
                    continue;
                }
                assert!(
                    candidate == VERSION || candidate == major_minor,
                    "{doc_name}:{} pins {candidate:?} for a workspace crate, but this \
                     workspace is {VERSION}. Line: {}",
                    line_no + 1,
                    line.trim()
                );
                checked += 1;
            }

            // 2. Unquoted prose target lines: `These examples target 0.9.0.`
            if let Some((_, after_target)) = line.split_once("target ") {
                let raw_token = after_target
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches(['.', ':', ',', ';']);
                if is_version_token(raw_token) {
                    assert!(
                        raw_token == VERSION || raw_token == major_minor,
                        "{doc_name}:{} targets {raw_token:?} in prose, but this \
                         workspace is {VERSION}. Line: {}",
                        line_no + 1,
                        line.trim()
                    );
                    checked += 1;
                }
            }
        }

        // A silent zero would mean the scan stopped matching the document's shape
        // and this test had quietly stopped guarding anything.
        assert!(
            checked >= min_expected,
            "expected to find at least {min_expected} version pins in {doc_name}, found {checked}"
        );
    }
}

#[test]
fn readme_benchmark_suite_matches_paired_jsonl() {
    const PAIRED_JSONL: &str =
        include_str!("../../../docs/perf/certified_vs_dirty_scan_2026-10-14.jsonl");

    // The old fictitious benchmark IDs and 1000x-off throughputs must not return.
    assert!(!README.contains("diff/identical_100x50"));
    assert!(!README.contains("diff/sparse_5pct_100x50"));
    assert!(!README.contains("diff/dense_100x50"));

    // Every 120x40 row quoted in README's Benchmark Suite must match the retained JSONL.
    assert!(
        PAIRED_JSONL.contains(r#""size":"120x40","pattern":"spinner_tick""#)
            && PAIRED_JSONL.contains(r#""certified_ns":{"p50":90.7"#)
    );
    assert!(
        PAIRED_JSONL.contains(r#""size":"120x40","pattern":"overmarked_chrome""#)
            && PAIRED_JSONL.contains(r#""certified_ns":{"p50":251.4"#)
    );
    assert!(
        PAIRED_JSONL.contains(r#""size":"120x40","pattern":"scattered_5pct""#)
            && PAIRED_JSONL.contains(r#""certified_ns":{"p50":1978.5"#)
            && PAIRED_JSONL.contains(r#""full_ns":{"p50":7507.8"#)
    );
    assert!(
        PAIRED_JSONL.contains(r#""size":"120x40","pattern":"dense_50pct""#)
            && PAIRED_JSONL.contains(r#""full_ns":{"p50":8219.1"#)
    );
    assert!(
        PAIRED_JSONL.contains(r#""size":"120x40","pattern":"full_100pct""#)
            && PAIRED_JSONL.contains(r#""full_ns":{"p50":12134.5"#)
    );

    // The README Benchmark Suite block is rendered by `scripts/render_perf_readme.py`
    // using the refreshed `opt-level = 3` measurements (commit 3984f55e, bd-gy2jc).
    const RENDER_PERF_README: &str = include_str!("../../../scripts/render_perf_readme.py");
    for expected in [
        "<!-- perf:begin -->",
        "<!-- perf:end -->",
        "docs/perf/baseline_2026-10-19.md",
        "docs/perf/regression_report_2026-10-19.jsonl",
        "diff_paths_paired (certified, spinner_tick 120x40)      p50: [69.4 ns]   throughput: [69.2 Gcells/s]",
        "diff_paths_paired (certified, overmarked_chrome 120x40) p50: [201.7 ns]  throughput: [23.8 Gcells/s]",
        "diff_paths_paired (certified, scattered_5pct 120x40)    p50: [950.8 ns]  throughput: [5.05 Gcells/s]",
        "diff/sparse_5pct/compute/120x40  (full scan)            p50: [2.24 µs]   throughput: [2.14 Gcells/s]",
        "diff/heavy_50pct/compute/120x40  (full scan)            p50: [3.32 µs]   throughput: [1.45 Gcells/s]",
        "diff/full_100pct/compute/120x40  (full scan)            p50: [5.29 µs]   throughput: [907 Mcells/s]",
    ] {
        assert!(
            README.contains(expected),
            "README Benchmark Suite missing expected line: {expected}"
        );
        if expected.starts_with("diff") {
            assert!(
                RENDER_PERF_README.contains(expected),
                "scripts/render_perf_readme.py missing expected paired row: {expected}"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// docs/one-writer-rule.md compiled & verbatim-pinned snippets (bd-hv1k5.10)
// ---------------------------------------------------------------------------

const ONE_WRITER_RULE: &str = include_str!("../../../docs/one-writer-rule.md");

fn assert_in_one_writer_rule(regions: &[&str]) {
    let text = regions
        .iter()
        .map(|r| snippet(r))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert!(
        ONE_WRITER_RULE.contains(&text),
        "docs/one-writer-rule.md drifted from compiled snippet {regions:?}; expected verbatim:\n\
         ```rust\n{text}\n```"
    );
}

#[test]
fn one_writer_rule_snippets_compile_and_match_doc() {
    {
        // README-SNIPPET: one_writer_cmd_log
        use ftui::Cmd;

        fn route_model_logs(count: usize) -> Cmd<()> {
            Cmd::batch(vec![
                // Safe by default: strips escape sequences and control characters
                Cmd::log(format!("Loaded {count} items")),
                // Semi-trusted: keeps bounded SGR colors, strips cursor/OSC escapes
                Cmd::log_sgr_only("\x1b[32mOK\x1b[0m build succeeded"),
            ])
        }
        // README-SNIPPET-END: one_writer_cmd_log
        let _cmd = route_model_logs(3);
    }

    {
        // README-SNIPPET: one_writer_log_sink
        use std::io::Write;

        use ftui::runtime::LogSink;
        use ftui::{ScreenMode, TerminalCapabilities, TerminalWriter, UiAnchor};

        fn write_via_log_sink(count: usize) -> std::io::Result<Vec<u8>> {
            let mut writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 4 },
                UiAnchor::Bottom,
                TerminalCapabilities::basic(),
            );
            {
                let mut log = LogSink::new(&mut writer);
                writeln!(log, "Starting process...")?;
                writeln!(log, "Loaded {count} items")?;
                log.flush()?;
            }
            writer
                .into_inner()
                .ok_or_else(|| std::io::Error::other("writer already taken"))
        }
        // README-SNIPPET-END: one_writer_log_sink
        let out = write_via_log_sink(5).expect("write_via_log_sink");
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Loaded 5 items"));
    }

    {
        // README-SNIPPET: one_writer_process_pty
        use ftui::runtime::process_subscription::{ProcessEvent, ProcessSubscription};
        use ftui::{Cmd, Subscription};

        #[derive(Debug)]
        enum BuildMsg {
            Process(ProcessEvent),
        }

        fn build_subscriptions() -> Vec<Box<dyn Subscription<BuildMsg>>> {
            vec![Box::new(
                ProcessSubscription::new("cargo", BuildMsg::Process)
                    .args(["build", "--color=always"])
                    .pty(true),
            )]
        }

        fn handle_build_event(event: ProcessEvent) -> Cmd<BuildMsg> {
            match event {
                // Preserve SGR colors from a trusted build tool while stripping cursor/OSC escapes
                ProcessEvent::Stdout(line) | ProcessEvent::Stderr(line) => Cmd::log_sgr_only(line),
                ProcessEvent::Exited(code) => Cmd::log(format!("cargo exited with {code}")),
                _ => Cmd::none(),
            }
        }
        // README-SNIPPET-END: one_writer_process_pty
        let subs = build_subscriptions();
        assert_eq!(subs.len(), 1);
        let BuildMsg::Process(ev) = BuildMsg::Process(ProcessEvent::Exited(0));
        let _cmd = handle_build_event(ev);
    }

    {
        // README-SNIPPET: one_writer_sanitize_modes
        use ftui::{ScreenMode, TerminalCapabilities, TerminalWriter, UiAnchor};

        fn write_log_modes(
            untrusted_llm_output: &str,
            colored_tool_output: &str,
            trusted_ansi_stream: &str,
        ) -> std::io::Result<()> {
            let mut writer = TerminalWriter::new(
                Vec::new(),
                ScreenMode::Inline { ui_height: 4 },
                UiAnchor::Bottom,
                TerminalCapabilities::basic(),
            );

            // Safe by default: strips all escape sequences
            writer.write_log(untrusted_llm_output)?;

            // Semi-trusted: keeps SGR colors, strips cursor/title/OSC escapes, resets each line
            writer.write_log_sgr_only(colored_tool_output)?;

            // Trusted only: explicit raw passthrough
            writer.write_log_raw(trusted_ansi_stream)?;
            Ok(())
        }
        // README-SNIPPET-END: one_writer_sanitize_modes
        write_log_modes("hello\x1b[2J", "\x1b[32mok\x1b[0m", "\x1b[1mraw\x1b[0m")
            .expect("write_log_modes");
    }

    assert_in_one_writer_rule(&["one_writer_cmd_log"]);
    assert_in_one_writer_rule(&["one_writer_log_sink"]);
    assert_in_one_writer_rule(&["one_writer_process_pty"]);
    assert_in_one_writer_rule(&["one_writer_sanitize_modes"]);

    // Guard against uncompiled Rust code blocks sneaking into docs/one-writer-rule.md:
    // 4 blocks above + 1 feature-gated `stdio-capture` block verified below.
    let rust_blocks = ONE_WRITER_RULE.matches("```rust\n").count();
    assert_eq!(
        rust_blocks, 5,
        "docs/one-writer-rule.md must have exactly 5 compiled Rust code blocks"
    );
}

#[cfg(feature = "stdio-capture")]
#[test]
fn one_writer_rule_stdio_capture_snippet_compiles_and_matches_doc() {
    // README-SNIPPET: one_writer_stdio_capture
    use ftui::runtime::stdio_capture::StdioCapture;

    fn capture_with_macro() -> std::io::Result<String> {
        let capture = StdioCapture::install().map_err(std::io::Error::other)?;

        // Routed through the bounded global capture channel instead of raw stdout
        ftui::runtime::ftui_println!("status: ready");
        ftui::runtime::ftui_eprintln!("warning: low disk");

        let mut sink = Vec::new();
        capture.drain(&mut sink)?;
        Ok(String::from_utf8_lossy(&sink).into_owned())
    }
    // README-SNIPPET-END: one_writer_stdio_capture

    let captured = capture_with_macro().expect("capture_with_macro");
    assert!(captured.contains("status: ready"));
    assert!(captured.contains("warning: low disk"));
    assert_in_one_writer_rule(&["one_writer_stdio_capture"]);
}
