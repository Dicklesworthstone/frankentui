#![forbid(unsafe_code)]

//! Screen modules for the demo showcase.
//!
//! Each screen implements the [`Screen`] trait and can be navigated to via the
//! tab bar or number keys.

pub mod accessibility_panel;
pub mod action_timeline;
pub mod advanced_features;
pub mod advanced_text_editor;
pub mod async_tasks;
pub mod code_explorer;
pub mod command_palette_lab;
pub mod dashboard;
pub mod data_viz;
pub mod determinism_lab;
pub mod drag_drop;
pub mod explainability_cockpit;
pub mod file_browser;
pub mod form_validation;
pub mod forms_input;
pub mod hyperlink_playground;
pub mod i18n_demo;
pub mod inline_mode_story;
pub mod intrinsic_sizing;
pub mod kanban_board;
pub mod layout_inspector;
pub mod layout_lab;
pub mod log_search;
pub mod macro_recorder;
pub mod markdown_live_editor;
pub mod markdown_rich_text;
#[cfg(feature = "screen-mermaid")]
pub mod mermaid_mega_showcase;
#[cfg(feature = "screen-mermaid")]
pub mod mermaid_showcase;
pub mod mouse_playground;
pub mod notifications;
pub mod performance;
pub mod performance_hud;
pub mod quake;
pub mod responsive_demo;
pub mod shakespeare;
pub mod snapshot_player;
pub mod table_theme_gallery;
pub mod terminal_capabilities;
pub mod theme_studio;
pub mod virtualized_search;
pub mod visual_effects;
pub mod voi_overlay;
pub mod widget_builder;
pub mod widget_gallery;

use std::sync::OnceLock;

use ftui_core::event::{Event, KeyCode, KeyEvent};
use ftui_core::geometry::Rect;
use ftui_extras::forms::{Form, FormField};
use ftui_render::frame::Frame;
use ftui_runtime::Cmd;

use crate::app::ScreenId;

/// High-level IA categories for the demo showcase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScreenCategory {
    Tour,
    Core,
    Visuals,
    Interaction,
    Text,
    Systems,
}

impl ScreenCategory {
    pub const ALL: &'static [ScreenCategory] = &[
        ScreenCategory::Tour,
        ScreenCategory::Core,
        ScreenCategory::Visuals,
        ScreenCategory::Interaction,
        ScreenCategory::Text,
        ScreenCategory::Systems,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            ScreenCategory::Tour => "Tour",
            ScreenCategory::Core => "Core",
            ScreenCategory::Visuals => "Visuals",
            ScreenCategory::Interaction => "Interaction",
            ScreenCategory::Text => "Text",
            ScreenCategory::Systems => "Systems",
        }
    }

    pub const fn short_label(self) -> &'static str {
        match self {
            ScreenCategory::Tour => "Tour",
            ScreenCategory::Core => "Core",
            ScreenCategory::Visuals => "Visuals",
            ScreenCategory::Interaction => "Interact",
            ScreenCategory::Text => "Text",
            ScreenCategory::Systems => "Systems",
        }
    }
}

/// Registry metadata describing a demo screen.
#[derive(Debug, Clone, Copy)]
pub struct ScreenMeta {
    pub id: ScreenId,
    pub title: &'static str,
    pub short_label: &'static str,
    /// Stable machine-readable identifier used for palette action IDs and
    /// navigation. Must be unique, lowercase, and use underscores. Changing a
    /// title no longer breaks navigation because the slug is the canonical key.
    pub slug: &'static str,
    pub category: ScreenCategory,
    pub palette_tags: &'static [&'static str],
    pub blurb: &'static str,
    pub default_hotkey: Option<&'static str>,
    pub tour_step_hint: Option<&'static str>,
}

