#![forbid(unsafe_code)]

//! Toast widget for displaying transient notifications.
//!
//! A toast is a non-blocking notification that appears temporarily and
//! can be dismissed automatically or manually. Toasts support:
//!
//! - Multiple positions (corners and center top/bottom)
//! - Automatic dismissal with configurable duration
//! - Icons for different message types (success, error, warning, info)
//! - Semantic styling that integrates with the theme system
//!
//! # Example
//!
//! ```ignore
//! let toast = Toast::new("File saved successfully")
//!     .icon(ToastIcon::Success)
//!     .position(ToastPosition::TopRight)
//!     .duration(Duration::from_secs(3));
//! ```

use std::cell::{Cell as StdCell, RefCell};
use web_time::{Duration, Instant};

use crate::{Widget, clear_text_area};
use ftui_a11y::node::{A11yNodeInfo, A11yRole, LiveRegion};
use ftui_core::event::{MouseButton, MouseEvent, MouseEventKind};
use ftui_core::geometry::Rect;
use ftui_render::cell::Cell;
use ftui_render::frame::{Frame, HitId, HitRegion};
use ftui_style::Style;
use ftui_text::display_width;

/// Unique identifier for a toast notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ToastId(pub u64);

impl ToastId {
    /// Create a new toast ID.
    pub fn new(id: u64) -> Self {
        Self(id)
    }
}

/// Position where the toast should be displayed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastPosition {
    /// Top-left corner.
    TopLeft,
    /// Top center.
    TopCenter,
    /// Top-right corner.
    #[default]
    TopRight,
    /// Bottom-left corner.
    BottomLeft,
    /// Bottom center.
    BottomCenter,
    /// Bottom-right corner.
    BottomRight,
}

impl ToastPosition {
    /// Calculate the toast's top-left position within a terminal area.
    ///
    /// Returns `(x, y)` for the toast's origin given its dimensions.
    pub fn calculate_position(
        self,
        terminal_width: u16,
        terminal_height: u16,
        toast_width: u16,
        toast_height: u16,
        margin: u16,
    ) -> (u16, u16) {
        let x = match self {
            Self::TopLeft | Self::BottomLeft => margin,
            Self::TopCenter | Self::BottomCenter => terminal_width.saturating_sub(toast_width) / 2,
            Self::TopRight | Self::BottomRight => terminal_width
                .saturating_sub(toast_width)
                .saturating_sub(margin),
        };

        let y = match self {
            Self::TopLeft | Self::TopCenter | Self::TopRight => margin,
            Self::BottomLeft | Self::BottomCenter | Self::BottomRight => terminal_height
                .saturating_sub(toast_height)
                .saturating_sub(margin),
        };

        (x, y)
    }
}

/// Icon displayed in the toast to indicate message type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastIcon {
    /// Success indicator (checkmark).
    Success,
    /// Error indicator (X mark).
    Error,
    /// Warning indicator (exclamation).
    Warning,
    /// Information indicator (i).
    #[default]
    Info,
    /// Custom single character.
    Custom(char),
}

impl ToastIcon {
    /// Get the display character for this icon.
    pub fn as_char(self) -> char {
        match self {
            Self::Success => '\u{2713}', // ✓
            Self::Error => '\u{2717}',   // ✗
            Self::Warning => '!',
            Self::Info => 'i',
            Self::Custom(c) => c,
        }
    }

    /// Get the fallback ASCII character for degraded rendering.
    pub fn as_ascii(self) -> char {
        match self {
            Self::Success => '+',
            Self::Error => 'x',
            Self::Warning => '!',
            Self::Info => 'i',
            Self::Custom(c) if c.is_ascii() => c,
            Self::Custom(_) => '*',
        }
    }
}

/// Visual style variant for the toast.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastStyle {
    /// Success style (typically green).
    Success,
    /// Error style (typically red).
    Error,
    /// Warning style (typically yellow/orange).
    Warning,
    /// Informational style (typically blue).
    #[default]
    Info,
    /// Neutral style (no semantic coloring).
    Neutral,
}

// ============================================================================
// Animation Types
// ============================================================================

/// Animation phase for toast lifecycle.
///
/// Toasts progress through these phases: Entering → Visible → Exiting → Hidden.
/// The animation system tracks progress within each phase.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastAnimationPhase {
    /// Toast is animating in (slide/fade entrance).
    Entering,
    /// Toast is fully visible (no animation).
    #[default]
    Visible,
    /// Toast is animating out (slide/fade exit).
    Exiting,
    /// Toast has completed exit animation.
    Hidden,
}

/// Entrance animation type.
///
/// Determines how the toast appears on screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastEntranceAnimation {
    /// Slide in from the top edge.
    SlideFromTop,
    /// Slide in from the right edge.
    #[default]
    SlideFromRight,
    /// Slide in from the bottom edge.
    SlideFromBottom,
    /// Slide in from the left edge.
    SlideFromLeft,
    /// Fade in (opacity transition).
    FadeIn,
    /// No animation (instant appear).
    None,
}

impl ToastEntranceAnimation {
    fn offset_from_dimension(value: u16) -> i16 {
        i16::try_from(value).unwrap_or(i16::MAX)
    }

    /// Get the initial offset for this entrance animation.
    ///
    /// Returns (dx, dy) offset in cells from the final position.
    pub fn initial_offset(self, toast_width: u16, toast_height: u16) -> (i16, i16) {
        let width_offset = Self::offset_from_dimension(toast_width);
        let height_offset = Self::offset_from_dimension(toast_height);
        match self {
            Self::SlideFromTop => (0, -height_offset),
            Self::SlideFromRight => (width_offset, 0),
            Self::SlideFromBottom => (0, height_offset),
            Self::SlideFromLeft => (-width_offset, 0),
            Self::FadeIn | Self::None => (0, 0),
        }
    }

    /// Calculate the offset at a given progress (0.0 to 1.0).
    ///
    /// Progress of 0.0 = initial offset, 1.0 = no offset.
    pub fn offset_at_progress(
        self,
        progress: f64,
        toast_width: u16,
        toast_height: u16,
    ) -> (i16, i16) {
        let (dx, dy) = self.initial_offset(toast_width, toast_height);
        let inv_progress = 1.0 - progress.clamp(0.0, 1.0);
        (
            (dx as f64 * inv_progress).round() as i16,
            (dy as f64 * inv_progress).round() as i16,
        )
    }

    /// Check if this animation affects position (vs. just opacity).
    pub fn affects_position(self) -> bool {
        !matches!(self, Self::FadeIn | Self::None)
    }
}

/// Exit animation type.
///
/// Determines how the toast disappears from screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ToastExitAnimation {
    /// Fade out (opacity transition).
    #[default]
    FadeOut,
    /// Slide out in the reverse of entrance direction.
    SlideOut,
    /// Slide out to the specified edge.
    SlideToTop,
    SlideToRight,
    SlideToBottom,
    SlideToLeft,
    /// No animation (instant disappear).
    None,
}

impl ToastExitAnimation {
    /// Get the final offset for this exit animation.
    ///
    /// Returns (dx, dy) offset in cells from the starting position.
    pub fn final_offset(
        self,
        toast_width: u16,
        toast_height: u16,
        entrance: ToastEntranceAnimation,
    ) -> (i16, i16) {
        let width_offset = ToastEntranceAnimation::offset_from_dimension(toast_width);
        let height_offset = ToastEntranceAnimation::offset_from_dimension(toast_height);
        match self {
            Self::SlideOut => {
                // Reverse of entrance direction
                let (dx, dy) = entrance.initial_offset(toast_width, toast_height);
                (-dx, -dy)
            }
            Self::SlideToTop => (0, -height_offset),
            Self::SlideToRight => (width_offset, 0),
            Self::SlideToBottom => (0, height_offset),
            Self::SlideToLeft => (-width_offset, 0),
            Self::FadeOut | Self::None => (0, 0),
        }
    }

    /// Calculate the offset at a given progress (0.0 to 1.0).
    ///
    /// Progress of 0.0 = no offset, 1.0 = final offset.
    pub fn offset_at_progress(
        self,
        progress: f64,
        toast_width: u16,
        toast_height: u16,
        entrance: ToastEntranceAnimation,
    ) -> (i16, i16) {
        let (dx, dy) = self.final_offset(toast_width, toast_height, entrance);
        let p = progress.clamp(0.0, 1.0);
        (
            (dx as f64 * p).round() as i16,
            (dy as f64 * p).round() as i16,
        )
    }

    /// Check if this animation affects position (vs. just opacity).
    pub fn affects_position(self) -> bool {
        !matches!(self, Self::FadeOut | Self::None)
    }
}

/// Easing function for animations.
///
/// Simplified subset of easing curves for toast animations.
/// For the full set, see `ftui_extras::text_effects::Easing`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum ToastEasing {
    /// Linear interpolation.
    Linear,
    /// Smooth ease-out (decelerating).
    #[default]
    EaseOut,
    /// Smooth ease-in (accelerating).
    EaseIn,
    /// Smooth S-curve.
    EaseInOut,
    /// Bouncy effect.
    Bounce,
}

impl ToastEasing {
    /// Apply the easing function to a progress value (0.0 to 1.0).
    pub fn apply(self, t: f64) -> f64 {
        let t = t.clamp(0.0, 1.0);
        match self {
            Self::Linear => t,
            Self::EaseOut => {
                let inv = 1.0 - t;
                1.0 - inv * inv * inv
            }
            Self::EaseIn => t * t * t,
            Self::EaseInOut => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    let inv = -2.0 * t + 2.0;
                    1.0 - inv * inv * inv / 2.0
                }
            }
            Self::Bounce => {
                let n1 = 7.5625;
                let d1 = 2.75;
                let mut t = t;
                if t < 1.0 / d1 {
                    n1 * t * t
                } else if t < 2.0 / d1 {
                    t -= 1.5 / d1;
                    n1 * t * t + 0.75
                } else if t < 2.5 / d1 {
                    t -= 2.25 / d1;
                    n1 * t * t + 0.9375
                } else {
                    t -= 2.625 / d1;
                    n1 * t * t + 0.984375
                }
            }
        }
    }
}

/// Animation configuration for a toast.
#[derive(Debug, Clone)]
pub struct ToastAnimationConfig {
    /// Entrance animation type.
    pub entrance: ToastEntranceAnimation,
    /// Exit animation type.
    pub exit: ToastExitAnimation,
    /// Duration of entrance animation.
    pub entrance_duration: Duration,
    /// Duration of exit animation.
    pub exit_duration: Duration,
    /// Easing function for entrance.
    pub entrance_easing: ToastEasing,
    /// Easing function for exit.
    pub exit_easing: ToastEasing,
    /// Whether to respect reduced-motion preference.
    pub respect_reduced_motion: bool,
}

impl Default for ToastAnimationConfig {
    fn default() -> Self {
        Self {
            entrance: ToastEntranceAnimation::default(),
            exit: ToastExitAnimation::default(),
            entrance_duration: Duration::from_millis(200),
            exit_duration: Duration::from_millis(150),
            entrance_easing: ToastEasing::EaseOut,
            exit_easing: ToastEasing::EaseIn,
            respect_reduced_motion: true,
        }
    }
}

impl ToastAnimationConfig {
    /// Create a config with no animations.
    pub fn none() -> Self {
        Self {
            entrance: ToastEntranceAnimation::None,
            exit: ToastExitAnimation::None,
            entrance_duration: Duration::ZERO,
            exit_duration: Duration::ZERO,
            ..Default::default()
        }
    }

    /// Check if animations are effectively disabled.
    pub fn is_disabled(&self) -> bool {
        matches!(self.entrance, ToastEntranceAnimation::None)
            && matches!(self.exit, ToastExitAnimation::None)
    }
}

/// Tracks the animation state for a toast.
#[derive(Debug, Clone)]
pub struct ToastAnimationState {
    /// Current animation phase.
    pub phase: ToastAnimationPhase,
    /// When the current phase started.
    pub phase_started: Instant,
    /// Whether reduced motion is active.
    pub reduced_motion: bool,
}

impl Default for ToastAnimationState {
    fn default() -> Self {
        Self {
            phase: ToastAnimationPhase::Entering,
            phase_started: Instant::now(),
            reduced_motion: false,
        }
    }
}

impl ToastAnimationState {
    /// Create a new animation state starting in the Entering phase.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a state with reduced motion enabled (skips to Visible).
    pub fn with_reduced_motion() -> Self {
        Self {
            phase: ToastAnimationPhase::Visible,
            phase_started: Instant::now(),
            reduced_motion: true,
        }
    }

    /// Get the progress within the current phase (0.0 to 1.0).
    pub fn progress(&self, phase_duration: Duration) -> f64 {
        if phase_duration.is_zero() {
            return 1.0;
        }
        let elapsed = self.phase_started.elapsed();
        (elapsed.as_secs_f64() / phase_duration.as_secs_f64()).min(1.0)
    }

    /// Transition to the next phase.
    pub fn transition_to(&mut self, phase: ToastAnimationPhase) {
        self.phase = phase;
        self.phase_started = Instant::now();
    }

    /// Start the exit animation.
    pub fn start_exit(&mut self) {
        if self.reduced_motion {
            self.transition_to(ToastAnimationPhase::Hidden);
        } else {
            self.transition_to(ToastAnimationPhase::Exiting);
        }
    }

    /// Check if the animation has completed (Hidden phase).
    pub fn is_complete(&self) -> bool {
        self.phase == ToastAnimationPhase::Hidden
    }

