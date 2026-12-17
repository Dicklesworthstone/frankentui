#![forbid(unsafe_code)]

//! FrankenTUI public facade crate.
//!
//! # Role in FrankenTUI
//! This crate is the user-facing entry point for the ecosystem. It re-exports
//! the most commonly used types from the internal crates (core/render/layout/
//! runtime/widgets/style/text/extras) so application code does not need to wire
//! each crate individually.
//!
//! # What belongs here
//! - Stable public surface area (re-exports).
//! - Minimal glue and convenience APIs.
//! - A lightweight prelude for day-to-day use.
//! - The reusable `agent_shell` model that backs the canonical child-session
//!   example and streaming demo on native targets with the `runtime` feature.
//!
//! # How it fits in the system
//! - Input layer: provided by `ftui-core`
//! - Runtime loop: provided by `ftui-runtime`
//! - Render kernel: provided by `ftui-render`
//! - Layout, text, style, and widgets: provided by their respective crates
//! - This crate ties them together for application authors.
//!
//! If you only depend on one crate in your application, it should be `ftui`.

#![cfg_attr(
    all(
        feature = "runtime",
        any(all(feature = "native-backend", unix), feature = "crossterm")
    ),
    doc = concat!(
        "\n# Minimal inline application\n\n",
        "Run this example with `cargo run -p ftui --example minimal_inline`. ",
        "It requires a terminal; the documentation test checks compilation.\n\n",
        "```no_run\n",
        include_str!("../examples/minimal_inline.rs"),
        "\n```\n"
    )
)]

/// Shared native inline child-session model, configuration, and messages.
#[cfg(all(feature = "runtime", not(target_arch = "wasm32")))]
pub mod agent_shell;
pub mod error;

// --- Core re-exports -------------------------------------------------------

pub use ftui_core::animation;
pub use ftui_core::cursor::{CursorManager, CursorSaveStrategy};
pub use ftui_core::cx::{Cx, CxController, CxError, LabClock};
pub use ftui_core::event::{
    ClipboardEvent, ClipboardSource, Event, ImeEvent, KeyCode, KeyEvent, KeyEventKind, Modifiers,
    MouseButton, MouseEvent, MouseEventKind, PasteEvent, TerminalResponse,
};
pub use ftui_core::event_coalescer::EventCoalescer;
pub use ftui_core::gesture::{GestureConfig, GestureRecognizer};
pub use ftui_core::osc52::ClipboardSelection;
pub use ftui_core::semantic_event::{SemanticEvent, SwipeDirection};
pub use ftui_core::terminal_capabilities::{ColorDepth, TerminalCapabilities};
#[cfg(all(not(target_arch = "wasm32"), feature = "crossterm"))]
pub use ftui_core::terminal_session::{SessionOptions, TerminalSession};

// --- Render re-exports -----------------------------------------------------

pub use ftui_render::budget::DegradationLevel;
pub use ftui_render::buffer::Buffer;
pub use ftui_render::cell::{Cell, CellAttrs, PackedRgba};
pub use ftui_render::diff::BufferDiff;
pub use ftui_render::frame::{Frame, HitData, HitGrid, HitId, HitRegion, TextDirection};
pub use ftui_render::glyph_presenter::{
    CellMetrics, GlyphCellRasterizer, GlyphCellSpan, GlyphCoverageMask, GlyphDegradationStats,
    GlyphFontEpoch, GlyphFontId, GlyphFontProvider, GlyphMaskProvider, GlyphPlaceholderReason,
    GlyphRasterError, GlyphShaper, GlyphSurface, ShapedCellGlyph, ShapedGlyphKey, cluster_is_rtl,
    default_placeholder_mask,
};
pub use ftui_render::grapheme_pool::GraphemePool;
pub use ftui_render::link_registry::LinkRegistry;
pub use ftui_render::presenter::Presenter;
pub use ftui_render::sanitize::{SanitizeMode, Text};

// --- Style re-exports ------------------------------------------------------

pub use ftui_style::{
    AdaptiveColor, Ansi16, Color, ColorCache, MonoColor, ResolvedTheme, Rgb, Style, StyleFlags,
    StyleId, StyleSheet, TablePresetId, TableTheme, Theme, ThemeBuilder,
};

// --- Accessibility re-exports ----------------------------------------------