/// Screen Registry: single source of truth for screen ordering + metadata.
pub const SCREEN_REGISTRY: &[ScreenMeta] = &[
    ScreenMeta {
        id: ScreenId::GuidedTour,
        title: "Guided Tour",
        short_label: "Tour",
        slug: "guided_tour",
        category: ScreenCategory::Tour,
        palette_tags: &["tour", "storyboard", "autoplay"],
        blurb: "Cinematic auto-play tour across key screens.",
        default_hotkey: Some("1"),
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::Dashboard,
        title: "Dashboard",
        short_label: "Dash",
        slug: "dashboard",
        category: ScreenCategory::Tour,
        palette_tags: &["overview", "tour", "widgets"],
        blurb: "Cinematic overview of key features and live tiles.",
        default_hotkey: Some("2"),
        tour_step_hint: Some("Start here"),
    },
    ScreenMeta {
        id: ScreenId::Shakespeare,
        title: "Shakespeare",
        short_label: "Shakes",
        slug: "shakespeare",
        category: ScreenCategory::Text,
        palette_tags: &["search", "text", "highlight"],
        blurb: "Live search over Shakespeare with animated highlights.",
        default_hotkey: Some("3"),
        tour_step_hint: Some("Live search + highlights"),
    },
    ScreenMeta {
        id: ScreenId::CodeExplorer,
        title: "Code Explorer",
        short_label: "Code",
        slug: "code_explorer",
        category: ScreenCategory::Text,
        palette_tags: &["code", "explorer", "syntax"],
        blurb: "Code browser with pane routing and syntax preview.",
        default_hotkey: Some("4"),
        tour_step_hint: Some("Live code + syntax"),
    },
    ScreenMeta {
        id: ScreenId::WidgetGallery,
        title: "Widget Gallery",
        short_label: "Widgets",
        slug: "widget_gallery",
        category: ScreenCategory::Core,
        palette_tags: &["widgets", "catalog", "layout"],
        blurb: "Library of core widgets in a compact gallery.",
        default_hotkey: Some("5"),
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::LayoutLab,
        title: "Layout Lab",
        short_label: "Layout",
        slug: "layout_lab",
        category: ScreenCategory::Interaction,
        palette_tags: &["layout", "pane", "docking", "reflow", "spring", "timeline"],
        blurb: "Constraint lab + interactive pane studio (drag, resize, dock, undo/redo).",
        default_hotkey: Some("6"),
        tour_step_hint: Some("Organic pane reflow"),
    },
    ScreenMeta {
        id: ScreenId::FormsInput,
        title: "Forms & Input",
        short_label: "Forms",
        slug: "forms_input",
        category: ScreenCategory::Interaction,
        palette_tags: &["forms", "input", "controls"],
        blurb: "Form fields, validation cues, and input widgets.",
        default_hotkey: Some("7"),
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::DataViz,
        title: "Data Viz",
        short_label: "DataViz",
        slug: "data_viz",
        category: ScreenCategory::Visuals,
        palette_tags: &["charts", "graphs", "visuals"],
        blurb: "Dense charts and small-multiple visualizations.",
        default_hotkey: Some("8"),
        tour_step_hint: Some("Dense charts + metrics"),
    },
    ScreenMeta {
        id: ScreenId::FileBrowser,
        title: "File Browser",
        short_label: "Files",
        slug: "file_browser",
        category: ScreenCategory::Interaction,
        palette_tags: &["files", "tree", "navigation"],
        blurb: "File tree with previews and pane routing.",
        default_hotkey: Some("9"),
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::AdvancedFeatures,
        title: "Advanced",
        short_label: "Adv",
        slug: "advanced_features",
        category: ScreenCategory::Core,
        palette_tags: &["advanced", "widgets", "patterns"],
        blurb: "Advanced widget patterns and composite layouts.",
        default_hotkey: Some("0"),
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::TableThemeGallery,
        title: "Table Theme Gallery",
        short_label: "Tables",
        slug: "table_theme_gallery",
        category: ScreenCategory::Visuals,
        palette_tags: &["tables", "theme", "presets"],
        blurb: "Preset gallery for TableTheme across widget + markdown tables.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::TerminalCapabilities,
        title: "Terminal Capabilities",
        short_label: "Caps",
        slug: "terminal_capabilities",
        category: ScreenCategory::Systems,
        palette_tags: &["terminal", "capabilities", "compat"],
        blurb: "Terminal capability detection and feature matrix.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::MacroRecorder,
        title: "Macro Recorder",
        short_label: "Macro",
        slug: "macro_recorder",
        category: ScreenCategory::Interaction,
        palette_tags: &["macro", "record", "replay"],
        blurb: "Record, edit, and replay input macros.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::Performance,
        title: "Performance",
        short_label: "Perf",
        slug: "performance",
        category: ScreenCategory::Systems,
        palette_tags: &["performance", "metrics", "budget"],
        blurb: "Render performance metrics and budgets.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::MarkdownRichText,
        title: "Markdown",
        short_label: "MD",
        slug: "markdown_rich_text",
        category: ScreenCategory::Text,
        palette_tags: &["markdown", "render", "text"],
        blurb: "Markdown rendering with styling and layout.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::MermaidShowcase,
        title: "Mermaid Showcase",
        short_label: "Mermaid",
        slug: "mermaid_showcase",
        category: ScreenCategory::Visuals,
        palette_tags: &[
            "mermaid",
            "diagram",
            "render",
            "layout",
            "diagnostics",
            "controls",
            "minimap",
        ],
        blurb: "Interactive Mermaid diagrams with layout diagnostics and live controls.",
        default_hotkey: None,
        tour_step_hint: Some("Mermaid engine"),
    },
    ScreenMeta {
        id: ScreenId::MermaidMegaShowcase,
        title: "Mermaid Mega Showcase",
        short_label: "MermaidMega",
        slug: "mermaid_mega_showcase",
        category: ScreenCategory::Visuals,
        palette_tags: &[
            "mermaid",
            "diagram",
            "interactive",
            "mega",
            "lab",
            "performance",
            "debug",
        ],
        blurb: "Comprehensive Mermaid diagram lab with performance knobs and diagnostics.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::VisualEffects,
        title: "Visual Effects",
        short_label: "VFX",
        slug: "visual_effects",
        category: ScreenCategory::Visuals,
        palette_tags: &["effects", "particles", "animation"],
        blurb: "High-performance visual effects playground.",
        default_hotkey: None,
        tour_step_hint: Some("Braille plasma + FX"),
    },
    ScreenMeta {
        id: ScreenId::ResponsiveDemo,
        title: "Responsive Layout",
        short_label: "Resp",
        slug: "responsive_demo",
        category: ScreenCategory::Core,
        palette_tags: &["responsive", "layout", "breakpoints"],
        blurb: "Responsive layout behavior across sizes.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::LogSearch,
        title: "Log Search",
        short_label: "Logs",
        slug: "log_search",
        category: ScreenCategory::Text,
        palette_tags: &["logs", "search", "filter"],
        blurb: "Search and filter logs with live updates.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::Notifications,
        title: "Notifications",
        short_label: "Notify",
        slug: "notifications",
        category: ScreenCategory::Interaction,
        palette_tags: &["notifications", "toast", "alerts"],
        blurb: "Toast notifications and transient UI patterns.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::ActionTimeline,
        title: "Action Timeline",
        short_label: "Timeline",
        slug: "action_timeline",
        category: ScreenCategory::Systems,
        palette_tags: &["timeline", "events", "audit"],
        blurb: "Event stream and action timeline viewer.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::IntrinsicSizing,
        title: "Intrinsic Sizing",
        short_label: "Sizing",
        slug: "intrinsic_sizing",
        category: ScreenCategory::Core,
        palette_tags: &["layout", "intrinsic", "measure"],
        blurb: "Intrinsic sizing and content measurement.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::LayoutInspector,
        title: "Layout Inspector",
        short_label: "Inspect",
        slug: "layout_inspector",
        category: ScreenCategory::Core,
        palette_tags: &["layout", "inspector", "constraints"],
        blurb: "Constraint solver visual inspector.",
        default_hotkey: None,
        tour_step_hint: Some("Layout solver visual"),
    },
    ScreenMeta {
        id: ScreenId::AdvancedTextEditor,
        title: "Advanced Text Editor",
        short_label: "Editor",
        slug: "advanced_text_editor",
        category: ScreenCategory::Text,
        palette_tags: &["editor", "text", "search"],
        blurb: "Advanced multi-line editor with search.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::MousePlayground,
        title: "Mouse Playground",
        short_label: "Mouse",
        slug: "mouse_playground",
        category: ScreenCategory::Interaction,
        palette_tags: &["mouse", "hit-test", "interaction"],
        blurb: "Mouse and hit-test interactions.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::FormValidation,
        title: "Form Validation",
        short_label: "Validate",
        slug: "form_validation",
        category: ScreenCategory::Interaction,
        palette_tags: &["validation", "forms", "errors"],
        blurb: "Form validation states and error cues.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::VirtualizedSearch,
        title: "Virtualized Search",
        short_label: "VirtSearch",
        slug: "virtualized_search",
        category: ScreenCategory::Systems,
        palette_tags: &["virtualized", "list", "performance"],
        blurb: "Virtualized list with fast search.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::AsyncTasks,
        title: "Async Tasks",
        short_label: "Tasks",
        slug: "async_tasks",
        category: ScreenCategory::Systems,
        palette_tags: &["async", "jobs", "queue"],
        blurb: "Async tasks and job queue visualization.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::ThemeStudio,
        title: "Theme Studio",
        short_label: "Themes",
        slug: "theme_studio",
        category: ScreenCategory::Visuals,
        palette_tags: &["theme", "colors", "design"],
        blurb: "Live theme and palette studio.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::SnapshotPlayer,
        title: "Time-Travel Studio",
        short_label: "TimeTravel",
        slug: "snapshot_player",
        category: ScreenCategory::Visuals,
        palette_tags: &["replay", "snapshot", "diff"],
        blurb: "Time-travel snapshots with replay controls.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::PerformanceHud,
        title: "Performance Challenge",
        short_label: "PerfChal",
        slug: "performance_hud",
        category: ScreenCategory::Systems,
        palette_tags: &["performance", "budget", "degradation", "stress", "tiers"],
        blurb: "Stress harness for degradation tiers and budget recovery.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::ExplainabilityCockpit,
        title: "Explainability Cockpit",
        short_label: "Explain",
        slug: "explainability_cockpit",
        category: ScreenCategory::Systems,
        palette_tags: &["evidence", "bayes", "bocpd", "budget", "diff"],
        blurb: "Diff, resize, and budget evidence in one cockpit.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::I18nDemo,
        title: "i18n Stress Lab",
        short_label: "i18n",
        slug: "i18n_demo",
        category: ScreenCategory::Text,
        palette_tags: &["i18n", "unicode", "width"],
        blurb: "International text and width edge cases.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::VoiOverlay,
        title: "VOI Overlay",
        short_label: "VOI",
        slug: "voi_overlay",
        category: ScreenCategory::Systems,
        palette_tags: &["voi", "bayes", "overlay"],
        blurb: "Value-of-information overlay and evidence.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::InlineModeStory,
        title: "Inline Mode",
        short_label: "Inline",
        slug: "inline_mode_story",
        category: ScreenCategory::Tour,
        palette_tags: &["inline", "scrollback", "chrome"],
        blurb: "Inline mode story and scrollback preservation.",
        default_hotkey: None,
        tour_step_hint: Some("Inline mode value"),
    },
    ScreenMeta {
        id: ScreenId::AccessibilityPanel,
        title: "Accessibility",
        short_label: "A11y",
        slug: "accessibility_panel",
        category: ScreenCategory::Systems,
        palette_tags: &["a11y", "accessibility", "contrast"],
        blurb: "Accessibility settings and telemetry.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::WidgetBuilder,
        title: "Widget Builder",
        short_label: "Builder",
        slug: "widget_builder",
        category: ScreenCategory::Core,
        palette_tags: &["widgets", "builder", "sandbox"],
        blurb: "Interactive widget builder sandbox.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::CommandPaletteLab,
        title: "Command Palette Evidence Lab",
        short_label: "Palette",
        slug: "command_palette_lab",
        category: ScreenCategory::Interaction,
        palette_tags: &["command", "palette", "ranking"],
        blurb: "Command palette ranking with evidence details.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::DeterminismLab,
        title: "Determinism Lab",
        short_label: "Determinism",
        slug: "determinism_lab",
        category: ScreenCategory::Systems,
        palette_tags: &["determinism", "checksum", "replay"],
        blurb: "Checksum equivalence and determinism checks.",
        default_hotkey: None,
        tour_step_hint: Some("Checksum proof"),
    },
    ScreenMeta {
        id: ScreenId::HyperlinkPlayground,
        title: "Hyperlink Playground",
        short_label: "Links",
        slug: "hyperlink_playground",
        category: ScreenCategory::Interaction,
        palette_tags: &["links", "osc8", "hit-test"],
        blurb: "OSC-8 hyperlink playground and hit regions.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::KanbanBoard,
        title: "Kanban Board",
        short_label: "Kanban",
        slug: "kanban_board",
        category: ScreenCategory::Interaction,
        palette_tags: &["kanban", "drag", "drop", "hit"],
        blurb: "Interactive Kanban board with drag-drop task management.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::MarkdownLiveEditor,
        title: "Live Markdown Editor",
        short_label: "MD Live",
        slug: "markdown_live_editor",
        category: ScreenCategory::Text,
        palette_tags: &["editor", "preview", "markdown", "search", "diff"],
        blurb: "Split-pane editor with live Markdown preview, search, and diff mode.",
        default_hotkey: None,
        tour_step_hint: None,
    },
    ScreenMeta {
        id: ScreenId::DragDrop,
        title: "Drag & Drop Lab",
        short_label: "DragDrop",
        slug: "drag_drop",
        category: ScreenCategory::Interaction,
        palette_tags: &["drag", "drop", "sortable", "keyboard", "accessibility"],
        blurb: "Sortable and cross-container drag/drop interactions with keyboard parity.",
        default_hotkey: None,
        tour_step_hint: Some("Drag + drop interactions"),
    },
    ScreenMeta {
        id: ScreenId::QuakeEasterEgg,
        title: "Quake E1M1 (Easter Egg)",
        short_label: "Quake",
        slug: "quake_easter_egg",
        category: ScreenCategory::Visuals,
        palette_tags: &["quake", "3d", "easter-egg", "braille", "renderer"],
        blurb: "Retro Quake E1M1 renderer as the final easter-egg screen.",
        default_hotkey: None,
        tour_step_hint: Some("Final easter egg"),
    },
];