    /// Update the animation state based on elapsed time.
    ///
    /// Returns true if the phase changed.
    pub fn tick(&mut self, config: &ToastAnimationConfig) -> bool {
        let prev_phase = self.phase;

        match self.phase {
            ToastAnimationPhase::Entering => {
                let duration = if self.reduced_motion {
                    Duration::ZERO
                } else {
                    config.entrance_duration
                };
                if self.progress(duration) >= 1.0 {
                    self.transition_to(ToastAnimationPhase::Visible);
                }
            }
            ToastAnimationPhase::Exiting => {
                let duration = if self.reduced_motion {
                    Duration::ZERO
                } else {
                    config.exit_duration
                };
                if self.progress(duration) >= 1.0 {
                    self.transition_to(ToastAnimationPhase::Hidden);
                }
            }
            ToastAnimationPhase::Visible | ToastAnimationPhase::Hidden => {}
        }

        self.phase != prev_phase
    }

    /// Calculate the current animation offset.
    ///
    /// Returns (dx, dy) offset to apply to the toast position.
    pub fn current_offset(
        &self,
        config: &ToastAnimationConfig,
        toast_width: u16,
        toast_height: u16,
    ) -> (i16, i16) {
        if self.reduced_motion {
            return (0, 0);
        }

        match self.phase {
            ToastAnimationPhase::Entering => {
                let raw_progress = self.progress(config.entrance_duration);
                let eased_progress = config.entrance_easing.apply(raw_progress);
                config
                    .entrance
                    .offset_at_progress(eased_progress, toast_width, toast_height)
            }
            ToastAnimationPhase::Exiting => {
                let raw_progress = self.progress(config.exit_duration);
                let eased_progress = config.exit_easing.apply(raw_progress);
                config.exit.offset_at_progress(
                    eased_progress,
                    toast_width,
                    toast_height,
                    config.entrance,
                )
            }
            ToastAnimationPhase::Visible => (0, 0),
            ToastAnimationPhase::Hidden => (0, 0),
        }
    }

    /// Calculate the current opacity (0.0 to 1.0).
    ///
    /// Used for fade animations.
    pub fn current_opacity(&self, config: &ToastAnimationConfig) -> f64 {
        if self.reduced_motion {
            return if self.phase == ToastAnimationPhase::Hidden {
                0.0
            } else {
                1.0
            };
        }

        match self.phase {
            ToastAnimationPhase::Entering => {
                if matches!(config.entrance, ToastEntranceAnimation::FadeIn) {
                    let raw_progress = self.progress(config.entrance_duration);
                    config.entrance_easing.apply(raw_progress)
                } else {
                    1.0
                }
            }
            ToastAnimationPhase::Exiting => {
                if matches!(config.exit, ToastExitAnimation::FadeOut) {
                    let raw_progress = self.progress(config.exit_duration);
                    1.0 - config.exit_easing.apply(raw_progress)
                } else {
                    1.0
                }
            }
            ToastAnimationPhase::Visible => 1.0,
            ToastAnimationPhase::Hidden => 0.0,
        }
    }
}

/// Configuration for a toast notification.
#[derive(Debug, Clone)]
pub struct ToastConfig {
    /// Position on screen.
    pub position: ToastPosition,
    /// Auto-dismiss duration. `None` means persistent until dismissed.
    pub duration: Option<Duration>,
    /// Whether the duration/persistence policy was explicitly configured by
    /// the caller instead of inherited from a queue-level default.
    pub duration_explicit: bool,
    /// Visual style variant.
    pub style_variant: ToastStyle,
    /// Maximum width in columns.
    pub max_width: u16,
    /// Margin from screen edges.
    pub margin: u16,
    /// Whether the toast can be dismissed by the user.
    pub dismissable: bool,
    /// Animation configuration.
    pub animation: ToastAnimationConfig,
}

impl Default for ToastConfig {
    fn default() -> Self {
        Self {
            position: ToastPosition::default(),
            duration: Some(Duration::from_secs(5)),
            duration_explicit: false,
            style_variant: ToastStyle::default(),
            max_width: 50,
            margin: 1,
            dismissable: true,
            animation: ToastAnimationConfig::default(),
        }
    }
}

/// Simplified key event for toast interaction handling.
///
/// This is a widget-level abstraction over terminal key events. The hosting
/// application maps its native key events to these variants before passing
/// them to `Toast::handle_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyEvent {
    /// Escape key — dismiss the toast.
    Esc,
    /// Tab key — cycle focus through action buttons.
    Tab,
    /// Enter key — invoke the focused action.
    Enter,
    /// Any other key (not consumed by the toast).
    Other,
}

/// An interactive action button displayed in a toast.
///
/// Actions allow users to respond to a toast (e.g., "Undo", "Retry", "View").
/// Each action has a display label and a unique identifier used to match
/// callbacks when the action is invoked.
///
/// # Invariants
///
/// - `label` must be non-empty after trimming whitespace.
/// - `id` must be non-empty; it serves as the stable callback key.
/// - Display width of `label` is bounded by toast `max_width` minus chrome.
///
/// # Evidence Ledger
///
/// Action focus uses a simple round-robin model: Tab advances focus index
/// modulo action count. This is deterministic and requires no scoring heuristic.
/// The decision rule is: `next_focus = (current_focus + 1) % actions.len()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToastAction {
    /// Display label for the action button (e.g., "Undo").
    pub label: String,
    /// Unique identifier for callback matching.
    pub id: String,
}

impl ToastAction {
    /// Create a new toast action.
    ///
    /// # Panics
    ///
    /// Panics in debug builds if `label` or `id` is empty after trimming.
    pub fn new(label: impl Into<String>, id: impl Into<String>) -> Self {
        let label = label.into();
        let id = id.into();
        debug_assert!(
            !label.trim().is_empty(),
            "ToastAction label must not be empty"
        );
        debug_assert!(!id.trim().is_empty(), "ToastAction id must not be empty");
        Self { label, id }
    }

    /// Display width of the action button including brackets.
    ///
    /// Rendered as `[Label]`, so width = label_width + 2 (brackets).
    pub fn display_width(&self) -> usize {
        display_width(self.label.as_str()) + 2 // [ + label + ]
    }
}

/// Result of handling a toast interaction event.
///
/// Returned by `Toast::handle_key` to indicate what happened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToastEvent {
    /// No interaction occurred (key not consumed).
    None,
    /// The toast was dismissed.
    Dismissed,
    /// An action button was invoked. Contains the action ID.
    Action(String),
    /// Focus moved between action buttons.
    FocusChanged,
}

/// Content of a toast notification.
#[derive(Debug, Clone)]
pub struct ToastContent {
    /// Main message text.
    pub message: String,
    /// Optional icon.
    pub icon: Option<ToastIcon>,
    /// Optional title.
    pub title: Option<String>,
}

impl ToastContent {
    /// Create new content with just a message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            icon: None,
            title: None,
        }
    }

    /// Set the icon.
    #[must_use]
    pub fn with_icon(mut self, icon: ToastIcon) -> Self {
        self.icon = Some(icon);
        self
    }

    /// Set the title.
    #[must_use]
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }
}

/// Internal state tracking for a toast.
#[derive(Debug, Clone)]
pub struct ToastState {
    /// When the toast was created.
    pub created_at: Instant,
    /// Whether the toast has been dismissed.
    pub dismissed: bool,
    /// Animation state.
    pub animation: ToastAnimationState,
    /// Index of the currently focused action, if any.
    pub focused_action: Option<usize>,
    /// Whether the auto-dismiss timer is paused (e.g., due to action focus).
    pub timer_paused: bool,
    /// When the timer was paused, for calculating credited time.
    pub pause_started: Option<Instant>,
    /// Total duration the timer has been paused (accumulated across multiple pauses).
    pub total_paused: Duration,
}

impl Default for ToastState {
    fn default() -> Self {
        Self {
            created_at: Instant::now(),
            dismissed: false,
            animation: ToastAnimationState::default(),
            focused_action: None,
            timer_paused: false,
            pause_started: None,
            total_paused: Duration::ZERO,
        }
    }
}

impl ToastState {
    /// Create a new state with reduced motion enabled.
    pub fn with_reduced_motion() -> Self {
        Self {
            created_at: Instant::now(),
            dismissed: false,
            animation: ToastAnimationState::with_reduced_motion(),
            focused_action: None,
            timer_paused: false,
            pause_started: None,
            total_paused: Duration::ZERO,
        }
    }
}

/// A toast notification widget.
///
/// Toasts display transient messages to the user, typically in a corner
/// of the screen. They can auto-dismiss after a duration or be manually
/// dismissed.
///
/// # Example
///
/// ```ignore
/// let toast = Toast::new("Operation completed")
///     .icon(ToastIcon::Success)
///     .position(ToastPosition::TopRight)
///     .duration(Duration::from_secs(3));
///
/// // Render the toast
/// toast.render(area, frame);
/// ```
#[derive(Debug, Clone)]
pub struct Toast {
    /// Unique identifier.
    pub id: ToastId,
    /// Toast content.
    pub content: ToastContent,
    /// Configuration.
    pub config: ToastConfig,
    /// Internal state.
    pub state: ToastState,
    /// Interactive action buttons (e.g., "Undo", "Retry").
    pub actions: Vec<ToastAction>,
    /// Base style override.
    style: Style,
    /// Icon style override.
    icon_style: Style,
    /// Title style override.
    title_style: Style,
    /// Style for action buttons.
    action_style: Style,
    /// Style for the focused action button.
    action_focus_style: Style,
    /// Optional hit ID for registering toast body and action button hit regions.
    hit_id: Option<HitId>,
    /// Last rendered toast bounds for mouse hit-testing.
    last_area: StdCell<Rect>,
    /// Last rendered bounds for each action button, indexed by `actions` position.
    action_rects: RefCell<Vec<Rect>>,
}

impl Toast {
    /// Create a new toast with the given message.
    pub fn new(message: impl Into<String>) -> Self {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = ToastId::new(NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed));