#[cfg(unix)]
pub use ftui_a11y::UnixA11yBridgeClient;
pub use ftui_a11y::{
    A11Y_BRIDGE_SCHEMA_VERSION, A11yAction, A11yActionOutcome, A11yActionRequest,
    A11yBridgeChannel, A11yBridgeClientHandle, A11yBridgeConfig, A11yBridgeEndpoint,
    A11yBridgeErrorCode, A11yBridgeLimits, A11yBridgeStats, AccessibilityPreferences, Accessible,
};

// --- Runtime re-exports (feature-gated for wasm32 compatibility) ----------

#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "runtime",
    feature = "crossterm"
))]
pub use ftui_runtime::CrosstermEventSource;
#[cfg(all(
    not(target_arch = "wasm32"),
    feature = "runtime",
    any(all(feature = "native-backend", unix), feature = "crossterm")
))]
pub use ftui_runtime::DefaultProgram;
#[cfg(feature = "runtime")]
pub use ftui_runtime::{
    A11yTree, AccessibilityFrame, App, Backend, BackendClock, BackendEventSource, BackendFeatures,
    BackendPresenter, CancellationSource, CancellationToken, Cmd, DEFAULT_BACKEND,
    EffectQueueConfig, FileEvent, FileWatcher, HeadlessEventSource, InlineAutoRemeasureConfig,
    InputMacro, Locale, LocaleContext, LocaleOverride, MacroPlayer, MacroRecorder, Model,
    MouseCapturePolicy, NO_BACKEND_MESSAGE, NativeGlyphPresenter, PredictiveConfig,
    ProcessSubscription, Program, ProgramConfig, ProgramSimulator, ResizeBehavior, RetryPolicy,
    RuntimeDiffConfig, ScreenMode, ScreenReaderAnnouncement, ScreenReaderPolicy, Subscription,
    SubscriptionSender, TaskSpec, TerminalPresenter, TerminalWriter, TickDecision, TickStrategy,
    TickStrategyKind, UiAnchor, current_locale, detect_system_locale, file_watcher, set_locale,
    tick_every,
};
#[cfg(all(feature = "runtime", feature = "render-thread"))]
pub use ftui_runtime::{OutMsg, RenderThread, RenderThreadPresenter};
#[cfg(all(feature = "runtime", feature = "native-backend", unix))]
pub use ftui_runtime::{TtyBackend, TtySessionOptions};

// --- Widget traits ----------------------------------------------------------

pub use ftui_widgets::{FrameExt, StatefulWidget, Widget};

// --- Errors ---------------------------------------------------------------

pub use error::{
    DegradationAction, Error, LayoutError, ProtocolError, RenderError, Result, TerminalError,
    WidgetError,
};

// --- Prelude --------------------------------------------------------------

pub mod prelude {
    #[cfg(all(not(target_arch = "wasm32"), feature = "crossterm"))]
    pub use crate::TerminalSession;
    pub use crate::core::geometry::Rect;
    pub use crate::core::keybinding::{
        Chord, ContextId, Dispatch, KeyCombo, KeyDispatcher, KeyMap, Priority,
    };
    pub use crate::{
        AccessibilityPreferences, Buffer, Cx, CxController, CxError, Error, Event, Frame, FrameExt,
        GestureConfig, GestureRecognizer, KeyCode, KeyEvent, LabClock, Modifiers, Result,
        SemanticEvent, StatefulWidget, Style, SwipeDirection, TablePresetId, TableTheme,
        TextDirection, Theme, Widget,
    };

    #[cfg(feature = "runtime")]
    pub use crate::{
        A11yTree, App, Cmd, FileEvent, Locale, LocaleContext, Model, PredictiveConfig,
        ProgramConfig, ResizeBehavior, ScreenMode, ScreenReaderPolicy, Subscription,
        TerminalWriter, TickDecision, TickStrategy, TickStrategyKind, UiAnchor, file_watcher,
        tick_every,
    };

    pub use crate::{a11y, core, i18n, layout, pane, render, style, text, widgets};

    #[cfg(feature = "extras")]
    pub use crate::extras;
    #[cfg(feature = "runtime")]
    pub use crate::runtime;
}

pub use ftui_a11y as a11y;
pub use ftui_core as core;
#[cfg(feature = "extras")]
pub use ftui_extras as extras;
pub use ftui_i18n as i18n;
pub use ftui_layout as layout;
pub use ftui_render as render;
#[cfg(feature = "runtime")]
pub use ftui_runtime as runtime;
pub use ftui_style as style;
pub use ftui_text as text;
pub use ftui_widgets as widgets;

// --- Pane workspace surface (stable) --------------------------------------