/// Return the filtered registry (ordered), excluding feature-gated screens.
pub fn screen_registry() -> &'static [ScreenMeta] {
    // When all screen features are enabled, use the full const array directly.
    #[cfg(feature = "screen-mermaid")]
    {
        SCREEN_REGISTRY
    }
    // Otherwise, lazily build a filtered registry that omits unavailable screens.
    #[cfg(not(feature = "screen-mermaid"))]
    {
        static FILTERED: OnceLock<Vec<ScreenMeta>> = OnceLock::new();
        FILTERED
            .get_or_init(|| {
                SCREEN_REGISTRY
                    .iter()
                    .filter(|meta| {
                        !matches!(
                            meta.id,
                            ScreenId::MermaidShowcase | ScreenId::MermaidMegaShowcase
                        )
                    })
                    .copied()
                    .collect()
            })
            .as_slice()
    }
}

/// Lazily computed ordered screen IDs (derived from the filtered registry).
pub fn screen_ids() -> &'static [ScreenId] {
    static IDS: OnceLock<Vec<ScreenId>> = OnceLock::new();
    IDS.get_or_init(|| screen_registry().iter().map(|meta| meta.id).collect())
}

/// Lookup a screen by ID in the registry.
pub fn screen_meta(id: ScreenId) -> &'static ScreenMeta {
    SCREEN_REGISTRY
        .iter()
        .find(|meta| meta.id == id)
        .unwrap_or(&SCREEN_REGISTRY[0])
}