        Self {
            id,
            content: ToastContent::new(message),
            config: ToastConfig::default(),
            state: ToastState::default(),
            actions: Vec::new(),
            style: Style::default(),
            icon_style: Style::default(),
            title_style: Style::default(),
            action_style: Style::default(),
            action_focus_style: Style::default(),
            hit_id: None,
            last_area: StdCell::new(Rect::default()),
            action_rects: RefCell::new(Vec::new()),
        }
    }

    /// Create a toast with a specific ID.
    pub fn with_id(id: ToastId, message: impl Into<String>) -> Self {
        Self {
            id,
            content: ToastContent::new(message),
            config: ToastConfig::default(),
            state: ToastState::default(),
            actions: Vec::new(),
            style: Style::default(),
            icon_style: Style::default(),
            title_style: Style::default(),
            action_style: Style::default(),
            action_focus_style: Style::default(),
            hit_id: None,
            last_area: StdCell::new(Rect::default()),
            action_rects: RefCell::new(Vec::new()),
        }
    }

    // --- Builder methods ---

    /// Set the toast icon.
    #[must_use]
    pub fn icon(mut self, icon: ToastIcon) -> Self {
        self.content.icon = Some(icon);
        self
    }

    /// Set the toast title.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.content.title = Some(title.into());
        self
    }

    /// Set the toast position.
    #[must_use]
    pub fn position(mut self, position: ToastPosition) -> Self {
        self.config.position = position;
        self
    }

    /// Set the auto-dismiss duration.
    #[must_use]
    pub fn duration(mut self, duration: Duration) -> Self {
        self.config.duration = Some(duration);
        self.config.duration_explicit = true;
        self
    }

    /// Make the toast persistent (no auto-dismiss).
    #[must_use]
    pub fn persistent(mut self) -> Self {
        self.config.duration = None;
        self.config.duration_explicit = true;
        self
    }

    /// Set the style variant.
    #[must_use]
    pub fn style_variant(mut self, variant: ToastStyle) -> Self {
        self.config.style_variant = variant;
        self
    }

    /// Set the maximum width.
    #[must_use]
    pub fn max_width(mut self, width: u16) -> Self {
        self.config.max_width = width;
        self
    }

    /// Set the margin from screen edges.
    #[must_use]
    pub fn margin(mut self, margin: u16) -> Self {
        self.config.margin = margin;
        self
    }

    /// Set whether the toast is dismissable.
    #[must_use]
    pub fn dismissable(mut self, dismissable: bool) -> Self {
        self.config.dismissable = dismissable;
        self
    }

    /// Set the base style.
    #[must_use]
    pub fn style(mut self, style: Style) -> Self {
        self.style = style;
        self
    }

    /// Set the icon style.
    #[must_use]
    pub fn with_icon_style(mut self, style: Style) -> Self {
        self.icon_style = style;
        self
    }

    /// Set the title style.
    #[must_use]
    pub fn with_title_style(mut self, style: Style) -> Self {
        self.title_style = style;
        self
    }

    // --- Animation builder methods ---

    /// Set the entrance animation.
    #[must_use]
    pub fn entrance_animation(mut self, animation: ToastEntranceAnimation) -> Self {
        self.config.animation.entrance = animation;
        self
    }

    /// Set the exit animation.
    #[must_use]
    pub fn exit_animation(mut self, animation: ToastExitAnimation) -> Self {
        self.config.animation.exit = animation;
        self
    }

    /// Set the entrance animation duration.
    #[must_use]
    pub fn entrance_duration(mut self, duration: Duration) -> Self {
        self.config.animation.entrance_duration = duration;
        self
    }

    /// Set the exit animation duration.
    #[must_use]
    pub fn exit_duration(mut self, duration: Duration) -> Self {
        self.config.animation.exit_duration = duration;
        self
    }

    /// Set the entrance easing function.
    #[must_use]
    pub fn entrance_easing(mut self, easing: ToastEasing) -> Self {
        self.config.animation.entrance_easing = easing;
        self
    }

    /// Set the exit easing function.
    #[must_use]
    pub fn exit_easing(mut self, easing: ToastEasing) -> Self {
        self.config.animation.exit_easing = easing;
        self
    }

    // --- Action builder methods ---

    /// Add a single action button to the toast.
    #[must_use]
    pub fn action(mut self, action: ToastAction) -> Self {
        self.actions.push(action);
        self
    }

    /// Set all action buttons at once.
    #[must_use]
    pub fn actions(mut self, actions: Vec<ToastAction>) -> Self {
        self.actions = actions;
        self
    }

    /// Set the style for action buttons.
    #[must_use]
    pub fn with_action_style(mut self, style: Style) -> Self {
        self.action_style = style;
        self
    }

    /// Set the style for the focused action button.
    #[must_use]
    pub fn with_action_focus_style(mut self, style: Style) -> Self {
        self.action_focus_style = style;
        self
    }

    /// Set a hit ID for registering toast body and action button hit regions (builder).
    ///
    /// When set, `render()` registers the toast body with `HitRegion::Content` (data `0`)
    /// and each visible action button with `HitRegion::Button` (data `index + 1`).
    #[must_use]
    pub fn hit_id(mut self, id: HitId) -> Self {
        self.hit_id = Some(id);
        self
    }

    /// Last rendered bounds of this toast (empty if not visible or not yet rendered).
    #[must_use]
    pub fn last_area(&self) -> Rect {
        self.last_area.get()
    }

    /// Disable all animations.
    #[must_use]
    pub fn no_animation(mut self) -> Self {
        self.config.animation = ToastAnimationConfig::none();
        self.state.animation = ToastAnimationState {
            phase: ToastAnimationPhase::Visible,
            phase_started: Instant::now(),
            reduced_motion: true,
        };
        self
    }

    /// Enable reduced motion mode (skips animations).
    #[must_use]
    pub fn reduced_motion(mut self, enabled: bool) -> Self {
        self.config.animation.respect_reduced_motion = enabled;
        if enabled {
            self.state.animation = ToastAnimationState::with_reduced_motion();
        }
        self
    }

    // --- State methods ---

    /// Check if the toast has expired based on its duration.
    ///
    /// Accounts for time spent paused (when actions are focused).
    pub fn is_expired(&self) -> bool {
        if let Some(duration) = self.config.duration {
            let wall_elapsed = self.state.created_at.elapsed();
            let effective_elapsed = wall_elapsed.saturating_sub(self.paused_duration());
            effective_elapsed >= duration
        } else {
            false
        }
    }

    /// Check if the toast should be visible.
    ///
    /// A toast is visible if it's not in the Hidden animation phase.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.state.animation.phase != ToastAnimationPhase::Hidden
    }

    /// Check if the toast is currently animating.
    pub fn is_animating(&self) -> bool {
        matches!(
            self.state.animation.phase,
            ToastAnimationPhase::Entering | ToastAnimationPhase::Exiting
        )
    }

    /// Dismiss the toast, starting exit animation.
    pub fn dismiss(&mut self) {
        if !self.state.dismissed {
            self.state.dismissed = true;
            self.state.animation.start_exit();
        }
    }

    /// Dismiss immediately without animation.
    pub fn dismiss_immediately(&mut self) {
        self.state.dismissed = true;
        self.state
            .animation
            .transition_to(ToastAnimationPhase::Hidden);
    }

    /// Update the animation state. Call this each frame.
    ///
    /// Returns true if the animation phase changed.
    pub fn tick_animation(&mut self) -> bool {
        self.state.animation.tick(&self.config.animation)
    }

    /// Get the current animation phase.
    pub fn animation_phase(&self) -> ToastAnimationPhase {
        self.state.animation.phase
    }

    /// Get the current animation offset for rendering.
    ///
    /// Returns (dx, dy) offset to apply to the position.
    pub fn animation_offset(&self) -> (i16, i16) {
        let (width, height) = self.calculate_dimensions();
        self.state
            .animation
            .current_offset(&self.config.animation, width, height)
    }

    /// Get the current opacity for rendering (0.0 to 1.0).
    pub fn animation_opacity(&self) -> f64 {
        self.state.animation.current_opacity(&self.config.animation)
    }

    /// Get the remaining time before auto-dismiss.
    ///
    /// Accounts for paused time.
    #[must_use = "use the remaining time (if any) for scheduling"]
    pub fn remaining_time(&self) -> Option<Duration> {
        self.config.duration.map(|d| {
            let wall_elapsed = self.state.created_at.elapsed();
            let effective_elapsed = wall_elapsed.saturating_sub(self.paused_duration());
            d.saturating_sub(effective_elapsed)
        })
    }

    // --- Interaction methods ---

    /// Handle a key event for toast interaction.
    ///
    /// Supported keys:
    /// - `Esc`: Dismiss the toast (if dismissable).
    /// - `Tab`: Cycle focus through action buttons (round-robin).
    /// - `Enter`: Invoke the focused action. Returns `ToastEvent::Action(id)`.
    pub fn handle_key(&mut self, key: KeyEvent) -> ToastEvent {
        if !self.is_visible() || self.state.dismissed {
            return ToastEvent::None;
        }

        match key {
            KeyEvent::Esc => {
                if self.has_focus() {
                    self.clear_focus();
                    ToastEvent::None
                } else if self.config.dismissable {
                    self.dismiss();
                    ToastEvent::Dismissed
                } else {
                    ToastEvent::None
                }
            }
            KeyEvent::Tab => {
                if self.actions.is_empty() {
                    return ToastEvent::None;
                }
                let next = match self.state.focused_action {
                    None => 0,
                    Some(i) => (i + 1) % self.actions.len(),
                };
                self.state.focused_action = Some(next);
                self.pause_timer();
                ToastEvent::FocusChanged
            }
            KeyEvent::Enter => {
                if let Some(idx) = self.state.focused_action
                    && let Some(action) = self.actions.get(idx)
                {
                    let id = action.id.clone();
                    self.dismiss();
                    return ToastEvent::Action(id);
                }
                ToastEvent::None
            }
            _ => ToastEvent::None,
        }
    }

    /// Handle a mouse event against the toast's last rendered bounds and action buttons.
    ///
    /// Left-clicking an action button invokes [`ToastEvent::Action`] and dismisses the
    /// toast; left-clicking elsewhere inside a dismissable toast body dismisses it and
    /// returns [`ToastEvent::Dismissed`].
    pub fn handle_mouse(&mut self, event: &MouseEvent) -> ToastEvent {
        if !self.is_visible() || self.state.dismissed {
            return ToastEvent::None;
        }
        if event.kind != MouseEventKind::Down(MouseButton::Left) {
            return ToastEvent::None;
        }

        let clicked_action =
            self.action_rects
                .borrow()
                .iter()
                .enumerate()
                .find_map(|(idx, rect)| {
                    (!rect.is_empty() && rect.contains(event.x, event.y)).then_some(idx)
                });
        if let Some(idx) = clicked_action
            && let Some(action) = self.actions.get(idx)
        {
            let id = action.id.clone();
            self.dismiss();
            return ToastEvent::Action(id);
        }

        let bounds = self.last_area.get();
        if !bounds.is_empty() && bounds.contains(event.x, event.y) && self.config.dismissable {
            self.dismiss();
            return ToastEvent::Dismissed;
        }

        ToastEvent::None
    }

    /// Pause the auto-dismiss timer.
    pub fn pause_timer(&mut self) {
        if !self.state.timer_paused {
            self.state.timer_paused = true;
            self.state.pause_started = Some(Instant::now());
        }
    }

    /// Resume the auto-dismiss timer.
    pub fn resume_timer(&mut self) {
        if self.state.timer_paused {
            if let Some(pause_start) = self.state.pause_started.take() {
                self.state.total_paused = self
                    .state
                    .total_paused
                    .saturating_add(pause_start.elapsed());
            }
            self.state.timer_paused = false;
        }
    }

    /// Clear action focus and resume the timer.
    pub fn clear_focus(&mut self) {
        self.state.focused_action = None;
        self.resume_timer();
    }

    /// Check whether any action is currently focused.
    pub fn has_focus(&self) -> bool {
        self.state.focused_action.is_some()
    }

    /// Get the currently focused action, if any.
    #[must_use = "use the focused action (if any)"]
    pub fn focused_action(&self) -> Option<&ToastAction> {
        self.state
            .focused_action
            .and_then(|idx| self.actions.get(idx))
    }

    fn paused_duration(&self) -> Duration {
        let mut paused = self.state.total_paused;
        if self.state.timer_paused
            && let Some(pause_start) = self.state.pause_started
        {
            paused = paused.saturating_add(pause_start.elapsed());
        }
        paused
    }

    fn accessibility_root_id(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("ftui.toast", self.id.0).hash(&mut hasher);
        hasher.finish()
    }

    fn accessibility_action_id(&self, parent: u64, index: usize) -> u64 {
        use std::hash::{Hash, Hasher};
        let action = &self.actions[index];
        let occurrence = self.actions[..index]
            .iter()
            .filter(|previous| previous.id == action.id)
            .count();
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        ("ftui.toast.action", parent, &action.id, occurrence).hash(&mut hasher);
        hasher.finish()
    }

    fn accessibility_name(&self) -> &str {
        self.content
            .title
            .as_deref()
            .unwrap_or(match self.config.style_variant {
                ToastStyle::Success => "Success notification",
                ToastStyle::Error => "Error notification",
                ToastStyle::Warning => "Warning notification",
                ToastStyle::Info => "Information notification",
                ToastStyle::Neutral => "Notification",
            })
    }

    fn accessibility_urgency(&self) -> LiveRegion {
        match self.config.style_variant {
            ToastStyle::Error => LiveRegion::Assertive,
            ToastStyle::Success | ToastStyle::Warning | ToastStyle::Info | ToastStyle::Neutral => {
                LiveRegion::Polite
            }
        }
    }

    /// Calculate the toast dimensions based on content.
    pub fn calculate_dimensions(&self) -> (u16, u16) {
        let max_width = self.config.max_width as usize;

        // Calculate content width
        let icon_width = self
            .content
            .icon
            .map(|icon| {
                let mut buf = [0u8; 4];
                let s = icon.as_char().encode_utf8(&mut buf);
                display_width(s) + 1
            })
            .unwrap_or(0); // icon + space
        let message_width = display_width(self.content.message.as_str());
        let title_width = self
            .content
            .title
            .as_ref()
            .map(|t| display_width(t.as_str()))
            .unwrap_or(0);

        // Content width is max of title and message (plus icon)
        let mut content_width = (icon_width + message_width).max(title_width);

        // Account for actions row width: [Label] [Label] with spaces between
        if !self.actions.is_empty() {
            let actions_width: usize = self
                .actions
                .iter()
                .map(|a| a.display_width())
                .sum::<usize>()
                + self.actions.len().saturating_sub(1); // spaces between buttons
            content_width = content_width.max(actions_width);
        }

        // Add padding (1 char each side) and border (1 char each side)
        let total_width = content_width.saturating_add(4).min(max_width);

        // Height: border (2) + optional title (1) + message (1) + optional actions (1)
        let has_title = self.content.title.is_some();
        let has_actions = !self.actions.is_empty();
        let height = 3 + u16::from(has_title) + u16::from(has_actions);

        (total_width as u16, height)
    }
}