/// Curated, single-import entry point for the FrankenTUI pane workspace
/// system (split-tree, drag/resize, docking, keyboard, persistence).
///
/// This module is the **stable public surface** for panes. Everything
/// re-exported directly under `ftui::pane` is covered by the stability
/// contract in `docs/api/pane-stability-contract.md`: the canonical pane
/// model, semantic interaction contract, structural operations, snap/dock
/// affordances, accessibility/command vocabulary, and versioned persistence.
///
/// # Tiers
/// - **Stable** (`ftui::pane::*`): the day-to-day API. Breaking changes follow
///   the deprecation policy in the stability contract and bump the relevant
///   schema-version constant (`PANE_TREE_SCHEMA_VERSION`,
///   `PANE_SEMANTIC_INPUT_EVENT_SCHEMA_VERSION`).
/// - **Keyboard host adapter** (`ftui::pane::keyboard`, requires the `runtime`
///   feature): the terminal keyboard controller, focus ring, and key hints.
/// - **Advanced** (`ftui::pane::advanced`): performance/execution tuning
///   internals (memory strategy, retention, execution policy, assumption
///   monitors). These are **not** part of the stability guarantee and may
///   change between minor releases as the perf substrate evolves.
///
/// The full, uncurated layout surface remains reachable via
/// [`crate::layout`] for advanced or experimental use.
pub mod pane {
    pub use ftui_layout::pane::*;
    pub use ftui_layout::pane_command::*;
    pub use ftui_layout::pane_persistent::*;

    /// Performance/execution tuning internals for panes.
    ///
    /// **Not** part of the stable surface: these types describe the adaptive
    /// memory/retention/execution substrate and its assumption monitors, and
    /// may change between minor releases. Applications should treat the
    /// defaults as a black box unless they are explicitly tuning perf.
    pub mod advanced {
        pub use ftui_layout::pane_execution::*;
        pub use ftui_layout::pane_memory::*;
        pub use ftui_layout::pane_monitors::*;
        pub use ftui_layout::pane_retention::*;
    }

    /// Terminal keyboard host adapter for panes (requires the `runtime`
    /// feature): the keyboard controller, focus-ring rendering, key hints,
    /// and the `KeyEvent -> PaneCommand` mapping.
    #[cfg(feature = "runtime")]
    pub mod keyboard {
        pub use ftui_runtime::pane_keymap::*;
    }

    /// The most common pane types for day-to-day use.
    ///
    /// `use ftui::pane::prelude::*;` brings the split-tree, structural
    /// operations, the semantic interaction event/machine, and the keyboard
    /// command vocabulary into scope.
    pub mod prelude {
        pub use ftui_layout::pane::{
            PaneConstraints, PaneDragResizeMachine, PaneId, PaneLayout, PaneOperation,
            PaneOperationOutcome, PaneSemanticInputEvent, PaneTransaction, PaneTree, SplitAxis,
        };
        pub use ftui_layout::pane_command::PaneCommand;
        pub use ftui_layout::pane_persistent::VersionedPaneTree;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_from_io() {
        let io_err = std::io::Error::new(std::io::ErrorKind::NotFound, "file missing");
        let err: Error = Error::from(io_err);
        match &err {
            Error::Io(e) => assert_eq!(e.kind(), std::io::ErrorKind::NotFound),
            _ => panic!("expected Io variant"),
        }
    }

    #[test]
    fn error_terminal_display() {
        let err: Error = TerminalError::SessionSetup("something broke".into()).into();
        assert!(format!("{err}").contains("something broke"));
    }

    #[test]
    fn error_io_display() {
        let io_err = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
        let err = Error::Io(io_err);
        assert!(format!("{err}").contains("access denied"));
    }

    #[test]
    fn error_debug() {
        let err: Error = TerminalError::MissingCapability("test").into();
        let debug = format!("{err:?}");
        assert!(debug.contains("Terminal"));
    }

    #[test]
    fn error_is_std_error() {
        let err: Error = TerminalError::MissingCapability("msg").into();
        let _: &dyn std::error::Error = &err;
    }

    #[test]
    fn result_type_alias_works() {
        fn returns_ok() -> Result<i32> {
            Ok(42)
        }
        assert_eq!(returns_ok().unwrap(), 42);

        let err: Result<i32> = Err(TerminalError::SessionSetup("fail".into()).into());
        assert!(err.is_err());
    }