/// Convenience: category for a screen.
pub fn screen_category(id: ScreenId) -> ScreenCategory {
    screen_meta(id).category
}

/// Convenience: title for a screen.
pub fn screen_title(id: ScreenId) -> &'static str {
    screen_meta(id).title
}

/// Convenience: stable slug for a screen.
pub fn screen_slug(id: ScreenId) -> &'static str {
    screen_meta(id).slug
}

/// Lookup a screen by its stable slug.
pub fn screen_by_slug(slug: &str) -> Option<&'static ScreenMeta> {
    SCREEN_REGISTRY.iter().find(|meta| meta.slug == slug)
}

/// Convenience: short label for tabs.
pub fn screen_tab_label(id: ScreenId) -> &'static str {
    screen_meta(id).short_label
}

/// Index of a screen in the filtered registry.
pub fn screen_index(id: ScreenId) -> usize {
    screen_registry()
        .iter()
        .position(|meta| meta.id == id)
        .unwrap_or(0)
}

/// Iterate screens in a given category, preserving registry order.
pub fn screens_in_category(category: ScreenCategory) -> impl Iterator<Item = &'static ScreenMeta> {
    screen_registry()
        .iter()
        .filter(move |meta| meta.category == category)
}

/// Count screens in a given category.
pub fn screen_count_in_category(category: ScreenCategory) -> usize {
    screens_in_category(category).count()
}