impl Widget for Toast {
    fn render(&self, area: Rect, frame: &mut Frame) {
        #[cfg(feature = "tracing")]
        let _span = tracing::debug_span!(
            "widget_render",
            widget = "Toast",
            x = area.x,
            y = area.y,
            w = area.width,
            h = area.height
        )
        .entered();

        if area.is_empty() {
            self.last_area.set(Rect::default());
            self.action_rects.borrow_mut().clear();
            return;
        }

        // Calculate actual render area (use provided area or calculate from content)
        let (content_width, content_height) = self.calculate_dimensions();
        let width = area.width.min(content_width);
        let height = area.height.min(content_height);

        if width < 3 || height < 3 {
            self.last_area.set(Rect::default());
            self.action_rects.borrow_mut().clear();
            return; // Too small to render
        }

        let render_area = Rect::new(area.x, area.y, width, height);

        if !self.is_visible() {
            self.last_area.set(Rect::default());
            self.action_rects.borrow_mut().clear();
            clear_text_area(frame, render_area, Style::default());
            return;
        }

        // A visible toast is a live region independent of visual degradation:
        // reduced rendering must not make an error or notification disappear
        // from assistive output. Stable ToastId-derived IDs keep animation and
        // geometry changes from replaying the same notification.
        let a11y_root = if frame.a11y_enabled() {
            let bounds = render_area.intersection(&frame.buffer.current_scissor());
            if bounds.is_empty() {
                None
            } else {
                let id = self.accessibility_root_id();
                let node = A11yNodeInfo::new(id, A11yRole::Group, bounds)
                    .with_name(self.accessibility_name())
                    .with_description(self.content.message.clone())
                    .with_live_region(self.accessibility_urgency());
                frame.push_a11y(node);
                Some(id)
            }
        } else {
            None
        };

        let deg = frame.buffer.degradation;
        if !deg.render_content() {
            self.last_area.set(Rect::default());
            self.action_rects.borrow_mut().clear();
            return;
        }

        self.last_area.set(render_area);
        self.action_rects.borrow_mut().clear();
        if let Some(id) = self.hit_id {
            frame.register_hit(render_area, id, HitRegion::Content, 0);
        }

        let base_style = if deg.apply_styling() {
            self.style
        } else {
            Style::default()
        };
        clear_text_area(frame, render_area, base_style);

        // Draw border
        let use_unicode = deg.use_unicode_borders();
        let (tl, tr, bl, br, h, v) = if use_unicode {
            (
                '\u{250C}', '\u{2510}', '\u{2514}', '\u{2518}', '\u{2500}', '\u{2502}',
            )
        } else {
            ('+', '+', '+', '+', '-', '|')
        };

        // Top border
        let mut cell = Cell::from_char(tl);
        if deg.apply_styling() {
            crate::apply_style(&mut cell, self.style);
        }
        frame.buffer.set_fast(render_area.x, render_area.y, cell);

        for x in (render_area.x + 1)..(render_area.right().saturating_sub(1)) {
            let mut cell = Cell::from_char(h);
            if deg.apply_styling() {
                crate::apply_style(&mut cell, self.style);
            }
            frame.buffer.set_fast(x, render_area.y, cell);
        }

        let mut cell_tr = Cell::from_char(tr);
        if deg.apply_styling() {
            crate::apply_style(&mut cell_tr, self.style);
        }
        frame.buffer.set_fast(
            render_area.right().saturating_sub(1),
            render_area.y,
            cell_tr,
        );

        // Bottom border
        let bottom_y = render_area.bottom().saturating_sub(1);
        let mut cell_bl = Cell::from_char(bl);
        if deg.apply_styling() {
            crate::apply_style(&mut cell_bl, self.style);
        }
        frame.buffer.set_fast(render_area.x, bottom_y, cell_bl);

        for x in (render_area.x + 1)..(render_area.right().saturating_sub(1)) {
            let mut cell = Cell::from_char(h);
            if deg.apply_styling() {
                crate::apply_style(&mut cell, self.style);
            }
            frame.buffer.set_fast(x, bottom_y, cell);
        }

        let mut cell_br = Cell::from_char(br);
        if deg.apply_styling() {
            crate::apply_style(&mut cell_br, self.style);
        }
        frame
            .buffer
            .set_fast(render_area.right().saturating_sub(1), bottom_y, cell_br);

        // Side borders
        for y in (render_area.y + 1)..bottom_y {
            let mut cell_l = Cell::from_char(v);
            if deg.apply_styling() {
                crate::apply_style(&mut cell_l, self.style);
            }
            frame.buffer.set_fast(render_area.x, y, cell_l);

            let mut cell_r = Cell::from_char(v);
            if deg.apply_styling() {
                crate::apply_style(&mut cell_r, self.style);
            }
            frame
                .buffer
                .set_fast(render_area.right().saturating_sub(1), y, cell_r);
        }

        // Draw content
        let is_rtl = frame.text_direction.is_rtl();
        let content_x = render_area.x.saturating_add(1); // After left border
        let content_right = render_area.right().saturating_sub(1); // Before right border
        let mut content_y = render_area.y.saturating_add(1);

        // Draw title if present
        if let Some(ref title) = self.content.title
            && content_y < bottom_y
        {
            let title_style = if deg.apply_styling() {
                self.title_style.merge(&self.style)
            } else {
                Style::default()
            };
            let title_x = if is_rtl {
                let title_w = display_width(title)
                    .min(usize::from(content_right.saturating_sub(content_x)))
                    as u16;
                content_right.saturating_sub(title_w)
            } else {
                content_x
            };
            crate::draw_text_span(frame, title_x, content_y, title, title_style, content_right);
            content_y = content_y.saturating_add(1);
        }

        // Draw icon and message only if an interior row remains above the bottom border
        if content_y < bottom_y {
            let msg_style = if deg.apply_styling() {
                self.style
            } else {
                Style::default()
            };
            if is_rtl {
                let mut msg_right = content_right;
                if let Some(icon) = self.content.icon {
                    let icon_char = if use_unicode {
                        icon.as_char()
                    } else {
                        icon.as_ascii()
                    };
                    let icon_style = if deg.apply_styling() {
                        self.icon_style.merge(&self.style)
                    } else {
                        Style::default()
                    };
                    let icon_str = icon_char.to_string();
                    let icon_w = display_width(&icon_str)
                        .min(usize::from(msg_right.saturating_sub(content_x)))
                        as u16;
                    let icon_x = msg_right.saturating_sub(icon_w);
                    crate::draw_text_span(
                        frame, icon_x, content_y, &icon_str, icon_style, msg_right,
                    );
                    msg_right = icon_x;
                    if msg_right > content_x {
                        msg_right = msg_right.saturating_sub(1);
                        crate::draw_text_span(
                            frame,
                            msg_right,
                            content_y,
                            " ",
                            Style::default(),
                            msg_right.saturating_add(1),
                        );
                    }
                }
                let msg_w = display_width(&self.content.message)
                    .min(usize::from(msg_right.saturating_sub(content_x)))
                    as u16;
                let msg_x = msg_right.saturating_sub(msg_w);
                crate::draw_text_span(
                    frame,
                    msg_x,
                    content_y,
                    &self.content.message,
                    msg_style,
                    msg_right,
                );
            } else {
                let mut msg_x = content_x;

                if let Some(icon) = self.content.icon {
                    let icon_char = if use_unicode {
                        icon.as_char()
                    } else {
                        icon.as_ascii()
                    };

                    let icon_style = if deg.apply_styling() {
                        self.icon_style.merge(&self.style)
                    } else {
                        Style::default()
                    };
                    let icon_str = icon_char.to_string();
                    msg_x = crate::draw_text_span(
                        frame,
                        msg_x,
                        content_y,
                        &icon_str,
                        icon_style,
                        content_right,
                    );
                    msg_x = crate::draw_text_span(
                        frame,
                        msg_x,
                        content_y,
                        " ",
                        Style::default(),
                        content_right,
                    );
                }

                // Draw message
                crate::draw_text_span(
                    frame,
                    msg_x,
                    content_y,
                    &self.content.message,
                    msg_style,
                    content_right,
                );
            }
        }

        // Draw action buttons if present and another interior row remains
        if !self.actions.is_empty() && content_y.saturating_add(1) < bottom_y {
            content_y = content_y.saturating_add(1);
            let mut btn_x = content_x;
            let mut btn_right = content_right;

            for (idx, action) in self.actions.iter().enumerate() {
                let is_focused = self.state.focused_action == Some(idx);
                let btn_style = if is_focused && deg.apply_styling() {
                    self.action_focus_style.merge(&self.style)
                } else if deg.apply_styling() {
                    self.action_style.merge(&self.style)
                } else {
                    Style::default()
                };

                let label = format!("[{}]", action.label);
                let (button_x, button_width) = if is_rtl {
                    let w = display_width(&label)
                        .min(usize::from(btn_right.saturating_sub(content_x)))
                        as u16;
                    let x = btn_right.saturating_sub(w);
                    let end_x =
                        crate::draw_text_span(frame, x, content_y, &label, btn_style, btn_right);
                    btn_right = x;
                    (x, end_x.saturating_sub(x))
                } else {
                    let max_x = content_right;
                    let x = btn_x;
                    let end_x =
                        crate::draw_text_span(frame, btn_x, content_y, &label, btn_style, max_x);
                    btn_x = end_x;
                    (x, end_x.saturating_sub(x))
                };

                let button_rect = Rect::new(button_x, content_y, button_width, 1);
                self.action_rects.borrow_mut().push(button_rect);
                if let Some(id) = self.hit_id
                    && !button_rect.is_empty()
                {
                    frame.register_hit(button_rect, id, HitRegion::Button, (idx as u64) + 1);
                }

                if let Some(parent) = a11y_root {
                    let bounds = button_rect.intersection(&frame.buffer.current_scissor());
                    if !bounds.is_empty() {
                        let mut node = A11yNodeInfo::new(
                            self.accessibility_action_id(parent, idx),
                            A11yRole::Button,
                            bounds,
                        )
                        .with_parent(parent)
                        .with_name(&action.label);
                        node.state.focused = is_focused;
                        frame.push_a11y(node);
                    }
                }

                // Space between buttons
                if idx + 1 < self.actions.len() {
                    if is_rtl {
                        if btn_right > content_x {
                            btn_right = btn_right.saturating_sub(1);
                            crate::draw_text_span(
                                frame,
                                btn_right,
                                content_y,
                                " ",
                                Style::default(),
                                btn_right.saturating_add(1),
                            );
                        }
                    } else {
                        btn_x = crate::draw_text_span(
                            frame,
                            btn_x,
                            content_y,
                            " ",
                            Style::default(),
                            content_right,
                        );
                    }
                }
            }
        }
    }