    #[test]
    #[cfg(feature = "runtime")]
    fn prelude_re_exports_core_types() {
        // Verify key types are accessible via prelude
        use crate::prelude::*;
        let _mode = ScreenMode::Inline { ui_height: 10 };
    }

    #[test]
    fn pane_surface_is_reachable_via_facade() {
        // Stable surface: the canonical model + schema versions resolve through
        // `ftui::pane` without reaching into `ftui::layout` internals.
        use crate::pane::{PANE_TREE_SCHEMA_VERSION, PaneTree};
        let tree = PaneTree::singleton("root");
        assert!(tree.validate().is_ok());
        // The serialization-contract constant is reachable via the facade.
        let _schema: u16 = PANE_TREE_SCHEMA_VERSION;
    }

    #[test]
    fn pane_prelude_brings_common_types_into_scope() {
        use crate::pane::prelude::*;
        // Construction + the keyboard command vocabulary are both in scope.
        let _tree = PaneTree::singleton("root");
        let _axis = SplitAxis::Horizontal;
        let _versioned = VersionedPaneTree::singleton("root");
        // PaneCommand is part of the prelude; ensure the type name resolves.
        fn _takes_command(_c: PaneCommand) {}
    }

    #[test]
    fn pane_advanced_tier_is_segregated() {
        // Advanced perf knobs live under `pane::advanced`, not the stable root.
        use crate::pane::advanced::PaneExecutionPolicy;
        let _ = std::mem::size_of::<PaneExecutionPolicy>();
    }

    #[test]
    fn accessibility_preferences_and_extras_are_reachable_via_facade() {
        let prefs = crate::AccessibilityPreferences::none();
        assert!(!prefs.reduced_motion);
        assert!(!prefs.high_contrast);

        #[cfg(feature = "extras")]
        {
            // Verify `ftui::extras` and `ftui::prelude::extras` re-export `ftui-extras`
            // without requiring any specific optional `ftui-extras` sub-feature.
            #[allow(unused_imports)]
            use crate::extras as _root_extras;
            #[allow(unused_imports)]
            use crate::prelude::extras as _prelude_extras;
        }
    }

    #[test]
    fn i18n_and_a11y_are_reachable_via_facade_and_prelude() {
        use crate::prelude::{AccessibilityPreferences, a11y, i18n};
        let prefs = AccessibilityPreferences::none();
        assert!(!prefs.forced_colors);
        let _role = a11y::node::A11yRole::Button;
        let catalog = i18n::StringCatalog::new();
        assert!(catalog.locales().is_empty());
    }

    #[test]
    fn animation_module_is_reachable_via_facade() {
        use crate::animation::{Animation, Fade, Spring, Timeline};
        use std::time::Duration;

        let mut fade = Fade::new(Duration::from_millis(100));
        fade.tick(Duration::from_millis(50));
        assert!((fade.value() - 0.5).abs() < 0.01);

        let mut spring = Spring::new(0.0, 1.0);
        spring.advance(Duration::from_millis(16));
        assert!(spring.position() > 0.0);

        let tl = Timeline::new();
        assert_eq!(tl.event_count(), 0);

        let _cfg: crate::prelude::GestureConfig = crate::GestureConfig::default();
        let _rec = crate::prelude::GestureRecognizer::new(_cfg);
        let _dir = crate::prelude::SwipeDirection::Left;
        let _ev = crate::prelude::SemanticEvent::DragCancel;

        // Verify newly added top-level facade re-exports resolve cleanly.
        let _hit_id = crate::HitId::new(1);
        let _hit_reg = crate::HitRegion::Content;
        let _hit_grid = crate::HitGrid::new(4, 2);
        let _deg = crate::DegradationLevel::Full;
        fn _assert_types(
            _: Option<crate::ImeEvent>,
            _: Option<crate::HitData>,
            _: Option<&dyn crate::Accessible>,
        ) {
        }
        #[cfg(feature = "runtime")]
        {
            let _src = crate::CancellationSource::new();
            let _tok: crate::CancellationToken = _src.token();
            let _policy = crate::MouseCapturePolicy::Auto;
            let _retry = crate::RetryPolicy::no_retry();
            let rec_macro = crate::MacroRecorder::new("test");
            let recorded: crate::InputMacro = rec_macro.finish();
            let _player = crate::MacroPlayer::new(&recorded);
            fn _assert_runtime_types<M: crate::Model>(
                _: Option<crate::ProcessSubscription<crate::Event>>,
                _: Option<crate::ProgramSimulator<M>>,
            ) {
            }
        }
    }
}