/// Next screen in registry order (wraps).
pub fn next_screen(current: ScreenId) -> ScreenId {
    let ids = screen_ids();
    if ids.is_empty() {
        return current;
    }
    let idx = screen_index(current);
    ids[(idx + 1) % ids.len()]
}

/// Previous screen in registry order (wraps).
pub fn prev_screen(current: ScreenId) -> ScreenId {
    let ids = screen_ids();
    if ids.is_empty() {
        return current;
    }
    let idx = screen_index(current);
    let prev = (idx + ids.len() - 1) % ids.len();
    ids[prev]
}

/// Next category in IA order (wraps).
pub fn next_category(category: ScreenCategory) -> ScreenCategory {
    let idx = ScreenCategory::ALL
        .iter()
        .position(|c| *c == category)
        .unwrap_or(0);
    ScreenCategory::ALL[(idx + 1) % ScreenCategory::ALL.len()]
}

/// Previous category in IA order (wraps).
pub fn prev_category(category: ScreenCategory) -> ScreenCategory {
    let idx = ScreenCategory::ALL
        .iter()
        .position(|c| *c == category)
        .unwrap_or(0);
    let prev = (idx + ScreenCategory::ALL.len() - 1) % ScreenCategory::ALL.len();
    ScreenCategory::ALL[prev]
}