    fn is_essential(&self) -> bool {
        // Toasts are informational, not essential
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_a11y::tree::{A11yTree, A11yTreeBuilder, AnnouncementReason, ScreenReaderPolicy};
    use ftui_render::budget::DegradationLevel;
    use ftui_render::grapheme_pool::GraphemePool;

    fn cell_at(frame: &Frame, x: u16, y: u16) -> Cell {
        frame
            .buffer
            .get(x, y)
            .copied()
            .expect("test cell should exist")
    }

    fn line_text(frame: &Frame, y: u16, width: u16) -> String {
        (0..width)
            .map(|x| {
                frame
                    .buffer
                    .get(x, y)
                    .and_then(|cell| cell.content.as_char())
                    .unwrap_or(' ')
            })
            .collect()
    }

    fn focused_action_id(toast: &Toast) -> &str {
        toast
            .focused_action()
            .expect("focused action should exist")
            .id
            .as_str()
    }

    fn unwrap_remaining(remaining: Option<Duration>) -> Duration {
        remaining.expect("remaining duration should exist")
    }

    fn render_toast_a11y(toast: &Toast, area: Rect) -> A11yTree {
        let mut builder = A11yTreeBuilder::new();
        {
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(80, 24, &mut pool);
            frame.set_a11y(&mut builder);
            toast.render(area, &mut frame);
            frame.finish_a11y();
        }
        builder.build()
    }

    #[test]
    fn toast_accessibility_announces_once_and_maps_error_urgency() {
        for (style, urgency) in [
            (ToastStyle::Info, LiveRegion::Polite),
            (ToastStyle::Error, LiveRegion::Assertive),
        ] {
            let toast = Toast::with_id(ToastId::new(700), "Disk status")
                .style_variant(style)
                .title("Storage");
            let tree = render_toast_a11y(&toast, Rect::new(2, 2, 30, 6));
            let root = tree.root().expect("toast root");
            assert_eq!(root.role, A11yRole::Group);
            assert_eq!(root.name.as_deref(), Some("Storage"));
            assert_eq!(root.description.as_deref(), Some("Disk status"));
            assert_eq!(root.live_region, Some(urgency));
            assert!(tree.focused().is_none());

            let first = tree.screen_reader_announcements_since(
                &A11yTree::empty(),
                ScreenReaderPolicy::default(),
            );
            assert_eq!(first.announcements.len(), 1);
            assert_eq!(
                first.announcements[0].reason,
                AnnouncementReason::LiveRegionAdded
            );
            assert_eq!(first.announcements[0].urgency, urgency);
            let repeat =
                tree.screen_reader_announcements_since(&tree, ScreenReaderPolicy::default());
            assert!(repeat.announcements.is_empty());
        }
    }

    #[test]
    fn toast_accessibility_identity_survives_geometry_and_content_changes_announce_once() {
        let before_toast =
            Toast::with_id(ToastId::new(701), "Uploading").style_variant(ToastStyle::Info);
        let after_toast =
            Toast::with_id(ToastId::new(701), "Upload complete").style_variant(ToastStyle::Info);
        let before = render_toast_a11y(&before_toast, Rect::new(0, 0, 30, 5));
        let after = render_toast_a11y(&after_toast, Rect::new(20, 10, 30, 5));
        assert_eq!(before.root_id(), after.root_id());
        let batch = after.screen_reader_announcements_since(&before, ScreenReaderPolicy::default());
        assert_eq!(batch.announcements.len(), 1);
        assert_eq!(batch.dropped_count, 0);
        assert_eq!(
            batch.announcements[0].reason,
            AnnouncementReason::LiveContentChanged
        );
        assert!(batch.announcements[0].text.contains("Upload complete"));
    }

    #[test]
    fn separate_toast_ids_with_equal_text_are_distinct_notifications() {
        let first = Toast::with_id(ToastId::new(702), "Saved");
        let second = Toast::with_id(ToastId::new(703), "Saved");
        let first_tree = render_toast_a11y(&first, Rect::new(0, 0, 20, 5));
        let second_tree = render_toast_a11y(&second, Rect::new(0, 0, 20, 5));
        assert_ne!(first_tree.root_id(), second_tree.root_id());
        let batch = second_tree
            .screen_reader_announcements_since(&first_tree, ScreenReaderPolicy::default());
        assert_eq!(batch.announcements.len(), 1);
        assert_eq!(
            batch.announcements[0].reason,
            AnnouncementReason::LiveRegionAdded
        );
    }

    #[test]
    fn toast_action_focus_is_a_child_and_does_not_reannounce_the_live_region() {
        let mut toast = Toast::with_id(ToastId::new(704), "Connection failed")
            .style_variant(ToastStyle::Error)
            .action(ToastAction::new("Retry", "retry"))
            .action(ToastAction::new("Dismiss", "dismiss"));
        let before = render_toast_a11y(&toast, Rect::new(0, 0, 40, 6));
        assert_eq!(before.root().unwrap().children.len(), 2);
        assert_eq!(toast.handle_key(KeyEvent::Tab), ToastEvent::FocusChanged);
        let after = render_toast_a11y(&toast, Rect::new(0, 0, 40, 6));
        let focused = after.focused().expect("focused action");
        assert_eq!(focused.role, A11yRole::Button);
        assert_eq!(focused.name.as_deref(), Some("Retry"));
        assert_eq!(focused.parent, after.root_id());
        let batch = after.screen_reader_announcements_since(&before, ScreenReaderPolicy::default());
        assert_eq!(batch.announcements.len(), 1);
        assert_eq!(
            batch.announcements[0].reason,
            AnnouncementReason::FocusChanged
        );
        assert_eq!(batch.announcements[0].node_id, Some(focused.id));
    }

    #[test]
    fn hidden_or_fully_clipped_toast_contributes_no_accessibility_nodes() {
        let mut hidden = Toast::with_id(ToastId::new(705), "Private");
        hidden.dismiss_immediately();
        assert!(render_toast_a11y(&hidden, Rect::new(0, 0, 20, 5)).is_empty());

        let toast = Toast::with_id(ToastId::new(706), "Clipped");
        let mut builder = A11yTreeBuilder::new();
        {
            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(20, 5, &mut pool);
            frame.set_a11y(&mut builder);
            frame.buffer.push_scissor(Rect::new(19, 4, 1, 1));
            toast.render(Rect::new(0, 0, 10, 3), &mut frame);
            frame.finish_a11y();
        }
        assert!(builder.build().is_empty());
    }

    #[test]
    fn test_toast_new() {
        let toast = Toast::new("Hello");
        assert_eq!(toast.content.message, "Hello");
        assert!(toast.content.icon.is_none());
        assert!(toast.content.title.is_none());
        assert!(!toast.config.duration_explicit);
        assert!(toast.is_visible());
    }

    #[test]
    fn test_toast_builder() {
        let toast = Toast::new("Test message")
            .icon(ToastIcon::Success)
            .title("Success")
            .position(ToastPosition::BottomRight)
            .duration(Duration::from_secs(10))
            .max_width(60);

        assert_eq!(toast.content.message, "Test message");
        assert_eq!(toast.content.icon, Some(ToastIcon::Success));
        assert_eq!(toast.content.title, Some("Success".to_string()));
        assert_eq!(toast.config.position, ToastPosition::BottomRight);
        assert_eq!(toast.config.duration, Some(Duration::from_secs(10)));
        assert!(toast.config.duration_explicit);
        assert_eq!(toast.config.max_width, 60);
    }

    #[test]
    fn test_toast_persistent() {
        let toast = Toast::new("Persistent").persistent();
        assert!(toast.config.duration.is_none());
        assert!(toast.config.duration_explicit);
        assert!(!toast.is_expired());
    }

    #[test]
    fn test_toast_dismiss() {
        let mut toast = Toast::new("Dismissable").no_animation();
        assert!(toast.is_visible());
        toast.dismiss();
        assert!(!toast.is_visible());
        assert!(toast.state.dismissed);
    }

    #[test]
    fn test_toast_position_calculate() {
        let terminal_width = 80;
        let terminal_height = 24;
        let toast_width = 30;
        let toast_height = 3;
        let margin = 1;

        // Top-left
        let (x, y) = ToastPosition::TopLeft.calculate_position(
            terminal_width,
            terminal_height,
            toast_width,
            toast_height,
            margin,
        );
        assert_eq!(x, 1);
        assert_eq!(y, 1);

        // Top-right
        let (x, y) = ToastPosition::TopRight.calculate_position(
            terminal_width,
            terminal_height,
            toast_width,
            toast_height,
            margin,
        );
        assert_eq!(x, 80 - 30 - 1); // 49
        assert_eq!(y, 1);

        // Bottom-right
        let (x, y) = ToastPosition::BottomRight.calculate_position(
            terminal_width,
            terminal_height,
            toast_width,
            toast_height,
            margin,
        );
        assert_eq!(x, 49);
        assert_eq!(y, 24 - 3 - 1); // 20

        // Top-center
        let (x, y) = ToastPosition::TopCenter.calculate_position(
            terminal_width,
            terminal_height,
            toast_width,
            toast_height,
            margin,
        );
        assert_eq!(x, (80 - 30) / 2); // 25
        assert_eq!(y, 1);
    }

    #[test]
    fn test_toast_icon_chars() {
        assert_eq!(ToastIcon::Success.as_char(), '\u{2713}');
        assert_eq!(ToastIcon::Error.as_char(), '\u{2717}');
        assert_eq!(ToastIcon::Warning.as_char(), '!');
        assert_eq!(ToastIcon::Info.as_char(), 'i');
        assert_eq!(ToastIcon::Custom('*').as_char(), '*');

        // ASCII fallbacks
        assert_eq!(ToastIcon::Success.as_ascii(), '+');
        assert_eq!(ToastIcon::Error.as_ascii(), 'x');
    }

    #[test]
    fn test_toast_dimensions() {
        let toast = Toast::new("Short");
        let (w, h) = toast.calculate_dimensions();
        // "Short" = 5 chars + 4 (padding+border) = 9
        assert_eq!(w, 9);
        assert_eq!(h, 3); // No title

        let toast_with_title = Toast::new("Message").title("Title");
        let (_w, h) = toast_with_title.calculate_dimensions();
        assert_eq!(h, 4); // With title
    }

    #[test]
    fn test_toast_dimensions_with_icon() {
        let toast = Toast::new("Message").icon(ToastIcon::Success);
        let (w, _h) = toast.calculate_dimensions();
        let mut buf = [0u8; 4];
        let icon = ToastIcon::Success.as_char().encode_utf8(&mut buf);
        let expected = display_width(icon) + 1 + display_width("Message") + 4;
        assert_eq!(w, expected as u16);
    }

    #[test]
    fn test_toast_dimensions_max_width() {
        let toast = Toast::new("This is a very long message that exceeds max width").max_width(20);
        let (w, _h) = toast.calculate_dimensions();
        assert!(w <= 20);
    }

    #[test]
    fn test_toast_render_basic() {
        let toast = Toast::new("Hello");
        let area = Rect::new(0, 0, 15, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 5, &mut pool);
        toast.render(area, &mut frame);

        // Check border corners
        assert_eq!(cell_at(&frame, 0, 0).content.as_char(), Some('\u{250C}')); // ┌
        assert!(frame.buffer.get(1, 1).is_some()); // Content area exists
    }

    #[test]
    fn test_toast_render_with_icon() {
        let toast = Toast::new("OK").icon(ToastIcon::Success);
        let area = Rect::new(0, 0, 10, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(10, 5, &mut pool);
        toast.render(area, &mut frame);

        // Icon should be at position (1, 1) - inside border
        let icon_cell = cell_at(&frame, 1, 1);
        let ok = if let Some(ch) = icon_cell.content.as_char() {
            ch == '\u{2713}'
        } else if let Some(id) = icon_cell.content.grapheme_id() {
            frame.pool.get(id) == Some("\u{2713}")
        } else {
            false
        };
        assert!(ok, "expected toast icon cell to contain ✓");
    }

    #[test]
    fn test_toast_render_with_title() {
        let toast = Toast::new("Body").title("Head");
        let area = Rect::new(0, 0, 15, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 6, &mut pool);
        toast.render(area, &mut frame);

        // Title at row 1, message at row 2
        let title_cell = cell_at(&frame, 1, 1);
        assert_eq!(title_cell.content.as_char(), Some('H'));
    }

    #[test]
    fn test_toast_render_zero_area() {
        let toast = Toast::new("Test");
        let area = Rect::new(0, 0, 0, 0);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(1, 1, &mut pool);
        toast.render(area, &mut frame); // Should not panic
    }

    #[test]
    fn test_toast_render_small_area() {
        let toast = Toast::new("Test");
        let area = Rect::new(0, 0, 2, 2);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(2, 2, &mut pool);
        toast.render(area, &mut frame); // Should not render (too small)
    }

    #[test]
    fn test_toast_not_visible_when_dismissed_clears_previous_render_area() {
        let mut toast = Toast::new("Test").no_animation();
        let area = Rect::new(0, 0, 20, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 5, &mut pool);
        let (toast_width, toast_height) = toast.calculate_dimensions();

        toast.render(area, &mut frame);
        toast.dismiss();

        toast.render(area, &mut frame);

        for y in 0..toast_height.min(area.height) {
            for x in 0..toast_width.min(area.width) {
                assert_eq!(cell_at(&frame, x, y).content.as_char(), Some(' '));
            }
        }
    }

    #[test]
    fn test_toast_is_not_essential() {
        let toast = Toast::new("Test");
        assert!(!toast.is_essential());
    }

    #[test]
    fn test_toast_simple_borders_use_ascii() {
        let toast = Toast::new("Hello");
        let area = Rect::new(0, 0, 15, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 5, &mut pool);
        frame.buffer.degradation = DegradationLevel::SimpleBorders;
        toast.render(area, &mut frame);

        assert_eq!(cell_at(&frame, 0, 0).content.as_char(), Some('+'));
        assert_eq!(cell_at(&frame, 1, 0).content.as_char(), Some('-'));
        assert_eq!(cell_at(&frame, 0, 1).content.as_char(), Some('|'));
    }

    #[test]
    fn test_toast_skeleton_is_noop() {
        let toast = Toast::new("Hello").style_variant(ToastStyle::Success);
        let area = Rect::new(0, 0, 15, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(15, 5, &mut pool);
        let mut expected_pool = GraphemePool::new();
        let expected = Frame::new(15, 5, &mut expected_pool);
        frame.buffer.degradation = DegradationLevel::Skeleton;
        toast.render(area, &mut frame);

        for y in 0..5 {
            for x in 0..15 {
                assert_eq!(frame.buffer.get(x, y), expected.buffer.get(x, y));
            }
        }
    }

    #[test]
    fn test_toast_render_shorter_message_clears_stale_suffix() {
        let area = Rect::new(0, 0, 20, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(20, 5, &mut pool);

        Toast::new("Long message text")
            .max_width(18)
            .no_animation()
            .render(area, &mut frame);
        Toast::new("Hi")
            .max_width(18)
            .no_animation()
            .render(area, &mut frame);

        assert_eq!(line_text(&frame, 1, 6), "│Hi  │");
    }

    #[test]
    fn test_toast_no_styling_shorter_title_and_message_clear_stale_text() {
        let area = Rect::new(0, 0, 18, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(18, 6, &mut pool);

        Toast::new("Long body")
            .title("LongTitle")
            .max_width(16)
            .no_animation()
            .render(area, &mut frame);

        frame.buffer.degradation = DegradationLevel::NoStyling;
        Toast::new("Ok")
            .title("Hi")
            .max_width(16)
            .no_animation()
            .render(area, &mut frame);

        assert_eq!(line_text(&frame, 1, 6), "|Hi  |");
        assert_eq!(line_text(&frame, 2, 6), "|Ok  |");
    }

    #[test]
    fn test_toast_id_uniqueness() {
        let toast1 = Toast::new("A");
        let toast2 = Toast::new("B");
        assert_ne!(toast1.id, toast2.id);
    }

    #[test]
    fn test_toast_style_variants() {
        let success = Toast::new("OK").style_variant(ToastStyle::Success);
        let error = Toast::new("Fail").style_variant(ToastStyle::Error);
        let warning = Toast::new("Warn").style_variant(ToastStyle::Warning);
        let info = Toast::new("Info").style_variant(ToastStyle::Info);
        let neutral = Toast::new("Neutral").style_variant(ToastStyle::Neutral);

        assert_eq!(success.config.style_variant, ToastStyle::Success);
        assert_eq!(error.config.style_variant, ToastStyle::Error);
        assert_eq!(warning.config.style_variant, ToastStyle::Warning);
        assert_eq!(info.config.style_variant, ToastStyle::Info);
        assert_eq!(neutral.config.style_variant, ToastStyle::Neutral);
    }

    #[test]
    fn test_toast_content_builder() {
        let content = ToastContent::new("Message")
            .with_icon(ToastIcon::Warning)
            .with_title("Alert");

        assert_eq!(content.message, "Message");
        assert_eq!(content.icon, Some(ToastIcon::Warning));
        assert_eq!(content.title, Some("Alert".to_string()));
    }

    // --- Animation Tests ---

    #[test]
    fn test_animation_phase_default() {
        let toast = Toast::new("Test");
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Entering);
    }

    #[test]
    fn test_animation_phase_reduced_motion() {
        let toast = Toast::new("Test").reduced_motion(true);
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Visible);
        assert!(toast.state.animation.reduced_motion);
    }

    #[test]
    fn test_animation_no_animation() {
        let toast = Toast::new("Test").no_animation();
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Visible);
        assert!(toast.config.animation.is_disabled());
    }

    #[test]
    fn test_entrance_animation_builder() {
        let toast = Toast::new("Test")
            .entrance_animation(ToastEntranceAnimation::SlideFromTop)
            .entrance_duration(Duration::from_millis(300))
            .entrance_easing(ToastEasing::Bounce);

        assert_eq!(
            toast.config.animation.entrance,
            ToastEntranceAnimation::SlideFromTop
        );
        assert_eq!(
            toast.config.animation.entrance_duration,
            Duration::from_millis(300)
        );
        assert_eq!(toast.config.animation.entrance_easing, ToastEasing::Bounce);
    }

    #[test]
    fn test_exit_animation_builder() {
        let toast = Toast::new("Test")
            .exit_animation(ToastExitAnimation::SlideOut)
            .exit_duration(Duration::from_millis(100))
            .exit_easing(ToastEasing::EaseInOut);

        assert_eq!(toast.config.animation.exit, ToastExitAnimation::SlideOut);
        assert_eq!(
            toast.config.animation.exit_duration,
            Duration::from_millis(100)
        );
        assert_eq!(toast.config.animation.exit_easing, ToastEasing::EaseInOut);
    }

    #[test]
    fn test_entrance_animation_offsets() {
        let width = 30u16;
        let height = 5u16;

        // SlideFromTop: starts above, ends at (0, 0)
        let (dx, dy) = ToastEntranceAnimation::SlideFromTop.initial_offset(width, height);
        assert_eq!(dx, 0);
        assert_eq!(dy, -(height as i16));

        // At progress 0.0, should be at initial offset
        let (dx, dy) = ToastEntranceAnimation::SlideFromTop.offset_at_progress(0.0, width, height);
        assert_eq!(dx, 0);
        assert_eq!(dy, -(height as i16));

        // At progress 1.0, should be at (0, 0)
        let (dx, dy) = ToastEntranceAnimation::SlideFromTop.offset_at_progress(1.0, width, height);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);

        // SlideFromRight: starts to the right
        let (dx, dy) = ToastEntranceAnimation::SlideFromRight.initial_offset(width, height);
        assert_eq!(dx, width as i16);
        assert_eq!(dy, 0);
    }

    #[test]
    fn test_exit_animation_offsets() {
        let width = 30u16;
        let height = 5u16;
        let entrance = ToastEntranceAnimation::SlideFromRight;

        // SlideOut reverses entrance direction
        let (dx, dy) = ToastExitAnimation::SlideOut.final_offset(width, height, entrance);
        assert_eq!(dx, -(width as i16)); // Opposite of SlideFromRight
        assert_eq!(dy, 0);

        // At progress 0.0, should be at (0, 0)
        let (dx, dy) =
            ToastExitAnimation::SlideOut.offset_at_progress(0.0, width, height, entrance);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);

        // At progress 1.0, should be at final offset
        let (dx, dy) =
            ToastExitAnimation::SlideOut.offset_at_progress(1.0, width, height, entrance);
        assert_eq!(dx, -(width as i16));
        assert_eq!(dy, 0);
    }

    #[test]
    fn test_easing_apply() {
        // Linear: t = t
        assert!((ToastEasing::Linear.apply(0.5) - 0.5).abs() < 0.001);

        // EaseOut at 0.5 should be > 0.5 (decelerating)
        assert!(ToastEasing::EaseOut.apply(0.5) > 0.5);

        // EaseIn at 0.5 should be < 0.5 (accelerating)
        assert!(ToastEasing::EaseIn.apply(0.5) < 0.5);

        // All should be 0 at 0 and 1 at 1
        for easing in [
            ToastEasing::Linear,
            ToastEasing::EaseIn,
            ToastEasing::EaseOut,
            ToastEasing::EaseInOut,
            ToastEasing::Bounce,
        ] {
            assert!((easing.apply(0.0) - 0.0).abs() < 0.001, "{:?} at 0", easing);
            assert!((easing.apply(1.0) - 1.0).abs() < 0.001, "{:?} at 1", easing);
        }
    }

    #[test]
    fn test_animation_state_progress() {
        let state = ToastAnimationState::new();
        // Just created, progress should be very small
        let progress = state.progress(Duration::from_millis(200));
        assert!(
            progress < 0.1,
            "Progress should be small immediately after creation"
        );
    }

    #[test]
    fn test_animation_state_zero_duration() {
        let state = ToastAnimationState::new();
        // Zero duration should return 1.0 (complete)
        let progress = state.progress(Duration::ZERO);
        assert_eq!(progress, 1.0);
    }