/// First screen in a category (if any).
pub fn first_in_category(category: ScreenCategory) -> Option<ScreenId> {
    screens_in_category(category).next().map(|meta| meta.id)
}

/// Next screen within the same category (wraps).
pub fn next_in_category(current: ScreenId) -> ScreenId {
    let category = screen_category(current);
    let ids: Vec<ScreenId> = screens_in_category(category).map(|meta| meta.id).collect();
    if ids.is_empty() {
        return current;
    }
    let idx = ids.iter().position(|id| *id == current).unwrap_or(0);
    ids[(idx + 1) % ids.len()]
}

/// Previous screen within the same category (wraps).
pub fn prev_in_category(current: ScreenId) -> ScreenId {
    let category = screen_category(current);
    let ids: Vec<ScreenId> = screens_in_category(category).map(|meta| meta.id).collect();
    if ids.is_empty() {
        return current;
    }
    let idx = ids.iter().position(|id| *id == current).unwrap_or(0);
    let prev = (idx + ids.len() - 1) % ids.len();
    ids[prev]
}

/// A help entry describing a keybinding.
pub struct HelpEntry {
    /// Key label (e.g. "Tab", "Ctrl+F").
    pub key: &'static str,
    /// Description of what the key does.
    pub action: &'static str,
}

/// Trait for demo screens.
///
/// Each screen manages its own state, handles its own messages, and renders
/// into the content area provided by the main layout.
pub trait Screen {
    /// Message type for this screen (will be wrapped by the top-level Msg enum).
    type Message: Send + 'static;

    /// Handle a screen-specific event, returning a command.
    fn update(&mut self, event: &Event) -> Cmd<Self::Message>;

    /// Render the screen into the given area.
    fn view(&self, frame: &mut Frame, area: Rect);

    /// Return keybindings specific to this screen for the help overlay.
    fn keybindings(&self) -> Vec<HelpEntry> {
        vec![]
    }

    /// Whether this screen is currently accepting text input (e.g. a focused
    /// text field or editor). When `true`, single-character global shortcuts
    /// (q, ?, m, 0-9, A, H, L) are suppressed so keystrokes reach the screen
    /// instead.
    fn consumes_text_input(&self) -> bool {
        false
    }

    /// Whether this plain key belongs to this screen's current controls.
    ///
    /// The app takes a digit, `m`, and capital `A`, `H` and `L` as global
    /// shortcuts before any screen sees them, so a screen that binds one must
    /// claim it here or its binding never fires. This suppresses only the
    /// matching global shortcut; `q`, `?`, Tab and the other globals remain.
    fn consumes_key(&self, _key: char) -> bool {
        false
    }

    /// Whether this screen can undo.
    fn can_undo(&self) -> bool {
        false
    }

    /// Whether this screen can redo.
    fn can_redo(&self) -> bool {
        false
    }

    /// Description of the next undo action, if any.
    fn next_undo_description(&self) -> Option<&str> {
        None
    }

    /// Handle an undo request. Return true if the screen owns undo handling.
    fn undo(&mut self) -> bool {
        false
    }

    /// Handle a redo request. Return true if the screen owns redo handling.
    fn redo(&mut self) -> bool {
        false
    }

    /// Called on each application tick (100ms interval) with the global tick count.
    fn tick(&mut self, _tick_count: u64) {}

    /// Title shown in the tab bar.
    fn title(&self) -> &'static str;

    /// Short name for tab display (max ~12 chars).
    fn tab_label(&self) -> &'static str {
        self.title()
    }
}

/// Arrow keys for an extras `Form` in the showcase: Up/Down move between
/// fields and Left/Right change a value.
///
/// The form spends Up/Down on a Number, Select or Radio value and relies on
/// Tab to leave one, but the app keeps Tab for switching screens, so keyboard
/// focus stuck on the first such field in either direction. This rewrites
/// Up/Down there to the form's Shift+Tab/Tab, and Left/Right on a Radio,
/// which has none of its own, to Up/Down. Other events pass through (`None`).
pub(crate) fn form_arrow_keys(form: &Form, focused: usize, event: &Event) -> Option<Event> {
    let Event::Key(key) = event else {
        return None;
    };
    if form.is_disabled(focused) {
        return None;
    }
    let code = match (form.field(focused)?, key.code) {
        (
            FormField::Number { .. } | FormField::Select { .. } | FormField::Radio { .. },
            KeyCode::Up,
        ) => KeyCode::BackTab,
        (
            FormField::Number { .. } | FormField::Select { .. } | FormField::Radio { .. },
            KeyCode::Down,
        ) => KeyCode::Tab,
        (FormField::Radio { .. }, KeyCode::Left) => KeyCode::Up,
        (FormField::Radio { .. }, KeyCode::Right) => KeyCode::Down,
        _ => return None,
    };
    Some(Event::Key(KeyEvent { code, ..*key }))
}

/// Unicode NFKC-normalized, case-folded search with an ASCII fast path.
///
/// Treats composed/decomposed Unicode forms (`"cafe\u{0301}"` vs `"caf\u{00e9}"`),
/// compatibility forms, and non-ASCII case variants (`"Übung"` vs `"übung"`) as equal
/// while keeping pure ASCII queries on the fast SIMD-friendly byte path.
pub fn search_unicode_case_insensitive(
    haystack: &str,
    needle: &str,
) -> Vec<ftui_text::search::SearchResult> {
    if needle.is_empty() {
        return Vec::new();
    }
    if haystack.is_ascii() && needle.is_ascii() {
        return ftui_text::search::search_ascii_case_insensitive(haystack, needle);
    }
    ftui_text::search::search_with_policy(
        haystack,
        needle,
        &ftui_text::search::SearchPolicy::STANDARD,
    )
    .into_iter()
    .map(|r| ftui_text::search::SearchResult { range: r.range })
    .collect()
}

/// Check if a line contains a query string (case-insensitive, Unicode NFKC-aware).
///
/// Pure ASCII lines and queries stay allocation-free (ASCII case-folding both sides);
/// non-ASCII lines or queries automatically fall back to Unicode-normalized
/// case-folded matching.
pub fn line_contains_ignore_case(line: &str, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    if !line.is_ascii() || !query.is_ascii() {
        return !search_unicode_case_insensitive(line, query).is_empty();
    }
    let line_bytes = line.as_bytes();
    let query_bytes = query.as_bytes();

    if query_bytes.len() > line_bytes.len() {
        return false;
    }

    for i in 0..=line_bytes.len() - query_bytes.len() {
        let mut match_found = true;
        for j in 0..query_bytes.len() {
            if line_bytes[i + j].to_ascii_lowercase() != query_bytes[j].to_ascii_lowercase() {
                match_found = false;
                break;
            }
        }
        if match_found {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn form_arrow_keys_move_past_values_and_pick_radio_options() {
        let key = |code| Event::Key(KeyEvent::new(code));
        let mut form = Form::new(vec![
            FormField::text("Name"),
            FormField::radio("Theme", vec!["Light".into(), "Dark".into()]),
            FormField::number("Age", 25),
        ]);
        let code = |form: &Form, focused, code| match form_arrow_keys(form, focused, &key(code)) {
            Some(Event::Key(k)) => Some(k.code),
            _ => None,
        };
        // Text fields keep their own arrows.
        assert_eq!(code(&form, 0, KeyCode::Down), None);
        assert_eq!(code(&form, 0, KeyCode::Left), None);
        assert_eq!(code(&form, 1, KeyCode::Down), Some(KeyCode::Tab));
        assert_eq!(code(&form, 1, KeyCode::Up), Some(KeyCode::BackTab));
        assert_eq!(code(&form, 1, KeyCode::Right), Some(KeyCode::Down));
        assert_eq!(code(&form, 1, KeyCode::Left), Some(KeyCode::Up));
        assert_eq!(code(&form, 2, KeyCode::Up), Some(KeyCode::BackTab));
        // Number already takes Left/Right.
        assert_eq!(code(&form, 2, KeyCode::Right), None);
        form.set_disabled(1, true);
        assert_eq!(code(&form, 1, KeyCode::Down), None);
    }

    #[test]
    fn registry_order_matches_ids() {
        let ids = screen_ids();
        let expected: Vec<ScreenId> = screen_registry().iter().map(|meta| meta.id).collect();
        assert_eq!(
            ids,
            expected.as_slice(),
            "screen id order mismatch: expected {expected:?}, got {ids:?}"
        );
    }

    #[test]
    fn screen_meta_roundtrip_matches_registry() {
        for meta in SCREEN_REGISTRY {
            let resolved = screen_meta(meta.id);
            assert_eq!(
                resolved.id, meta.id,
                "screen_meta id mismatch for {:?}",
                meta.id
            );
            assert_eq!(
                resolved.category, meta.category,
                "screen_meta category mismatch for {:?}",
                meta.id
            );
            assert_eq!(
                resolved.title, meta.title,
                "screen_meta title mismatch for {:?}",
                meta.id
            );
        }
    }

    #[test]
    fn screen_index_matches_registry_position() {
        for (idx, meta) in screen_registry().iter().enumerate() {
            let actual = screen_index(meta.id);
            assert_eq!(
                actual, idx,
                "screen_index mismatch for {:?}: expected {idx}, got {actual}",
                meta.id
            );
        }
    }

    #[test]
    fn category_counts_match_iter() {
        for category in ScreenCategory::ALL {
            let expected = screens_in_category(*category).count();
            let actual = screen_count_in_category(*category);
            assert_eq!(
                actual, expected,
                "category count mismatch for {category:?}: expected {expected}, got {actual}"
            );
        }
    }

    #[test]
    fn first_in_category_matches_registry() {
        for category in ScreenCategory::ALL {
            let expected = SCREEN_REGISTRY
                .iter()
                .find(|meta| meta.category == *category)
                .map(|meta| meta.id);
            let actual = first_in_category(*category);
            assert_eq!(
                actual, expected,
                "first_in_category mismatch for {category:?}: expected {expected:?}, got {actual:?}"
            );
        }
    }

    #[test]
    fn line_contains_ignore_case_matches() {
        assert!(line_contains_ignore_case("HelloWorld", "world"));
        assert!(line_contains_ignore_case("HelloWorld", "hel"));
        assert!(line_contains_ignore_case("HelloWorld", ""));
        assert!(!line_contains_ignore_case("HelloWorld", "nope"));
        assert!(!line_contains_ignore_case("Hi", "longer"));
    }

    #[test]
    fn registry_matches_screen_list() {
        let registry = screen_registry();
        assert_eq!(registry.len(), screen_ids().len());
        assert_eq!(screen_ids().len(), registry.len());
        for &id in screen_ids() {
            assert!(
                registry.iter().any(|meta| meta.id == id),
                "missing screen in registry: {id:?}"
            );
        }
    }

    #[test]
    fn registry_has_unique_slugs() {
        for (idx, meta) in SCREEN_REGISTRY.iter().enumerate() {
            let duplicates = SCREEN_REGISTRY
                .iter()
                .enumerate()
                .filter(|(i, other)| *i != idx && other.slug == meta.slug)
                .count();
            assert_eq!(
                duplicates,
                0,
                "duplicate slug in registry: {slug:?} (screen {id:?})",
                slug = meta.slug,
                id = meta.id
            );
        }
    }

    #[test]
    fn registry_hotkeys_are_unique() {
        let with_hotkeys: Vec<_> = SCREEN_REGISTRY
            .iter()
            .filter_map(|meta| meta.default_hotkey.map(|hk| (hk, meta.id)))
            .collect();
        for (idx, (hk, id)) in with_hotkeys.iter().enumerate() {
            let duplicates = with_hotkeys
                .iter()
                .enumerate()
                .filter(|(i, (other_hk, _))| *i != idx && other_hk == hk)
                .count();
            assert_eq!(duplicates, 0, "duplicate hotkey {hk:?} in registry: {id:?}");
        }
    }

    #[test]
    fn slug_lookup_roundtrips() {
        for meta in SCREEN_REGISTRY {
            let found = screen_by_slug(meta.slug);
            assert!(
                found.is_some(),
                "screen_by_slug failed for slug {:?}",
                meta.slug
            );
            assert_eq!(found.unwrap().id, meta.id);
        }
    }

    #[test]
    fn registry_has_unique_ids() {
        for (idx, meta) in SCREEN_REGISTRY.iter().enumerate() {
            let duplicates = SCREEN_REGISTRY
                .iter()
                .enumerate()
                .filter(|(i, other)| *i != idx && other.id == meta.id)
                .count();
            assert_eq!(
                duplicates,
                0,
                "duplicate id in registry: {id:?}",
                id = meta.id
            );
        }
    }

    #[test]
    fn registry_next_prev_wrap() {
        let ids = screen_ids();
        assert!(!ids.is_empty());
        let first = ids[0];
        let last = ids[ids.len() - 1];
        assert_eq!(next_screen(last), first);
        assert_eq!(prev_screen(first), last);
    }

    #[test]
    fn category_next_prev_wrap() {
        let first_cat = ScreenCategory::ALL[0];
        let last_cat = ScreenCategory::ALL[ScreenCategory::ALL.len() - 1];
        assert_eq!(next_category(last_cat), first_cat);
        assert_eq!(prev_category(first_cat), last_cat);
    }

    #[test]
    fn category_screen_wraps() {
        let category = ScreenCategory::Tour;
        let first = first_in_category(category).expect("tour category has at least one screen");
        let last = screens_in_category(category)
            .last()
            .expect("tour category has at least one screen")
            .id;
        assert_eq!(next_in_category(last), first);
        assert_eq!(prev_in_category(first), last);
    }
}