    #[test]
    fn test_dismiss_starts_exit_animation() {
        let mut toast = Toast::new("Test").no_animation();
        // First set to visible phase
        toast.state.animation.phase = ToastAnimationPhase::Visible;
        toast.state.animation.reduced_motion = false;

        toast.dismiss();

        assert!(toast.state.dismissed);
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Exiting);
    }

    #[test]
    fn test_dismiss_immediately() {
        let mut toast = Toast::new("Test");
        toast.dismiss_immediately();

        assert!(toast.state.dismissed);
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Hidden);
        assert!(!toast.is_visible());
    }

    #[test]
    fn test_is_animating() {
        let toast = Toast::new("Test");
        assert!(toast.is_animating()); // Starts in Entering phase

        let toast_visible = Toast::new("Test").no_animation();
        assert!(!toast_visible.is_animating()); // No animation = Visible phase
    }

    #[test]
    fn test_animation_opacity_fade_in() {
        let config = ToastAnimationConfig {
            entrance: ToastEntranceAnimation::FadeIn,
            exit: ToastExitAnimation::FadeOut,
            entrance_duration: Duration::from_millis(200),
            exit_duration: Duration::from_millis(150),
            entrance_easing: ToastEasing::Linear,
            exit_easing: ToastEasing::Linear,
            respect_reduced_motion: false,
        };

        // At progress 0, opacity should be 0
        let mut state = ToastAnimationState::new();
        let opacity = state.current_opacity(&config);
        assert!(opacity < 0.1, "Should be low opacity at start");

        // At progress 1 (Visible phase), opacity should be 1
        state.phase = ToastAnimationPhase::Visible;
        let opacity = state.current_opacity(&config);
        assert!((opacity - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_animation_config_default() {
        let config = ToastAnimationConfig::default();

        assert_eq!(config.entrance, ToastEntranceAnimation::SlideFromRight);
        assert_eq!(config.exit, ToastExitAnimation::FadeOut);
        assert_eq!(config.entrance_duration, Duration::from_millis(200));
        assert_eq!(config.exit_duration, Duration::from_millis(150));
        assert!(config.respect_reduced_motion);
    }

    #[test]
    fn test_animation_affects_position() {
        assert!(ToastEntranceAnimation::SlideFromTop.affects_position());
        assert!(ToastEntranceAnimation::SlideFromRight.affects_position());
        assert!(!ToastEntranceAnimation::FadeIn.affects_position());
        assert!(!ToastEntranceAnimation::None.affects_position());

        assert!(ToastExitAnimation::SlideOut.affects_position());
        assert!(ToastExitAnimation::SlideToLeft.affects_position());
        assert!(!ToastExitAnimation::FadeOut.affects_position());
        assert!(!ToastExitAnimation::None.affects_position());
    }

    #[test]
    fn test_toast_animation_offset() {
        let toast = Toast::new("Test").entrance_animation(ToastEntranceAnimation::SlideFromRight);
        let (dx, dy) = toast.animation_offset();
        // Should have positive dx (sliding from right)
        assert!(dx > 0, "Should have positive x offset at start");
        assert_eq!(dy, 0);
    }

    // ── Interactive Toast Action tests ─────────────────────────────────

    #[test]
    fn action_builder_single() {
        let toast = Toast::new("msg").action(ToastAction::new("Retry", "retry"));
        assert_eq!(toast.actions.len(), 1);
        assert_eq!(toast.actions[0].label, "Retry");
        assert_eq!(toast.actions[0].id, "retry");
    }

    #[test]
    fn action_builder_multiple() {
        let toast = Toast::new("msg")
            .action(ToastAction::new("Ack", "ack"))
            .action(ToastAction::new("Snooze", "snooze"));
        assert_eq!(toast.actions.len(), 2);
    }

    #[test]
    fn action_builder_vec() {
        let actions = vec![
            ToastAction::new("A", "a"),
            ToastAction::new("B", "b"),
            ToastAction::new("C", "c"),
        ];
        let toast = Toast::new("msg").actions(actions);
        assert_eq!(toast.actions.len(), 3);
    }

    #[test]
    fn action_display_width() {
        let a = ToastAction::new("OK", "ok");
        // [OK] = 4 chars
        assert_eq!(a.display_width(), 4);
    }

    #[test]
    fn handle_key_esc_dismisses() {
        let mut toast = Toast::new("msg").no_animation();
        let result = toast.handle_key(KeyEvent::Esc);
        assert_eq!(result, ToastEvent::Dismissed);
    }

    #[test]
    fn handle_key_esc_clears_focus_first() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .no_animation();
        // First tab to focus
        toast.handle_key(KeyEvent::Tab);
        assert!(toast.has_focus());
        // Esc clears focus rather than dismissing
        let result = toast.handle_key(KeyEvent::Esc);
        assert_eq!(result, ToastEvent::None);
        assert!(!toast.has_focus());
    }

    #[test]
    fn handle_key_tab_cycles_focus() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .action(ToastAction::new("B", "b"))
            .no_animation();

        let r1 = toast.handle_key(KeyEvent::Tab);
        assert_eq!(r1, ToastEvent::FocusChanged);
        assert_eq!(toast.state.focused_action, Some(0));

        let r2 = toast.handle_key(KeyEvent::Tab);
        assert_eq!(r2, ToastEvent::FocusChanged);
        assert_eq!(toast.state.focused_action, Some(1));

        // Wraps around
        let r3 = toast.handle_key(KeyEvent::Tab);
        assert_eq!(r3, ToastEvent::FocusChanged);
        assert_eq!(toast.state.focused_action, Some(0));
    }

    #[test]
    fn handle_key_tab_no_actions_is_noop() {
        let mut toast = Toast::new("msg").no_animation();
        let result = toast.handle_key(KeyEvent::Tab);
        assert_eq!(result, ToastEvent::None);
    }

    #[test]
    fn handle_key_enter_invokes_action() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("Retry", "retry"))
            .no_animation();
        toast.handle_key(KeyEvent::Tab); // focus action 0
        let result = toast.handle_key(KeyEvent::Enter);
        assert_eq!(result, ToastEvent::Action("retry".into()));
    }

    #[test]
    fn handle_key_enter_no_focus_is_noop() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .no_animation();
        let result = toast.handle_key(KeyEvent::Enter);
        assert_eq!(result, ToastEvent::None);
    }

    #[test]
    fn handle_key_other_is_noop() {
        let mut toast = Toast::new("msg").no_animation();
        let result = toast.handle_key(KeyEvent::Other);
        assert_eq!(result, ToastEvent::None);
    }

    #[test]
    fn handle_key_dismissed_toast_is_noop() {
        let mut toast = Toast::new("msg").no_animation();
        toast.state.dismissed = true;
        let result = toast.handle_key(KeyEvent::Esc);
        assert_eq!(result, ToastEvent::None);
    }

    #[test]
    fn pause_timer_sets_flag() {
        let mut toast = Toast::new("msg").no_animation();
        toast.pause_timer();
        assert!(toast.state.timer_paused);
        assert!(toast.state.pause_started.is_some());
    }

    #[test]
    fn resume_timer_accumulates_paused() {
        let mut toast = Toast::new("msg").no_animation();
        toast.pause_timer();
        std::thread::sleep(Duration::from_millis(10));
        toast.resume_timer();
        assert!(!toast.state.timer_paused);
        assert!(toast.state.total_paused >= Duration::from_millis(5));
    }

    #[test]
    fn pause_resume_idempotent() {
        let mut toast = Toast::new("msg").no_animation();
        // Double pause should not panic
        toast.pause_timer();
        toast.pause_timer();
        assert!(toast.state.timer_paused);
        // Double resume should not panic
        toast.resume_timer();
        toast.resume_timer();
        assert!(!toast.state.timer_paused);
    }

    #[test]
    fn resume_timer_saturates_paused_duration() {
        let mut toast = Toast::new("msg").no_animation();
        toast.state.total_paused = Duration::MAX;
        toast.pause_timer();
        std::thread::sleep(Duration::from_millis(1));
        toast.resume_timer();
        assert_eq!(toast.state.total_paused, Duration::MAX);
    }

    #[test]
    fn active_pause_queries_saturate_paused_duration() {
        let mut toast = Toast::new("msg")
            .duration(Duration::from_secs(1))
            .no_animation();
        toast.state.total_paused = Duration::MAX;
        toast.pause_timer();
        std::thread::sleep(Duration::from_millis(1));

        assert!(!toast.is_expired());
        assert_eq!(toast.remaining_time(), Some(Duration::from_secs(1)));
    }

    #[test]
    fn clear_focus_resumes_timer() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .no_animation();
        toast.handle_key(KeyEvent::Tab);
        assert!(toast.state.timer_paused);
        toast.clear_focus();
        assert!(!toast.has_focus());
        assert!(!toast.state.timer_paused);
    }

    #[test]
    fn focused_action_returns_correct() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("X", "x"))
            .action(ToastAction::new("Y", "y"))
            .no_animation();
        assert!(toast.focused_action().is_none());
        toast.handle_key(KeyEvent::Tab);
        assert_eq!(focused_action_id(&toast), "x");
        toast.handle_key(KeyEvent::Tab);
        assert_eq!(focused_action_id(&toast), "y");
    }

    #[test]
    fn is_expired_accounts_for_pause() {
        let mut toast = Toast::new("msg")
            .duration(Duration::from_millis(50))
            .no_animation();
        toast.pause_timer();
        // Sleep past the duration while paused
        std::thread::sleep(Duration::from_millis(60));
        assert!(
            !toast.is_expired(),
            "Should not expire while timer is paused"
        );
        toast.resume_timer();
        // Not expired yet because paused time is subtracted
        assert!(
            !toast.is_expired(),
            "Should not expire immediately after resume because paused time was subtracted"
        );
    }

    #[test]
    fn dimensions_include_actions_row() {
        let toast = Toast::new("Hi")
            .action(ToastAction::new("OK", "ok"))
            .no_animation();
        let (_, h) = toast.calculate_dimensions();
        // Without actions: 3 (border + message + border)
        // With actions: 4 (border + message + actions + border)
        assert_eq!(h, 4);
    }

    #[test]
    fn dimensions_with_title_and_actions() {
        let toast = Toast::new("Hi")
            .title("Title")
            .action(ToastAction::new("OK", "ok"))
            .no_animation();
        let (_, h) = toast.calculate_dimensions();
        // border + title + message + actions + border = 5
        assert_eq!(h, 5);
    }

    #[test]
    fn dimensions_width_accounts_for_actions() {
        let toast = Toast::new("Hi")
            .action(ToastAction::new("LongButtonLabel", "lb"))
            .no_animation();
        let (w, _) = toast.calculate_dimensions();
        // [LongButtonLabel] = 18 chars, plus 4 for borders/padding = 22
        // "Hi" = 2 chars + 4 = 6, so actions width dominates
        assert!(w >= 20);
    }

    #[test]
    fn render_with_actions_does_not_panic() {
        let toast = Toast::new("Test")
            .action(ToastAction::new("OK", "ok"))
            .action(ToastAction::new("Cancel", "cancel"))
            .no_animation();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 20, &mut pool);
        let area = Rect::new(0, 0, 40, 10);
        toast.render(area, &mut frame);
    }

    #[test]
    fn render_focused_action_does_not_panic() {
        let mut toast = Toast::new("Test")
            .action(ToastAction::new("OK", "ok"))
            .no_animation();
        toast.handle_key(KeyEvent::Tab); // focus first action

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 20, &mut pool);
        let area = Rect::new(0, 0, 40, 10);
        toast.render(area, &mut frame);
    }

    #[test]
    fn render_actions_tiny_area_does_not_panic() {
        let toast = Toast::new("X")
            .action(ToastAction::new("A", "a"))
            .no_animation();

        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(5, 3, &mut pool);
        let area = Rect::new(0, 0, 5, 3);
        toast.render(area, &mut frame);
    }

    #[test]
    fn toast_action_styles() {
        let style = Style::new().bold();
        let focus_style = Style::new().italic();
        let toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .with_action_style(style)
            .with_action_focus_style(focus_style);
        assert_eq!(toast.action_style, style);
        assert_eq!(toast.action_focus_style, focus_style);
    }

    #[test]
    fn persistent_toast_not_expired_with_actions() {
        let toast = Toast::new("msg")
            .persistent()
            .action(ToastAction::new("Dismiss", "dismiss"))
            .no_animation();
        std::thread::sleep(Duration::from_millis(10));
        assert!(!toast.is_expired());
    }

    #[test]
    fn action_invoke_second_button() {
        let mut toast = Toast::new("msg")
            .action(ToastAction::new("A", "a"))
            .action(ToastAction::new("B", "b"))
            .no_animation();
        toast.handle_key(KeyEvent::Tab); // focus 0
        toast.handle_key(KeyEvent::Tab); // focus 1
        let result = toast.handle_key(KeyEvent::Enter);
        assert_eq!(result, ToastEvent::Action("b".into()));
    }

    #[test]
    fn remaining_time_with_pause() {
        let toast = Toast::new("msg")
            .duration(Duration::from_secs(10))
            .no_animation();
        let remaining = toast.remaining_time();
        assert!(remaining.is_some());
        let r = unwrap_remaining(remaining);
        assert!(r > Duration::from_secs(9));
    }

    // =========================================================================
    // Position edge cases (bd-9vqk6)
    // =========================================================================

    #[test]
    fn position_bottom_left() {
        let (x, y) = ToastPosition::BottomLeft.calculate_position(80, 24, 20, 3, 1);
        assert_eq!(x, 1);
        assert_eq!(y, 24 - 3 - 1); // 20
    }

    #[test]
    fn position_bottom_center() {
        let (x, y) = ToastPosition::BottomCenter.calculate_position(80, 24, 20, 3, 1);
        assert_eq!(x, (80 - 20) / 2); // 30
        assert_eq!(y, 24 - 3 - 1); // 20
    }

    #[test]
    fn position_toast_wider_than_terminal_saturates() {
        // Toast is wider than the terminal — x should saturate to 0, not wrap
        let (x, y) = ToastPosition::TopRight.calculate_position(20, 10, 30, 3, 1);
        assert_eq!(x, 0); // 20 - 30 = saturates to 0, then - 1 = still 0
        assert_eq!(y, 1);
    }

    #[test]
    fn position_zero_margin() {
        let (x, y) = ToastPosition::TopLeft.calculate_position(80, 24, 20, 3, 0);
        assert_eq!(x, 0);
        assert_eq!(y, 0);

        let (x, y) = ToastPosition::BottomRight.calculate_position(80, 24, 20, 3, 0);
        assert_eq!(x, 60);
        assert_eq!(y, 21);
    }

    #[test]
    fn position_toast_taller_than_terminal_saturates() {
        let (_, y) = ToastPosition::BottomLeft.calculate_position(80, 3, 20, 10, 1);
        assert_eq!(y, 0); // 3 - 10 saturates to 0, then - 1 = still 0
    }

    // =========================================================================
    // ToastIcon edge cases (bd-9vqk6)
    // =========================================================================

    #[test]
    fn icon_custom_non_ascii_falls_back_to_star() {
        let icon = ToastIcon::Custom('\u{1F525}'); // 🔥
        assert_eq!(icon.as_char(), '\u{1F525}');
        assert_eq!(icon.as_ascii(), '*');
    }

    #[test]
    fn icon_custom_ascii_preserved() {
        let icon = ToastIcon::Custom('#');
        assert_eq!(icon.as_char(), '#');
        assert_eq!(icon.as_ascii(), '#');
    }

    #[test]
    fn icon_warning_ascii_same() {
        assert_eq!(ToastIcon::Warning.as_ascii(), '!');
        assert_eq!(ToastIcon::Info.as_ascii(), 'i');
    }

    // =========================================================================
    // Default trait coverage (bd-9vqk6)
    // =========================================================================

    #[test]
    fn toast_position_default_is_top_right() {
        assert_eq!(ToastPosition::default(), ToastPosition::TopRight);
    }

    #[test]
    fn toast_icon_default_is_info() {
        assert_eq!(ToastIcon::default(), ToastIcon::Info);
    }

    #[test]
    fn toast_style_default_is_info() {
        assert_eq!(ToastStyle::default(), ToastStyle::Info);
    }

    #[test]
    fn toast_animation_phase_default_is_visible() {
        assert_eq!(ToastAnimationPhase::default(), ToastAnimationPhase::Visible);
    }

    #[test]
    fn toast_entrance_animation_default_is_slide_from_right() {
        assert_eq!(
            ToastEntranceAnimation::default(),
            ToastEntranceAnimation::SlideFromRight
        );
    }

    #[test]
    fn toast_exit_animation_default_is_fade_out() {
        assert_eq!(ToastExitAnimation::default(), ToastExitAnimation::FadeOut);
    }

    #[test]
    fn toast_easing_default_is_ease_out() {
        assert_eq!(ToastEasing::default(), ToastEasing::EaseOut);
    }

    // =========================================================================
    // Entrance animation all variants (bd-9vqk6)
    // =========================================================================

    #[test]
    fn entrance_slide_from_bottom_offset() {
        let (dx, dy) = ToastEntranceAnimation::SlideFromBottom.initial_offset(20, 5);
        assert_eq!(dx, 0);
        assert_eq!(dy, 5); // starts below
    }

    #[test]
    fn entrance_slide_from_left_offset() {
        let (dx, dy) = ToastEntranceAnimation::SlideFromLeft.initial_offset(20, 5);
        assert_eq!(dx, -20);
        assert_eq!(dy, 0);
    }

    #[test]
    fn entrance_fade_in_no_offset() {
        let (dx, dy) = ToastEntranceAnimation::FadeIn.initial_offset(20, 5);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);
    }

    #[test]
    fn entrance_none_no_offset() {
        let (dx, dy) = ToastEntranceAnimation::None.initial_offset(20, 5);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);
    }

    #[test]
    fn entrance_offset_progress_clamped() {
        // Below 0 should clamp
        let (dx, dy) = ToastEntranceAnimation::SlideFromTop.offset_at_progress(-0.5, 20, 5);
        assert_eq!(dx, 0);
        assert_eq!(dy, -5); // Same as progress 0.0

        // Above 1 should clamp
        let (dx, dy) = ToastEntranceAnimation::SlideFromTop.offset_at_progress(2.0, 20, 5);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0); // Same as progress 1.0
    }

    #[test]
    fn entrance_offset_at_half_progress() {
        let (dx, dy) = ToastEntranceAnimation::SlideFromRight.offset_at_progress(0.5, 20, 5);
        assert_eq!(dx, 10); // Half of width
        assert_eq!(dy, 0);
    }

    #[test]
    fn entrance_offsets_saturate_large_dimensions() {
        assert_eq!(
            ToastEntranceAnimation::SlideFromRight.initial_offset(u16::MAX, u16::MAX),
            (i16::MAX, 0)
        );
        assert_eq!(
            ToastEntranceAnimation::SlideFromLeft.initial_offset(u16::MAX, u16::MAX),
            (-i16::MAX, 0)
        );
        assert_eq!(
            ToastEntranceAnimation::SlideFromTop.initial_offset(u16::MAX, u16::MAX),
            (0, -i16::MAX)
        );
    }

    // =========================================================================
    // Exit animation all variants (bd-9vqk6)
    // =========================================================================

    #[test]
    fn exit_slide_to_top_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::SlideToTop.final_offset(20, 5, entrance);
        assert_eq!(dx, 0);
        assert_eq!(dy, -5);
    }

    #[test]
    fn exit_slide_to_right_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::SlideToRight.final_offset(20, 5, entrance);
        assert_eq!(dx, 20);
        assert_eq!(dy, 0);
    }

    #[test]
    fn exit_slide_to_bottom_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::SlideToBottom.final_offset(20, 5, entrance);
        assert_eq!(dx, 0);
        assert_eq!(dy, 5);
    }

    #[test]
    fn exit_slide_to_left_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::SlideToLeft.final_offset(20, 5, entrance);
        assert_eq!(dx, -20);
        assert_eq!(dy, 0);
    }

    #[test]
    fn exit_fade_out_no_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::FadeOut.final_offset(20, 5, entrance);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);
    }

    #[test]
    fn exit_none_no_offset() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::None.final_offset(20, 5, entrance);
        assert_eq!(dx, 0);
        assert_eq!(dy, 0);
    }

    #[test]
    fn exit_offset_progress_clamped() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        let (dx, dy) = ToastExitAnimation::SlideToTop.offset_at_progress(-1.0, 20, 5, entrance);
        assert_eq!((dx, dy), (0, 0)); // Clamped to 0.0

        let (dx, dy) = ToastExitAnimation::SlideToTop.offset_at_progress(5.0, 20, 5, entrance);
        assert_eq!((dx, dy), (0, -5)); // Clamped to 1.0
    }

    #[test]
    fn exit_offsets_saturate_large_dimensions() {
        let entrance = ToastEntranceAnimation::SlideFromRight;
        assert_eq!(
            ToastExitAnimation::SlideToRight.final_offset(u16::MAX, u16::MAX, entrance),
            (i16::MAX, 0)
        );
        assert_eq!(
            ToastExitAnimation::SlideToBottom.final_offset(u16::MAX, u16::MAX, entrance),
            (0, i16::MAX)
        );
        assert_eq!(
            ToastExitAnimation::SlideOut.final_offset(u16::MAX, u16::MAX, entrance),
            (-i16::MAX, 0)
        );
    }

    // =========================================================================
    // Easing function edge cases (bd-9vqk6)
    // =========================================================================

    #[test]
    fn easing_clamped_below_zero() {
        for easing in [
            ToastEasing::Linear,
            ToastEasing::EaseIn,
            ToastEasing::EaseOut,
            ToastEasing::EaseInOut,
            ToastEasing::Bounce,
        ] {
            let result = easing.apply(-0.5);
            assert!(
                (result - 0.0).abs() < 0.001,
                "{easing:?} at -0.5 should clamp to 0"
            );
        }
    }

    #[test]
    fn easing_clamped_above_one() {
        for easing in [
            ToastEasing::Linear,
            ToastEasing::EaseIn,
            ToastEasing::EaseOut,
            ToastEasing::EaseInOut,
            ToastEasing::Bounce,
        ] {
            let result = easing.apply(1.5);
            assert!(
                (result - 1.0).abs() < 0.001,
                "{easing:?} at 1.5 should clamp to 1"
            );
        }
    }

    #[test]
    fn easing_ease_in_out_first_half() {
        let result = ToastEasing::EaseInOut.apply(0.25);
        assert!(
            result < 0.25,
            "EaseInOut at 0.25 should be < 0.25 (accelerating)"
        );
    }

    #[test]
    fn easing_ease_in_out_second_half() {
        let result = ToastEasing::EaseInOut.apply(0.75);
        assert!(
            result > 0.75,
            "EaseInOut at 0.75 should be > 0.75 (decelerating)"
        );
    }

    #[test]
    fn easing_bounce_monotonic_at_key_points() {
        let d1 = 2.75;
        // Sample all four branches of the bounce function
        let t1 = 0.2 / d1; // first branch
        let t2 = 1.5 / d1; // second branch
        let t3 = 2.3 / d1; // third branch
        let t4 = 2.7 / d1; // fourth branch

        let v1 = ToastEasing::Bounce.apply(t1);
        let v2 = ToastEasing::Bounce.apply(t2);
        let v3 = ToastEasing::Bounce.apply(t3);
        let v4 = ToastEasing::Bounce.apply(t4);

        assert!((0.0..=1.0).contains(&v1), "branch 1: {v1}");
        assert!((0.0..=1.0).contains(&v2), "branch 2: {v2}");
        assert!((0.0..=1.0).contains(&v3), "branch 3: {v3}");
        assert!((0.0..=1.0).contains(&v4), "branch 4: {v4}");
    }

    // =========================================================================
    // Animation state transitions (bd-9vqk6)
    // =========================================================================

    #[test]
    fn animation_state_tick_entering_to_visible() {
        let config = ToastAnimationConfig {
            entrance_duration: Duration::ZERO, // Instant transition
            ..ToastAnimationConfig::default()
        };
        let mut state = ToastAnimationState::new();
        assert_eq!(state.phase, ToastAnimationPhase::Entering);

        let changed = state.tick(&config);
        assert!(changed, "Phase should change from Entering to Visible");
        assert_eq!(state.phase, ToastAnimationPhase::Visible);
    }

    #[test]
    fn animation_state_tick_exiting_to_hidden() {
        let config = ToastAnimationConfig {
            exit_duration: Duration::ZERO,
            ..ToastAnimationConfig::default()
        };
        let mut state = ToastAnimationState::new();
        state.transition_to(ToastAnimationPhase::Exiting);

        let changed = state.tick(&config);
        assert!(changed, "Phase should change from Exiting to Hidden");
        assert_eq!(state.phase, ToastAnimationPhase::Hidden);
    }

    #[test]
    fn animation_state_tick_visible_no_change() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.transition_to(ToastAnimationPhase::Visible);

        let changed = state.tick(&config);
        assert!(!changed, "Visible phase should not auto-transition");
        assert_eq!(state.phase, ToastAnimationPhase::Visible);
    }

    #[test]
    fn animation_state_tick_hidden_no_change() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.transition_to(ToastAnimationPhase::Hidden);

        let changed = state.tick(&config);
        assert!(!changed);
        assert_eq!(state.phase, ToastAnimationPhase::Hidden);
    }

    #[test]
    fn animation_state_start_exit_reduced_motion_goes_to_hidden() {
        let mut state = ToastAnimationState::with_reduced_motion();
        assert_eq!(state.phase, ToastAnimationPhase::Visible);
        state.start_exit();
        assert_eq!(state.phase, ToastAnimationPhase::Hidden);
    }

    #[test]
    fn animation_state_is_complete() {
        let mut state = ToastAnimationState::new();
        assert!(!state.is_complete());
        state.transition_to(ToastAnimationPhase::Hidden);
        assert!(state.is_complete());
    }

    // =========================================================================
    // Animation offset and opacity in all phases (bd-9vqk6)
    // =========================================================================

    #[test]
    fn animation_offset_visible_is_zero() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Visible;
        let (dx, dy) = state.current_offset(&config, 20, 5);
        assert_eq!((dx, dy), (0, 0));
    }

    #[test]
    fn animation_offset_hidden_is_zero() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Hidden;
        let (dx, dy) = state.current_offset(&config, 20, 5);
        assert_eq!((dx, dy), (0, 0));
    }

    #[test]
    fn animation_offset_reduced_motion_always_zero() {
        let config = ToastAnimationConfig::default();
        let state = ToastAnimationState::with_reduced_motion();
        let (dx, dy) = state.current_offset(&config, 20, 5);
        assert_eq!((dx, dy), (0, 0));
    }

    #[test]
    fn animation_opacity_visible_is_one() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Visible;
        assert!((state.current_opacity(&config) - 1.0).abs() < 0.001);
    }

    #[test]
    fn animation_opacity_hidden_is_zero() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Hidden;
        assert!((state.current_opacity(&config) - 0.0).abs() < 0.001);
    }

    #[test]
    fn animation_opacity_reduced_motion_visible_is_one() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::with_reduced_motion();
        state.phase = ToastAnimationPhase::Visible;
        assert!((state.current_opacity(&config) - 1.0).abs() < 0.001);
    }

    #[test]
    fn animation_opacity_reduced_motion_hidden_is_zero() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState::with_reduced_motion();
        state.phase = ToastAnimationPhase::Hidden;
        assert!((state.current_opacity(&config) - 0.0).abs() < 0.001);
    }

    #[test]
    fn animation_opacity_exiting_non_fade_is_one() {
        let config = ToastAnimationConfig {
            exit: ToastExitAnimation::SlideOut,
            ..ToastAnimationConfig::default()
        };
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Exiting;
        // Non-FadeOut exit keeps opacity at 1.0
        assert!((state.current_opacity(&config) - 1.0).abs() < 0.001);
    }

    #[test]
    fn animation_opacity_entering_non_fade_is_one() {
        let config = ToastAnimationConfig {
            entrance: ToastEntranceAnimation::SlideFromTop,
            ..ToastAnimationConfig::default()
        };
        let mut state = ToastAnimationState::new();
        state.phase = ToastAnimationPhase::Entering;
        // Non-FadeIn entrance keeps opacity at 1.0
        assert!((state.current_opacity(&config) - 1.0).abs() < 0.001);
    }

    // =========================================================================
    // Toast API coverage (bd-9vqk6)
    // =========================================================================

    #[test]
    fn toast_with_id() {
        let toast = Toast::with_id(ToastId::new(42), "Custom ID");
        assert_eq!(toast.id, ToastId::new(42));
        assert_eq!(toast.content.message, "Custom ID");
    }

    #[test]
    fn toast_tick_animation_returns_true_on_phase_change() {
        let mut toast = Toast::new("Test").entrance_duration(Duration::ZERO);
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Entering);
        let changed = toast.tick_animation();
        assert!(changed);
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Visible);
    }

    #[test]
    fn toast_tick_animation_returns_false_when_stable() {
        let mut toast = Toast::new("Test").no_animation();
        assert_eq!(toast.state.animation.phase, ToastAnimationPhase::Visible);
        let changed = toast.tick_animation();
        assert!(!changed);
    }

    #[test]
    fn toast_animation_phase_accessor() {
        let toast = Toast::new("Test").no_animation();
        assert_eq!(toast.animation_phase(), ToastAnimationPhase::Visible);
    }

    #[test]
    fn toast_animation_opacity_accessor() {
        let toast = Toast::new("Test").no_animation();
        assert!((toast.animation_opacity() - 1.0).abs() < 0.001);
    }

    #[test]
    fn toast_remaining_time_persistent_is_none() {
        let toast = Toast::new("msg").persistent().no_animation();
        assert!(toast.remaining_time().is_none());
    }

    #[test]
    fn toast_dismiss_twice_idempotent() {
        let mut toast = Toast::new("msg").no_animation();
        toast.state.animation.reduced_motion = false;
        toast.dismiss();
        assert!(toast.state.dismissed);
        let phase_after_first = toast.state.animation.phase;
        toast.dismiss(); // Should not change phase again
        assert_eq!(toast.state.animation.phase, phase_after_first);
    }

    #[test]
    fn toast_non_dismissable_esc_noop() {
        let mut toast = Toast::new("msg").dismissable(false).no_animation();
        let result = toast.handle_key(KeyEvent::Esc);
        assert_eq!(result, ToastEvent::None);
        assert!(toast.is_visible());
    }

    #[test]
    fn toast_margin_builder() {
        let toast = Toast::new("msg").margin(5);
        assert_eq!(toast.config.margin, 5);
    }

    #[test]
    fn toast_with_icon_style_builder() {
        let style = Style::new().italic();
        let toast = Toast::new("msg").with_icon_style(style);
        assert_eq!(toast.icon_style, style);
    }

    #[test]
    fn toast_with_title_style_builder() {
        let style = Style::new().bold();
        let toast = Toast::new("msg").with_title_style(style);
        assert_eq!(toast.title_style, style);
    }

    // =========================================================================
    // ToastConfig defaults (bd-9vqk6)
    // =========================================================================

    #[test]
    fn toast_config_default_values() {
        let config = ToastConfig::default();
        assert_eq!(config.position, ToastPosition::TopRight);
        assert_eq!(config.duration, Some(Duration::from_secs(5)));
        assert!(!config.duration_explicit);
        assert_eq!(config.style_variant, ToastStyle::Info);
        assert_eq!(config.max_width, 50);
        assert_eq!(config.margin, 1);
        assert!(config.dismissable);
    }

    // =========================================================================
    // ToastAnimationConfig (bd-9vqk6)
    // =========================================================================

    #[test]
    fn animation_config_none_fields() {
        let config = ToastAnimationConfig::none();
        assert_eq!(config.entrance, ToastEntranceAnimation::None);
        assert_eq!(config.exit, ToastExitAnimation::None);
        assert_eq!(config.entrance_duration, Duration::ZERO);
        assert_eq!(config.exit_duration, Duration::ZERO);
        assert!(config.is_disabled());
    }

    #[test]
    fn animation_config_is_disabled_false_for_default() {
        let config = ToastAnimationConfig::default();
        assert!(!config.is_disabled());
    }

    // =========================================================================
    // ToastId and trait coverage (bd-9vqk6)
    // =========================================================================

    #[test]
    fn toast_id_hash_consistent() {
        use std::collections::HashSet;
        let mut set = HashSet::new();
        set.insert(ToastId::new(1));
        set.insert(ToastId::new(2));
        set.insert(ToastId::new(1)); // Duplicate
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn toast_id_debug() {
        let id = ToastId::new(42);
        let dbg = format!("{:?}", id);
        assert!(dbg.contains("42"), "Debug: {dbg}");
    }

    #[test]
    fn toast_event_debug_clone() {
        let event = ToastEvent::Action("test".into());
        let dbg = format!("{:?}", event);
        assert!(dbg.contains("Action"), "Debug: {dbg}");
        let cloned = event.clone();
        assert_eq!(cloned, ToastEvent::Action("test".into()));
    }

    #[test]
    fn key_event_traits() {
        let key = KeyEvent::Tab;
        let copy = key; // Copy
        assert_eq!(key, copy);
        let dbg = format!("{:?}", key);
        assert!(dbg.contains("Tab"), "Debug: {dbg}");
    }

    // =========================================================================
    // Tick with reduced motion in entering phase (bd-9vqk6)
    // =========================================================================

    #[test]
    fn animation_tick_entering_reduced_motion_transitions_immediately() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState {
            phase: ToastAnimationPhase::Entering,
            phase_started: Instant::now(),
            reduced_motion: true,
        };
        // With reduced_motion, entering duration is treated as ZERO → immediate transition
        let changed = state.tick(&config);
        assert!(changed);
        assert_eq!(state.phase, ToastAnimationPhase::Visible);
    }

    #[test]
    fn animation_tick_exiting_reduced_motion_transitions_immediately() {
        let config = ToastAnimationConfig::default();
        let mut state = ToastAnimationState {
            phase: ToastAnimationPhase::Exiting,
            phase_started: Instant::now(),
            reduced_motion: true,
        };
        let changed = state.tick(&config);
        assert!(changed);
        assert_eq!(state.phase, ToastAnimationPhase::Hidden);
    }

    #[test]
    fn render_tight_height_with_title_and_actions_preserves_bottom_border_and_bounds() {
        let toast = Toast::new("Saved file")
            .title("Notice")
            .icon(ToastIcon::Success)
            .action(ToastAction::new("Undo", "undo"));
        let area = Rect::new(0, 0, 24, 3);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(24, 5, &mut pool);
        let mut builder = A11yTreeBuilder::new();
        frame.set_a11y(&mut builder);

        // Sentinel row below the toast area must stay untouched.
        for x in 0..24 {
            frame.buffer.set_fast(x, 3, Cell::from_char('X'));
        }

        toast.render(area, &mut frame);
        frame.finish_a11y();

        // Bottom border on y=2 must remain intact (not overwritten by message/actions).
        assert_eq!(cell_at(&frame, 0, 2).content.as_char(), Some('\u{2514}'));
        assert_eq!(cell_at(&frame, 1, 2).content.as_char(), Some('\u{2500}'));
        assert_eq!(cell_at(&frame, 2, 2).content.as_char(), Some('\u{2500}'));
        // Row below the toast area must remain untouched.
        for x in 0..24 {
            assert_eq!(cell_at(&frame, x, 3).content.as_char(), Some('X'));
        }
        // Hidden actions must not emit out-of-bounds a11y button nodes.
        let tree = builder.build();
        assert_eq!(
            tree.nodes()
                .filter(|node| node.role == A11yRole::Button)
                .count(),
            0
        );
    }

    #[test]
    fn mouse_click_invokes_action_button_or_dismisses_toast_and_registers_hits() {
        let mut toast = Toast::new("Connection failed")
            .title("Error")
            .action(ToastAction::new("Retry", "retry"))
            .action(ToastAction::new("Ignore", "ignore"))
            .hit_id(HitId::new(55))
            .no_animation();
        let area = Rect::new(4, 2, 30, 6);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(40, 12, &mut pool);
        toast.render(area, &mut frame);

        // Action row sits at y = area.y + 3 (border + title + message).
        let retry_x = area.x + 2;
        let action_y = area.y + 3;
        assert_eq!(
            frame.hit_test(retry_x, action_y),
            Some((HitId::new(55), HitRegion::Button, 1))
        );
        assert_eq!(
            frame.hit_test(area.x + 1, area.y + 1),
            Some((HitId::new(55), HitRegion::Content, 0))
        );

        let click_retry =
            MouseEvent::new(MouseEventKind::Down(MouseButton::Left), retry_x, action_y);
        assert_eq!(
            toast.handle_mouse(&click_retry),
            ToastEvent::Action("retry".to_string())
        );
        assert!(toast.state.dismissed);

        // Body click on a dismissable toast dismisses it.
        let mut body_toast = Toast::new("Saved").no_animation();
        body_toast.render(area, &mut frame);
        let click_body = MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            area.x + 2,
            area.y + 1,
        );
        assert_eq!(body_toast.handle_mouse(&click_body), ToastEvent::Dismissed);
        assert!(body_toast.state.dismissed);
    }

    #[test]
    fn rtl_toast_mirrors_icon_title_and_action_hit_regions() {
        let mut toast = Toast::new("Saved")
            .title("OK")
            .icon(ToastIcon::Success)
            .action(ToastAction::new("Undo", "undo"))
            .hit_id(HitId::new(56))
            .no_animation();
        let area = Rect::new(0, 0, 20, 5);
        let mut pool = GraphemePool::new();
        let mut frame = Frame::with_hit_grid(20, 5, &mut pool);
        frame.set_text_direction(ftui_render::frame::TextDirection::Rtl);
        toast.render(area, &mut frame);

        let bounds = toast.last_area();
        let content_right = bounds.right().saturating_sub(1);
        // Title "OK" sits right-aligned inside the toast.
        assert_eq!(
            frame
                .buffer
                .get(content_right - 1, 1)
                .unwrap()
                .content
                .as_char(),
            Some('K')
        );
        // Icon sits at the right edge of the message row.
        assert_eq!(
            frame
                .buffer
                .get(content_right - 1, 2)
                .unwrap()
                .content
                .as_char(),
            Some('\u{2713}')
        );
        // Clicking the right-aligned [Undo] button triggers the action.
        assert_eq!(
            frame.hit_test(content_right - 2, 3),
            Some((HitId::new(56), HitRegion::Button, 1))
        );
        let click = MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            content_right - 2,
            3,
        );
        assert_eq!(
            toast.handle_mouse(&click),
            ToastEvent::Action("undo".to_string())
        );

        // At Skeleton degradation, render clears last_area so invisible toast isn't clickable.
        let mut skel_toast = Toast::new("Hidden").no_animation();
        let mut skel_frame = Frame::new(20, 5, &mut pool);
        skel_frame.buffer.degradation = ftui_render::budget::DegradationLevel::Skeleton;
        skel_toast.render(area, &mut skel_frame);
        assert!(skel_toast.last_area().is_empty());
        assert_eq!(
            skel_toast.handle_mouse(&MouseEvent::new(
                MouseEventKind::Down(MouseButton::Left),
                1,
                1
            )),
            ToastEvent::None
        );
    }
}
