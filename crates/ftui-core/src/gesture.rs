#![forbid(unsafe_code)]

//! Gesture recognition: transforms raw terminal events into semantic events.
//!
//! [`GestureRecognizer`] is a stateful processor that converts raw [`Event`]
//! sequences (mouse clicks, key presses, etc.) into high-level [`SemanticEvent`]s
//! (double-click, drag, chord, etc.).
//!
//! # State Machine
//!
//! The recognizer tracks several concurrent state machines:
//!
//! - **Click detector**: Tracks consecutive clicks at the same position to emit
//!   `Click`, `DoubleClick`, or `TripleClick`.
//! - **Drag detector**: Monitors mouse-down → move → mouse-up sequences,
//!   emitting `DragStart` / `DragMove` / `DragEnd` / `DragCancel`.
//! - **Long press detector**: Fires when mouse is held stationary beyond a threshold.
//! - **Swipe detector**: Classifies a finished drag as a `Swipe` when it moved
//!   fast enough along one axis (see [`GestureConfig::swipe_velocity_threshold`]).
//! - **Chord detector**: Accumulates modifier+key sequences within a timeout window.
//!
//! # Invariants
//!
//! 1. Drag and Click never both emit for the same mouse-down → mouse-up interaction.
//!    If a drag starts, the mouse-up produces `DragEnd`, not `Click`.
//! 2. Click multiplicity is monotonically increasing within a multi-click window:
//!    `Click` → `DoubleClick` → `TripleClick`.
//! 3. `Chord` sequences are always non-empty.
//! 4. After `reset()`, all state machines return to their initial idle state.
//! 5. `DragCancel` is emitted if Escape is pressed during a drag.
//! 6. `Swipe` is only emitted immediately after the `DragEnd` of the same
//!    interaction, so a cancelled drag never produces one, and its velocity is
//!    finite and non-negative.
//!
//! # Failure Modes
//!
//! - If the chord timeout expires mid-sequence, the chord buffer is cleared and
//!   no `Chord` event is emitted (raw keys are still delivered by the caller).
//! - If focus is lost during a drag, the caller should call `reset()` which will
//!   not emit `DragCancel` (the caller handles focus-loss cancellation).

use web_time::{Duration, Instant};

use crate::event::{Event, KeyCode, KeyEventKind, Modifiers, MouseButton, MouseEventKind};
use crate::semantic_event::{ChordKey, Position, SemanticEvent, SwipeDirection};

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

/// Thresholds and timeouts for gesture recognition.
#[derive(Debug, Clone)]
pub struct GestureConfig {
    /// Time window for double/triple click detection (default: 300ms).
    pub multi_click_timeout: Duration,
    /// Duration before a stationary mouse-down triggers long press (default: 500ms).
    pub long_press_threshold: Duration,
    /// Minimum manhattan distance (cells) before a drag starts (default: 3).
    pub drag_threshold: u16,
    /// Time window for chord key sequence completion (default: 1000ms).
    pub chord_timeout: Duration,
    /// Minimum velocity (cells/sec) for swipe detection (default: 50.0).
    ///
    /// When a drag is released, its net displacement from the mouse-down
    /// position is taken along the dominant axis; a perfect diagonal, or a net
    /// distance below `drag_threshold`, is not a swipe. Velocity is that
    /// distance over the time from the drag's first movement to the release,
    /// so pausing before a flick does not slow it down. At or above this
    /// threshold the release emits `Swipe` right after `DragEnd`.
    pub swipe_velocity_threshold: f32,
    /// Position tolerance for multi-click detection (manhattan distance, default: 1).
    pub click_tolerance: u16,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            multi_click_timeout: Duration::from_millis(300),
            long_press_threshold: Duration::from_millis(500),
            drag_threshold: 3,
            chord_timeout: Duration::from_millis(1000),
            swipe_velocity_threshold: 50.0,
            click_tolerance: 1,
        }
    }
}

// ---------------------------------------------------------------------------
// Internal state
// ---------------------------------------------------------------------------

/// Timestamp representation allowing [`GestureRecognizer`] to operate on either
/// wall-clock [`Instant`]s (native terminal loop) or deterministic [`Duration`]
/// offsets (WASM [`StepProgram`](https://docs.rs/ftui-web) and simulators).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GestureTime {
    Instant(Instant),
    Offset(Duration),
}

impl GestureTime {
    fn saturating_duration_since(self, earlier: Self) -> Duration {
        match (self, earlier) {
            (Self::Instant(later), Self::Instant(prev)) => later.saturating_duration_since(prev),
            (Self::Offset(later), Self::Offset(prev)) => later.saturating_sub(prev),
            _ => Duration::ZERO,
        }
    }
}

/// Tracks click timing for multi-click detection.
#[derive(Debug, Clone)]
struct ClickState {
    pos: Position,
    button: MouseButton,
    time: GestureTime,
    count: u8,
}

/// Tracks an ongoing or potential drag.
#[derive(Debug, Clone)]
struct DragTracker {
    start_pos: Position,
    button: MouseButton,
    last_pos: Position,
    started: bool,
    /// When the pointer first moved with the button held; swipe velocity is
    /// measured from here rather than from the press.
    first_move: Option<GestureTime>,
}

// ---------------------------------------------------------------------------
// GestureRecognizer
// ---------------------------------------------------------------------------

/// Stateful gesture recognizer that transforms raw events into semantic events.
///
/// Call [`process`](GestureRecognizer::process) (or [`process_at`](GestureRecognizer::process_at)
/// with a deterministic clock) for each incoming [`Event`].
/// Call [`check_long_press`](GestureRecognizer::check_long_press) (or
/// [`check_long_press_at`](GestureRecognizer::check_long_press_at)) periodically
/// (e.g., on tick or clock advance) to detect long-press gestures.
pub struct GestureRecognizer {
    config: GestureConfig,

    // Click tracking
    last_click: Option<ClickState>,

    // Drag tracking
    mouse_down: Option<(Position, MouseButton, GestureTime)>,
    drag: Option<DragTracker>,

    // Long press tracking
    long_press_pos: Option<(Position, GestureTime)>,
    long_press_fired: bool,

    // Chord tracking
    chord_buffer: Vec<ChordKey>,
    chord_start: Option<GestureTime>,
}

impl std::fmt::Debug for GestureRecognizer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GestureRecognizer")
            .field("dragging", &self.is_dragging())
            .field("chord_len", &self.chord_buffer.len())
            .finish()
    }
}

impl GestureRecognizer {
    /// Create a new gesture recognizer with the given configuration.
    #[must_use]
    pub fn new(config: GestureConfig) -> Self {
        Self {
            config,
            last_click: None,
            mouse_down: None,
            drag: None,
            long_press_pos: None,
            long_press_fired: false,
            chord_buffer: Vec::with_capacity(4),
            chord_start: None,
        }
    }

    /// Process a raw event, returning any semantic events produced.
    ///
    /// Most events produce 0 or 1 semantic events. A mouse-up after a
    /// multi-click sequence may produce both a `Click` and a `DoubleClick`.
    #[inline]
    pub fn process(&mut self, event: &Event, now: Instant) -> Vec<SemanticEvent> {
        self.process_time(event, GestureTime::Instant(now))
    }

    /// Process a raw event against a deterministic monotonic [`Duration`] clock.
    ///
    /// Equivalent to [`process`](Self::process) without touching wall-clock
    /// `Instant::now()`, suitable for WASM and deterministic test simulators.
    #[inline]
    pub fn process_at(&mut self, event: &Event, elapsed: Duration) -> Vec<SemanticEvent> {
        self.process_time(event, GestureTime::Offset(elapsed))
    }

    fn process_time(&mut self, event: &Event, now: GestureTime) -> Vec<SemanticEvent> {
        let mut out = Vec::with_capacity(2);

        // Expire stale chord
        self.expire_chord(now);

        match event {
            Event::Mouse(mouse) => {
                let pos = Position::new(mouse.x, mouse.y);
                match mouse.kind {
                    MouseEventKind::Down(button) => {
                        self.on_mouse_down(pos, button, now, &mut out);
                    }
                    MouseEventKind::Up(button) => {
                        self.on_mouse_up(pos, button, now, &mut out);
                    }
                    MouseEventKind::Drag(button) => {
                        self.on_mouse_drag(pos, button, now, &mut out);
                    }
                    MouseEventKind::Moved => {
                        // Movement without button cancels long press
                        self.long_press_pos = None;
                    }
                    _ => {}
                }
            }
            Event::Key(key) => {
                if key.kind != KeyEventKind::Press {
                    return out;
                }

                // Escape cancels drag
                if key.code == KeyCode::Escape {
                    if let Some(drag) = self.drag.take()
                        && drag.started
                    {
                        out.push(SemanticEvent::DragCancel);
                    }
                    self.mouse_down = None;
                    self.long_press_pos = None;
                    self.chord_buffer.clear();
                    self.chord_start = None;
                    return out;
                }

                // Chord detection: modifier+key combinations
                let has_modifier = key
                    .modifiers
                    .intersects(Modifiers::CTRL | Modifiers::ALT | Modifiers::SUPER);

                if has_modifier {
                    let chord_key = ChordKey::new(key.code, key.modifiers);
                    if self.chord_buffer.is_empty() {
                        self.chord_start = Some(now);
                    }
                    self.chord_buffer.push(chord_key);

                    // Emit chord after each addition (caller can decide if complete).
                    // A chord of length 1 is just a modified key; length ≥2 is a sequence.
                    if self.chord_buffer.len() >= 2 {
                        out.push(SemanticEvent::Chord {
                            sequence: self.chord_buffer.clone(),
                        });
                        self.chord_buffer.clear();
                        self.chord_start = None;
                    }
                } else {
                    // Non-modifier key clears any in-progress chord
                    self.chord_buffer.clear();
                    self.chord_start = None;
                }
            }
            Event::Focus(false) => {
                // Focus loss: reset drag and long press
                if let Some(drag) = self.drag.take()
                    && drag.started
                {
                    out.push(SemanticEvent::DragCancel);
                }
                self.mouse_down = None;
                self.long_press_pos = None;
                self.long_press_fired = false;
            }
            _ => {}
        }

        out
    }

    /// Check for long press timeout. Call periodically (e.g., on tick).
    ///
    /// Returns `Some(LongPress { .. })` if the mouse has been held stationary
    /// beyond the configured threshold.
    #[inline]
    pub fn check_long_press(&mut self, now: Instant) -> Option<SemanticEvent> {
        self.check_long_press_time(GestureTime::Instant(now))
    }

    /// Check for long press timeout against a deterministic monotonic [`Duration`] clock.
    #[inline]
    pub fn check_long_press_at(&mut self, elapsed: Duration) -> Option<SemanticEvent> {
        self.check_long_press_time(GestureTime::Offset(elapsed))
    }

    fn check_long_press_time(&mut self, now: GestureTime) -> Option<SemanticEvent> {
        if self.long_press_fired {
            return None;
        }
        if let Some((pos, down_time)) = self.long_press_pos {
            let elapsed = now.saturating_duration_since(down_time);
            if elapsed >= self.config.long_press_threshold {
                self.long_press_fired = true;
                return Some(SemanticEvent::LongPress {
                    pos,
                    duration: elapsed,
                });
            }
        }
        None
    }

    /// When a pending stationary press becomes a long press (`None` when no
    /// press is pending or it already fired). A runtime wakes at this instant
    /// to call [`Self::check_long_press`], so long presses need no tick rate.
    #[must_use]
    pub fn long_press_deadline(&self) -> Option<Instant> {
        if self.long_press_fired {
            return None;
        }
        match self.long_press_pos {
            Some((_, GestureTime::Instant(down_time))) => {
                down_time.checked_add(self.config.long_press_threshold)
            }
            _ => None,
        }
    }

    /// Deterministic deadline for a pending stationary press recorded via
    /// [`process_at`](Self::process_at).
    #[must_use]
    pub fn long_press_deadline_at(&self) -> Option<Duration> {
        if self.long_press_fired {
            return None;
        }
        match self.long_press_pos {
            Some((_, GestureTime::Offset(down_time))) => {
                down_time.checked_add(self.config.long_press_threshold)
            }
            _ => None,
        }
    }

    /// Whether a drag is currently in progress.
    #[inline]
    #[must_use]
    pub fn is_dragging(&self) -> bool {
        self.drag.as_ref().is_some_and(|d| d.started)
    }

    /// Reset all gesture state to initial idle.
    pub fn reset(&mut self) {
        self.last_click = None;
        self.mouse_down = None;
        self.drag = None;
        self.long_press_pos = None;
        self.long_press_fired = false;
        self.chord_buffer.clear();
        self.chord_start = None;
    }

    /// Get a reference to the current configuration.
    #[inline]
    #[must_use]
    pub fn config(&self) -> &GestureConfig {
        &self.config
    }

    /// Update the configuration.
    pub fn set_config(&mut self, config: GestureConfig) {
        self.config = config;
    }
}

// ---------------------------------------------------------------------------
// Internal event handlers
// ---------------------------------------------------------------------------

impl GestureRecognizer {
    fn on_mouse_down(
        &mut self,
        pos: Position,
        button: MouseButton,
        now: GestureTime,
        _out: &mut Vec<SemanticEvent>,
    ) {
        self.mouse_down = Some((pos, button, now));
        self.drag = Some(DragTracker {
            start_pos: pos,
            button,
            last_pos: pos,
            started: false,
            first_move: None,
        });
        self.long_press_pos = Some((pos, now));
        self.long_press_fired = false;
    }

    fn on_mouse_up(
        &mut self,
        pos: Position,
        button: MouseButton,
        now: GestureTime,
        out: &mut Vec<SemanticEvent>,
    ) {
        // Ignore releases from unrelated buttons while another button owns the
        // active drag or press so a stray release cannot end a drag or cancel a
        // pending press/long-press.
        if let Some(ref drag) = self.drag {
            if drag.button != button {
                return;
            }
        } else if let Some((_, down_button, _)) = self.mouse_down
            && down_button != button
        {
            return;
        }

        self.long_press_pos = None;
        self.long_press_fired = false;

        // If we were dragging, emit DragEnd, then Swipe if it was fast enough
        if let Some(drag) = self.drag.take()
            && drag.started
        {
            out.push(SemanticEvent::DragEnd {
                start: drag.start_pos,
                end: pos,
            });
            if let Some(swipe) = self.classify_swipe(&drag, pos, now) {
                out.push(swipe);
            }
            self.mouse_down = None;
            return;
        }

        // Not a drag. A click is a press and its release: a release with no
        // press recorded (pressed outside the window, before a focus loss or
        // a reset) or of a different button must not click whatever is
        // under the pointer now.
        let pressed = self.mouse_down.take();
        if !matches!(pressed, Some((_, down_button, _)) if down_button == button) {
            return;
        }

        // Multi-click detection
        let click_count = if let Some(ref last) = self.last_click {
            if last.button == button
                && last.pos.manhattan_distance(pos) <= u32::from(self.config.click_tolerance)
                && now.saturating_duration_since(last.time) <= self.config.multi_click_timeout
                && last.count < 3
            {
                last.count + 1
            } else {
                1
            }
        } else {
            1
        };

        self.last_click = Some(ClickState {
            pos,
            button,
            time: now,
            count: click_count,
        });

        match click_count {
            1 => out.push(SemanticEvent::Click { pos, button }),
            2 => out.push(SemanticEvent::DoubleClick { pos, button }),
            3 => out.push(SemanticEvent::TripleClick { pos, button }),
            _ => out.push(SemanticEvent::Click { pos, button }),
        }
    }

    fn on_mouse_drag(
        &mut self,
        pos: Position,
        button: MouseButton,
        now: GestureTime,
        out: &mut Vec<SemanticEvent>,
    ) {
        // Ignore drag events from unrelated buttons so they cannot hijack the
        // active drag tracker or cancel the active button's long-press.
        if let Some(ref drag) = self.drag
            && drag.button != button
        {
            return;
        }

        // Cancel long press on movement for the active button
        self.long_press_pos = None;

        let Some(ref mut drag) = self.drag else {
            // Drag without prior mouse-down: create tracker
            self.drag = Some(DragTracker {
                start_pos: pos,
                button,
                last_pos: pos,
                started: false,
                first_move: Some(now),
            });
            return;
        };
        drag.first_move.get_or_insert(now);

        if !drag.started {
            // Check if we've moved past the drag threshold
            let distance = drag.start_pos.manhattan_distance(pos);
            if distance >= u32::from(self.config.drag_threshold) {
                drag.started = true;
                out.push(SemanticEvent::DragStart {
                    pos: drag.start_pos,
                    button: drag.button,
                });
            }
        }

        if drag.started {
            // Subtract in i32, then saturate to the delta's i16. Casting each
            // u16 to i16 first wrapped coordinates past 32767 negative, so a
            // one-cell move from 32767 to 32768 overflowed (a debug panic).
            let axis = |now: u16, before: u16| {
                let d = i32::from(now) - i32::from(before);
                i16::try_from(d).unwrap_or(if d < 0 { i16::MIN } else { i16::MAX })
            };
            let delta = (axis(pos.x, drag.last_pos.x), axis(pos.y, drag.last_pos.y));
            out.push(SemanticEvent::DragMove {
                start: drag.start_pos,
                current: pos,
                delta,
            });
        }

        drag.last_pos = pos;
    }

    /// A released drag is a swipe when its net displacement is clearly along
    /// one axis, at least `drag_threshold` cells long, and covered at
    /// `swipe_velocity_threshold` cells/sec or faster.
    fn classify_swipe(
        &self,
        drag: &DragTracker,
        end: Position,
        now: GestureTime,
    ) -> Option<SemanticEvent> {
        let dx = i32::from(end.x) - i32::from(drag.start_pos.x);
        let dy = i32::from(end.y) - i32::from(drag.start_pos.y);
        let direction = match dx.abs().cmp(&dy.abs()) {
            std::cmp::Ordering::Greater if dx > 0 => SwipeDirection::Right,
            std::cmp::Ordering::Greater => SwipeDirection::Left,
            std::cmp::Ordering::Less if dy > 0 => SwipeDirection::Down,
            std::cmp::Ordering::Less => SwipeDirection::Up,
            // A perfect diagonal (or no net movement) has no cardinal direction.
            std::cmp::Ordering::Equal => return None,
        };
        // Both coordinates are u16, so the dominant-axis distance fits.
        let distance = u16::try_from(dx.abs().max(dy.abs())).unwrap_or(u16::MAX);
        if distance < self.config.drag_threshold {
            return None;
        }
        // At least 1ms, so a release in the same instant as the first move
        // (synthetic input) yields a large finite velocity, not infinity.
        let elapsed = now
            .saturating_duration_since(drag.first_move?)
            .max(Duration::from_millis(1));
        let velocity = f32::from(distance) / elapsed.as_secs_f32();
        (velocity >= self.config.swipe_velocity_threshold).then_some(SemanticEvent::Swipe {
            direction,
            distance,
            velocity,
        })
    }

    fn expire_chord(&mut self, now: GestureTime) {
        if let Some(start) = self.chord_start
            && now.saturating_duration_since(start) > self.config.chord_timeout
        {
            self.chord_buffer.clear();
            self.chord_start = None;
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{KeyEvent, MouseEvent};

    fn now() -> Instant {
        Instant::now()
    }

    fn mouse_down(x: u16, y: u16, button: MouseButton) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Down(button),
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    fn mouse_up(x: u16, y: u16, button: MouseButton) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Up(button),
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    fn mouse_drag(x: u16, y: u16, button: MouseButton) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Drag(button),
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    fn key_press(code: KeyCode, modifiers: Modifiers) -> Event {
        Event::Key(KeyEvent {
            code,
            modifiers,
            kind: KeyEventKind::Press,
        })
    }

    fn esc() -> Event {
        key_press(KeyCode::Escape, Modifiers::NONE)
    }

    const MS_50: Duration = Duration::from_millis(50);
    const MS_100: Duration = Duration::from_millis(100);
    const MS_200: Duration = Duration::from_millis(200);
    const MS_500: Duration = Duration::from_millis(500);
    const MS_600: Duration = Duration::from_millis(600);

    // --- Click tests ---

    #[test]
    fn single_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        assert!(events.is_empty());

        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SemanticEvent::Click {
                pos: Position { x: 5, y: 5 },
                button: MouseButton::Left,
            }
        ));
    }

    #[test]
    fn double_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click within timeout
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn triple_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_100);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_200);

        // Third click
        gr.process(
            &mouse_down(5, 5, MouseButton::Left),
            t + Duration::from_millis(250),
        );
        let events = gr.process(
            &mouse_up(5, 5, MouseButton::Left),
            t + Duration::from_millis(280),
        );

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::TripleClick { .. }));
    }

    #[test]
    fn double_click_timeout_resets_to_single() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click AFTER timeout (>300ms)
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_500);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_600);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn different_position_resets_click_count() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click at (5, 5)
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click at (20, 20) — different position
        gr.process(&mouse_down(20, 20, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(20, 20, MouseButton::Left), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn different_button_resets_click_count() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Left click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Right click at same position
        gr.process(&mouse_down(5, 5, MouseButton::Right), t + MS_100);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Right), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SemanticEvent::Click {
                button: MouseButton::Right,
                ..
            }
        ));
    }

    #[test]
    fn click_position_tolerance() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click at (5, 5)
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click at (6, 5) — within tolerance of 1 cell
        gr.process(&mouse_down(6, 5, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(6, 5, MouseButton::Left), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    // --- Drag tests ---

    #[test]
    fn drag_starts_after_threshold() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Small move — below threshold (manhattan distance 1 < 3)
        let events = gr.process(&mouse_drag(6, 5, MouseButton::Left), t + MS_50);
        assert!(events.is_empty());
        assert!(!gr.is_dragging());

        // Move beyond threshold (manhattan distance 5 >= 3)
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_100);
        assert!(!events.is_empty());
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
        assert!(gr.is_dragging());
    }

    #[test]
    fn drag_move_has_correct_delta() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Move past threshold
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);

        // Find the DragMove event
        let drag_move = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }));
        assert!(drag_move.is_some());
        if let Some(SemanticEvent::DragMove {
            start,
            current,
            delta,
        }) = drag_move
        {
            assert_eq!(*start, Position::new(5, 5));
            assert_eq!(*current, Position::new(10, 5));
            assert_eq!(*delta, (5, 0));
        }
    }

    #[test]
    fn drag_end_on_mouse_up() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);

        // Mouse up during drag. 7 cells in the 50ms since the first move is
        // 140 cells/s, over the default 50, so a Swipe follows the DragEnd.
        let events = gr.process(&mouse_up(12, 5, MouseButton::Left), t + MS_100);
        assert_eq!(events.len(), 2);
        assert!(matches!(
            events[0],
            SemanticEvent::DragEnd {
                start: Position { x: 5, y: 5 },
                end: Position { x: 12, y: 5 },
            }
        ));
        match events[1] {
            SemanticEvent::Swipe {
                direction,
                distance,
                velocity,
            } => {
                assert_eq!(direction, SwipeDirection::Right);
                assert_eq!(distance, 7);
                assert!((velocity - 140.0).abs() < 1e-3, "velocity {velocity}");
            }
            ref other => panic!("expected Swipe, got {other:?}"),
        }
        assert!(!gr.is_dragging());
    }

    #[test]
    fn drag_cancel_on_escape() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        assert!(gr.is_dragging());

        let events = gr.process(&esc(), t + MS_100);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::DragCancel));
        assert!(!gr.is_dragging());
    }

    #[test]
    fn drag_prevents_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);

        // Mouse up after drag → DragEnd (and here a Swipe), NOT Click
        let events = gr.process(&mouse_up(10, 5, MouseButton::Left), t + MS_100);
        assert!(matches!(events[0], SemanticEvent::DragEnd { .. }));
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SemanticEvent::Click { .. }))
        );
    }

    // --- Long press tests ---

    #[test]
    fn long_press_fires_after_threshold() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Before threshold — no long press
        assert!(gr.check_long_press(t + MS_200).is_none());

        // After threshold (500ms)
        let lp = gr.check_long_press(t + MS_600);
        assert!(lp.is_some());
        if let Some(SemanticEvent::LongPress { pos, duration }) = lp {
            assert_eq!(pos, Position::new(5, 5));
            assert!(duration >= Duration::from_millis(500));
        }
    }

    #[test]
    fn long_press_not_repeated() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // First check fires
        assert!(gr.check_long_press(t + MS_600).is_some());

        // Second check does NOT fire again
        assert!(
            gr.check_long_press(t + Duration::from_millis(700))
                .is_none()
        );
    }

    #[test]
    fn drag_cancels_long_press() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Move the mouse
        gr.process(&mouse_drag(6, 5, MouseButton::Left), t + MS_100);

        // Long press should not fire after movement
        assert!(gr.check_long_press(t + MS_600).is_none());
    }

    #[test]
    fn mouse_up_cancels_long_press() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_100);

        // Long press should not fire after mouse up
        assert!(gr.check_long_press(t + MS_600).is_none());
    }

    // --- Chord tests ---

    #[test]
    fn two_key_chord() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Ctrl+K
        let events1 = gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);
        assert!(events1.is_empty()); // First key in chord: no event yet

        // Ctrl+C within timeout
        let events2 = gr.process(&key_press(KeyCode::Char('c'), Modifiers::CTRL), t + MS_100);
        assert_eq!(events2.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events2[0] {
            assert_eq!(sequence.len(), 2);
            assert_eq!(sequence[0].code, KeyCode::Char('k'));
            assert_eq!(sequence[1].code, KeyCode::Char('c'));
        } else {
            panic!("Expected Chord event");
        }
    }

    #[test]
    fn chord_timeout_clears_buffer() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Ctrl+K
        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);

        // Wait beyond chord timeout (>1000ms)
        let events = gr.process(
            &key_press(KeyCode::Char('c'), Modifiers::CTRL),
            t + Duration::from_millis(1100),
        );

        // Should not emit a chord (timeout expired, buffer was cleared)
        assert!(events.is_empty());
    }

    #[test]
    fn non_modifier_key_clears_chord() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Start chord with Ctrl+K
        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);

        // Plain key (no modifier) — clears chord
        gr.process(&key_press(KeyCode::Char('x'), Modifiers::NONE), t + MS_50);

        // Now Ctrl+C — should not form a chord with Ctrl+K
        let events = gr.process(&key_press(KeyCode::Char('c'), Modifiers::CTRL), t + MS_100);
        assert!(events.is_empty()); // Only one key in new chord buffer
    }

    #[test]
    fn escape_clears_chord() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);
        gr.process(&esc(), t + MS_50);

        // Chord buffer should be cleared
        let events = gr.process(&key_press(KeyCode::Char('c'), Modifiers::CTRL), t + MS_100);
        assert!(events.is_empty());
    }

    // --- Focus loss tests ---

    #[test]
    fn focus_loss_cancels_drag() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        assert!(gr.is_dragging());

        let events = gr.process(&Event::Focus(false), t + MS_100);
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::DragCancel));
        assert!(!gr.is_dragging());
    }

    #[test]
    fn focus_loss_without_drag_is_silent() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&Event::Focus(false), t);
        assert!(events.is_empty());
    }

    // --- Reset tests ---

    #[test]
    fn reset_clears_all_state() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Build up state
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t + MS_100);

        assert!(gr.is_dragging());

        gr.reset();

        assert!(!gr.is_dragging());
        assert!(gr.last_click.is_none());
        assert!(gr.mouse_down.is_none());
        assert!(gr.drag.is_none());
        assert!(gr.chord_buffer.is_empty());
        assert!(gr.chord_start.is_none());
    }

    // --- Edge cases ---

    #[test]
    fn quadruple_click_wraps_to_single() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Click 1-3
        for i in 0..3u32 {
            let offset = Duration::from_millis(i as u64 * 80);
            gr.process(&mouse_down(5, 5, MouseButton::Left), t + offset);
            gr.process(&mouse_up(5, 5, MouseButton::Left), t + offset + MS_50);
        }

        // Click 4 — should wrap back to single click (count capped at 3)
        gr.process(
            &mouse_down(5, 5, MouseButton::Left),
            t + Duration::from_millis(260),
        );
        let events = gr.process(
            &mouse_up(5, 5, MouseButton::Left),
            t + Duration::from_millis(280),
        );

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn key_release_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(
            &Event::Key(KeyEvent {
                code: KeyCode::Char('k'),
                modifiers: Modifiers::CTRL,
                kind: KeyEventKind::Release,
            }),
            t,
        );
        assert!(events.is_empty());
    }

    #[test]
    fn debug_format() {
        let gr = GestureRecognizer::new(GestureConfig::default());
        let dbg = format!("{:?}", gr);
        assert!(dbg.contains("GestureRecognizer"));
    }

    // --- Additional click tests (bd-950w) ---

    #[test]
    fn right_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(10, 10, MouseButton::Right), t);
        let events = gr.process(&mouse_up(10, 10, MouseButton::Right), t + MS_50);

        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SemanticEvent::Click {
                button: MouseButton::Right,
                ..
            }
        ));
    }

    #[test]
    fn middle_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(10, 10, MouseButton::Middle), t);
        let events = gr.process(&mouse_up(10, 10, MouseButton::Middle), t + MS_50);

        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SemanticEvent::Click {
                button: MouseButton::Middle,
                ..
            }
        ));
    }

    #[test]
    fn click_at_origin() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(0, 0, MouseButton::Left), t);
        let events = gr.process(&mouse_up(0, 0, MouseButton::Left), t + MS_50);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Click { pos, .. } = &events[0] {
            assert_eq!(pos.x, 0);
            assert_eq!(pos.y, 0);
        }
    }

    #[test]
    fn click_at_max_position() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(u16::MAX, u16::MAX, MouseButton::Left), t);
        let events = gr.process(&mouse_up(u16::MAX, u16::MAX, MouseButton::Left), t + MS_50);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Click { pos, .. } = &events[0] {
            assert_eq!(pos.x, u16::MAX);
            assert_eq!(pos.y, u16::MAX);
        }
    }

    #[test]
    fn double_click_right_button() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Right), t);
        gr.process(&mouse_up(5, 5, MouseButton::Right), t + MS_50);

        gr.process(&mouse_down(5, 5, MouseButton::Right), t + MS_100);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Right), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(
            events[0],
            SemanticEvent::DoubleClick {
                button: MouseButton::Right,
                ..
            }
        ));
    }

    #[test]
    fn click_position_beyond_tolerance() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click at (8, 5) — manhattan distance 3, beyond tolerance of 1
        gr.process(&mouse_down(8, 5, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(8, 5, MouseButton::Left), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    // --- Additional drag tests (bd-950w) ---

    #[test]
    fn drag_with_right_button() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Right), t);
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Right), t + MS_50);

        assert!(events.iter().any(|e| matches!(
            e,
            SemanticEvent::DragStart {
                button: MouseButton::Right,
                ..
            }
        )));
    }

    #[test]
    fn drag_vertical() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        let events = gr.process(&mouse_drag(5, 10, MouseButton::Left), t + MS_50);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
        let drag_move = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }));
        if let Some(SemanticEvent::DragMove { delta, .. }) = drag_move {
            assert_eq!(delta.0, 0); // no horizontal movement
            assert_eq!(delta.1, 5); // 5 cells down
        }
    }

    #[test]
    fn drag_multiple_moves() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);

        // Second move
        let events = gr.process(&mouse_drag(15, 5, MouseButton::Left), t + MS_100);
        let drag_move = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }));
        if let Some(SemanticEvent::DragMove {
            start,
            current,
            delta,
        }) = drag_move
        {
            assert_eq!(*start, Position::new(5, 5));
            assert_eq!(*current, Position::new(15, 5));
            assert_eq!(*delta, (5, 0)); // delta from last position (10,5) to (15,5)
        }
    }

    #[test]
    fn drag_threshold_exactly_met() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Manhattan distance = 3 (exactly at threshold)
        let events = gr.process(&mouse_drag(8, 5, MouseButton::Left), t + MS_50);

        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
    }

    #[test]
    fn drag_threshold_one_below() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Manhattan distance = 2 (below threshold of 3)
        let events = gr.process(&mouse_drag(7, 5, MouseButton::Left), t + MS_50);

        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
        assert!(!gr.is_dragging());
    }

    #[test]
    fn drag_state_reset_after_end() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Complete a drag
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        gr.process(&mouse_up(10, 5, MouseButton::Left), t + MS_100);

        assert!(!gr.is_dragging());

        // New mouse down should start fresh
        gr.process(&mouse_down(20, 20, MouseButton::Left), t + MS_200);
        let events = gr.process(
            &mouse_up(20, 20, MouseButton::Left),
            t + Duration::from_millis(250),
        );

        // Should be a click, not a drag
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn no_click_after_drag_cancel() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        gr.process(&esc(), t + MS_100); // Cancel

        // Mouse up after cancel — should not produce click or DragEnd
        let events = gr.process(&mouse_up(10, 5, MouseButton::Left), t + MS_200);
        // Click is emitted because drag state was cleared by cancel
        // This is expected: after Escape cancels the drag, mouse up is treated as a fresh interaction
        assert!(
            !events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragEnd { .. }))
        );
    }

    // --- Additional long press tests (bd-950w) ---

    #[test]
    fn long_press_correct_position() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(42, 17, MouseButton::Left), t);
        let lp = gr.check_long_press(t + MS_600);

        if let Some(SemanticEvent::LongPress { pos, .. }) = lp {
            assert_eq!(pos, Position::new(42, 17));
        } else {
            panic!("Expected LongPress");
        }
    }

    #[test]
    fn long_press_with_custom_threshold() {
        let config = GestureConfig {
            long_press_threshold: Duration::from_millis(200),
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Should not fire at 150ms
        assert!(
            gr.check_long_press(t + Duration::from_millis(150))
                .is_none()
        );

        // Should fire at 250ms (past 200ms threshold)
        assert!(
            gr.check_long_press(t + Duration::from_millis(250))
                .is_some()
        );
    }

    #[test]
    fn long_press_resets_on_new_mouse_down() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_100);

        // New mouse down resets long press timer
        gr.process(&mouse_down(10, 10, MouseButton::Left), t + MS_200);

        // Should not fire based on old timer
        assert!(gr.check_long_press(t + MS_600).is_none());

        // Should fire based on new timer (200ms + 500ms = 700ms)
        assert!(
            gr.check_long_press(t + Duration::from_millis(750))
                .is_some()
        );
    }

    // --- Additional chord tests (bd-950w) ---

    #[test]
    fn alt_key_chord() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&key_press(KeyCode::Char('x'), Modifiers::ALT), t);
        let events = gr.process(&key_press(KeyCode::Char('y'), Modifiers::ALT), t + MS_100);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence.len(), 2);
            assert!(sequence[0].modifiers.contains(Modifiers::ALT));
        }
    }

    #[test]
    fn mixed_modifier_chord() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);
        let events = gr.process(&key_press(KeyCode::Char('d'), Modifiers::ALT), t + MS_100);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence[0].modifiers, Modifiers::CTRL);
            assert_eq!(sequence[1].modifiers, Modifiers::ALT);
        }
    }

    #[test]
    fn chord_with_function_key() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);
        let events = gr.process(&key_press(KeyCode::F(1), Modifiers::CTRL), t + MS_100);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence[1].code, KeyCode::F(1));
        }
    }

    #[test]
    fn single_modifier_key_no_chord_emitted() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Single Ctrl+K does not emit a chord (needs ≥2 keys)
        let events = gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);
        assert!(events.is_empty());
    }

    // --- Config tests (bd-950w) ---

    #[test]
    fn custom_click_tolerance() {
        let config = GestureConfig {
            click_tolerance: 5,
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Click at (10, 5) — manhattan distance 5, within tolerance of 5
        gr.process(&mouse_down(10, 5, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(10, 5, MouseButton::Left), t + MS_200);

        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn custom_drag_threshold() {
        let config = GestureConfig {
            drag_threshold: 10,
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Move 5 cells — below new threshold of 10
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        assert!(!gr.is_dragging());
        assert!(events.is_empty());

        // Move 10 cells — at threshold
        let events = gr.process(&mouse_drag(15, 5, MouseButton::Left), t + MS_100);
        assert!(gr.is_dragging());
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
    }

    #[test]
    fn custom_multi_click_timeout() {
        let config = GestureConfig {
            multi_click_timeout: Duration::from_millis(100),
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click at 150ms — beyond 100ms timeout
        gr.process(
            &mouse_down(5, 5, MouseButton::Left),
            t + Duration::from_millis(150),
        );
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_200);

        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn config_getter_and_setter() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());

        assert_eq!(gr.config().drag_threshold, 3);

        let new_config = GestureConfig {
            drag_threshold: 10,
            ..Default::default()
        };
        gr.set_config(new_config);

        assert_eq!(gr.config().drag_threshold, 10);
    }

    // --- Integration / sequence tests (bd-950w) ---

    #[test]
    fn click_then_drag_are_independent() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        let click_events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);
        assert!(matches!(click_events[0], SemanticEvent::Click { .. }));

        // Drag
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_200);
        let drag_events = gr.process(
            &mouse_drag(10, 5, MouseButton::Left),
            t + Duration::from_millis(250),
        );
        assert!(
            drag_events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );

        let end_events = gr.process(
            &mouse_up(10, 5, MouseButton::Left),
            t + Duration::from_millis(300),
        );
        assert!(matches!(end_events[0], SemanticEvent::DragEnd { .. }));
    }

    #[test]
    fn interleaved_mouse_and_keyboard() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Start typing a chord
        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);

        // Mouse click in between
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_50);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_100);

        // Continue chord — chord buffer was not cleared by mouse events
        let events = gr.process(&key_press(KeyCode::Char('c'), Modifiers::CTRL), t + MS_200);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Chord { .. }));
    }

    #[test]
    fn rapid_clicks_produce_correct_sequence() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();
        let mut results = Vec::new();

        for i in 0..5u32 {
            let offset = Duration::from_millis(i as u64 * 60);
            gr.process(&mouse_down(5, 5, MouseButton::Left), t + offset);
            let events = gr.process(
                &mouse_up(5, 5, MouseButton::Left),
                t + offset + Duration::from_millis(30),
            );
            results.extend(events);
        }

        // Should see: Click, DoubleClick, TripleClick, Click (wrap), DoubleClick
        assert!(results.len() == 5);
        assert!(matches!(results[0], SemanticEvent::Click { .. }));
        assert!(matches!(results[1], SemanticEvent::DoubleClick { .. }));
        assert!(matches!(results[2], SemanticEvent::TripleClick { .. }));
        assert!(matches!(results[3], SemanticEvent::Click { .. }));
        assert!(matches!(results[4], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn tick_event_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&Event::Tick, t);
        assert!(events.is_empty());
    }

    #[test]
    fn resize_event_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(
            &Event::Resize {
                width: 80,
                height: 24,
            },
            t,
        );
        assert!(events.is_empty());
    }

    #[test]
    fn focus_gain_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&Event::Focus(true), t);
        assert!(events.is_empty());
    }

    #[test]
    fn default_config_values() {
        let config = GestureConfig::default();
        assert_eq!(config.multi_click_timeout, Duration::from_millis(300));
        assert_eq!(config.long_press_threshold, Duration::from_millis(500));
        assert_eq!(config.drag_threshold, 3);
        assert_eq!(config.chord_timeout, Duration::from_millis(1000));
        assert_eq!(config.click_tolerance, 1);
    }

    // --- Edge-case tests (bd-3kkqc) ---

    fn mouse_moved(x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::Moved,
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    fn mouse_scroll_up(x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollUp,
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    fn mouse_scroll_down(x: u16, y: u16) -> Event {
        Event::Mouse(MouseEvent {
            kind: MouseEventKind::ScrollDown,
            x,
            y,
            modifiers: Modifiers::NONE,
            pixel: None,
        })
    }

    #[test]
    fn drag_without_prior_mouse_down() {
        // Drag event arrives with no prior mouse-down: creates tracker on-the-fly
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&mouse_drag(10, 10, MouseButton::Left), t);
        assert!(events.is_empty()); // First drag just creates tracker, no DragStart
        assert!(!gr.is_dragging());

        // Second drag — might cross threshold from (10,10) origin
        let events = gr.process(&mouse_drag(20, 10, MouseButton::Left), t + MS_50);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
        assert!(gr.is_dragging());
    }

    #[test]
    fn mouse_moved_cancels_long_press() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Moved event (no button held in terminal terms) cancels long press
        gr.process(&mouse_moved(6, 5), t + MS_100);

        // Long press should NOT fire
        assert!(gr.check_long_press(t + MS_600).is_none());
    }

    #[test]
    fn mouse_moved_does_not_affect_drag_tracker() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Moved event — should not start or cancel drag
        let events = gr.process(&mouse_moved(20, 20), t + MS_50);
        assert!(events.is_empty());

        // Drag event should still work against the original mouse-down position
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_100);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
    }

    #[test]
    fn escape_during_unstarted_drag_no_cancel() {
        // Drag tracker exists but started=false → Escape should NOT emit DragCancel
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Small move — below threshold, drag not started
        gr.process(&mouse_drag(6, 5, MouseButton::Left), t + MS_50);
        assert!(!gr.is_dragging());

        let events = gr.process(&esc(), t + MS_100);
        assert!(events.is_empty()); // No DragCancel because drag wasn't started
    }

    #[test]
    fn focus_loss_during_unstarted_drag_no_cancel() {
        // Drag tracker exists but started=false → Focus(false) should NOT emit DragCancel
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Below threshold
        gr.process(&mouse_drag(6, 5, MouseButton::Left), t + MS_50);
        assert!(!gr.is_dragging());

        let events = gr.process(&Event::Focus(false), t + MS_100);
        assert!(events.is_empty()); // No DragCancel
    }

    #[test]
    fn chord_with_super_modifier() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&key_press(KeyCode::Char('a'), Modifiers::SUPER), t);
        let events = gr.process(&key_press(KeyCode::Char('b'), Modifiers::SUPER), t + MS_100);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence.len(), 2);
            assert!(sequence[0].modifiers.contains(Modifiers::SUPER));
            assert!(sequence[1].modifiers.contains(Modifiers::SUPER));
        } else {
            panic!("Expected Chord event");
        }
    }

    #[test]
    fn long_press_exactly_at_threshold() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // Exactly at 500ms threshold (elapsed == threshold → should fire due to >=)
        let lp = gr.check_long_press(t + Duration::from_millis(500));
        assert!(lp.is_some());
        if let Some(SemanticEvent::LongPress { duration, .. }) = lp {
            assert_eq!(duration, Duration::from_millis(500));
        }
    }

    #[test]
    fn long_press_one_ms_before_threshold() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);

        // 1ms before threshold
        assert!(
            gr.check_long_press(t + Duration::from_millis(499))
                .is_none()
        );
    }

    #[test]
    fn drag_negative_direction() {
        // Drag from right to left (negative x delta)
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(20, 10, MouseButton::Left), t);
        let events = gr.process(&mouse_drag(15, 10, MouseButton::Left), t + MS_50);

        let drag_move = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }));
        if let Some(SemanticEvent::DragMove { delta, .. }) = drag_move {
            assert_eq!(delta.0, -5); // Negative x
            assert_eq!(delta.1, 0);
        } else {
            panic!("Expected DragMove");
        }
    }

    #[test]
    fn drag_negative_y_direction() {
        // Drag upward (negative y delta)
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 20, MouseButton::Left), t);
        let events = gr.process(&mouse_drag(5, 15, MouseButton::Left), t + MS_50);

        let drag_move = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }));
        if let Some(SemanticEvent::DragMove { delta, .. }) = drag_move {
            assert_eq!(delta.0, 0);
            assert_eq!(delta.1, -5); // Negative y
        } else {
            panic!("Expected DragMove");
        }
    }

    #[test]
    fn multiple_sequential_drags() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First drag
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);
        gr.process(&mouse_up(10, 5, MouseButton::Left), t + MS_100);
        assert!(!gr.is_dragging());

        // Second drag immediately after
        gr.process(&mouse_down(20, 20, MouseButton::Left), t + MS_200);
        let events = gr.process(
            &mouse_drag(30, 20, MouseButton::Left),
            t + Duration::from_millis(250),
        );

        assert!(events.iter().any(|e| matches!(
            e,
            SemanticEvent::DragStart {
                pos: Position { x: 20, y: 20 },
                ..
            }
        )));
        assert!(gr.is_dragging());

        let events = gr.process(
            &mouse_up(30, 20, MouseButton::Left),
            t + Duration::from_millis(300),
        );
        assert!(matches!(
            events[0],
            SemanticEvent::DragEnd {
                start: Position { x: 20, y: 20 },
                end: Position { x: 30, y: 20 },
            }
        ));
    }

    #[test]
    fn check_long_press_no_mouse_down() {
        // check_long_press when no mouse-down has occurred
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        assert!(gr.check_long_press(t).is_none());
        assert!(gr.check_long_press(t + Duration::from_secs(10)).is_none());
    }

    #[test]
    fn zero_drag_threshold() {
        // Any movement should trigger drag immediately
        let config = GestureConfig {
            drag_threshold: 0,
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Even a 0-distance drag should start (0 >= 0)
        let events = gr.process(&mouse_drag(5, 5, MouseButton::Left), t + MS_50);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );
        assert!(gr.is_dragging());
    }

    #[test]
    fn zero_click_tolerance() {
        // Only exact same position counts for multi-click
        let config = GestureConfig {
            click_tolerance: 0,
            ..Default::default()
        };
        let mut gr = GestureRecognizer::new(config);
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click 1 cell away — should NOT be double click with tolerance 0
        gr.process(&mouse_down(6, 5, MouseButton::Left), t + MS_100);
        let events = gr.process(&mouse_up(6, 5, MouseButton::Left), t + MS_200);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));

        // But exact same position should double-click
        gr.process(
            &mouse_down(6, 5, MouseButton::Left),
            t + Duration::from_millis(250),
        );
        let events = gr.process(
            &mouse_up(6, 5, MouseButton::Left),
            t + Duration::from_millis(280),
        );
        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn scroll_events_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(&mouse_scroll_up(5, 5), t);
        assert!(events.is_empty());

        let events = gr.process(&mouse_scroll_down(5, 5), t + MS_50);
        assert!(events.is_empty());
    }

    #[test]
    fn key_repeat_ignored() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let events = gr.process(
            &Event::Key(KeyEvent {
                code: KeyCode::Char('k'),
                modifiers: Modifiers::CTRL,
                kind: KeyEventKind::Repeat,
            }),
            t,
        );
        assert!(events.is_empty());
    }

    #[test]
    fn double_click_at_exact_timeout_boundary() {
        // Multi-click timeout uses <=, so exactly at boundary should still count
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Second click exactly at 300ms after first mouse-up (350ms total)
        // The check is: now.duration_since(last.time) <= 300ms
        // last.time = t + 50ms, now = t + 350ms → 300ms <= 300ms → true
        gr.process(
            &mouse_down(5, 5, MouseButton::Left),
            t + Duration::from_millis(350),
        );
        let events = gr.process(
            &mouse_up(5, 5, MouseButton::Left),
            t + Duration::from_millis(350),
        );
        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn mouse_up_position_becomes_click_position() {
        // Click position comes from mouse-up, not mouse-down
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Mouse up at slightly different position (no drag because no Drag event)
        let events = gr.process(&mouse_up(6, 6, MouseButton::Left), t + MS_50);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Click { pos, .. } = &events[0] {
            assert_eq!(*pos, Position::new(6, 6)); // Uses up position, not down
        } else {
            panic!("Expected Click");
        }
    }

    #[test]
    fn multiple_mouse_downs_overwrite_state() {
        // Two mouse-downs without mouse-up: second overwrites the first
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_down(20, 20, MouseButton::Right), t + MS_50);

        // Drag should track from second position
        let events = gr.process(&mouse_drag(30, 20, MouseButton::Right), t + MS_100);
        if let Some(SemanticEvent::DragStart { pos, button }) = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragStart { .. }))
        {
            assert_eq!(*pos, Position::new(20, 20));
            assert_eq!(*button, MouseButton::Right);
        } else {
            panic!("Expected DragStart from second mouse-down position");
        }
    }

    #[test]
    fn triple_click_then_timeout_then_single() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Click 1, 2, 3
        for i in 0..3u32 {
            let offset = Duration::from_millis(i as u64 * 80);
            gr.process(&mouse_down(5, 5, MouseButton::Left), t + offset);
            gr.process(&mouse_up(5, 5, MouseButton::Left), t + offset + MS_50);
        }

        // Wait well past timeout, then click again
        let late = t + Duration::from_secs(2);
        gr.process(&mouse_down(5, 5, MouseButton::Left), late);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), late + MS_50);

        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], SemanticEvent::Click { .. }));
    }

    #[test]
    fn chord_ctrl_alt_combined_modifier() {
        // Single key with both CTRL+ALT should start chord accumulation
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        let mods = Modifiers::CTRL | Modifiers::ALT;
        gr.process(&key_press(KeyCode::Char('a'), mods), t);
        let events = gr.process(&key_press(KeyCode::Char('b'), Modifiers::CTRL), t + MS_100);

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence[0].modifiers, Modifiers::CTRL | Modifiers::ALT);
            assert_eq!(sequence[1].modifiers, Modifiers::CTRL);
        }
    }

    #[test]
    fn chord_timeout_then_new_chord() {
        // After chord timeout expires, a fresh chord can start
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Start chord
        gr.process(&key_press(KeyCode::Char('k'), Modifiers::CTRL), t);

        // Timeout expires (>1000ms)
        // Second key after timeout — starts new chord buffer
        gr.process(
            &key_press(KeyCode::Char('a'), Modifiers::CTRL),
            t + Duration::from_millis(1100),
        );
        // Third key completes the NEW chord
        let events = gr.process(
            &key_press(KeyCode::Char('b'), Modifiers::CTRL),
            t + Duration::from_millis(1200),
        );

        assert_eq!(events.len(), 1);
        if let SemanticEvent::Chord { sequence } = &events[0] {
            assert_eq!(sequence.len(), 2);
            assert_eq!(sequence[0].code, KeyCode::Char('a'));
            assert_eq!(sequence[1].code, KeyCode::Char('b'));
        }
    }

    #[test]
    fn drag_start_and_move_emitted_together() {
        // When drag threshold is first crossed, both DragStart and DragMove
        // are emitted in the same process() call
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        let events = gr.process(&mouse_drag(10, 5, MouseButton::Left), t + MS_50);

        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], SemanticEvent::DragStart { .. }));
        assert!(matches!(events[1], SemanticEvent::DragMove { .. }));
    }

    #[test]
    fn config_clone() {
        let config = GestureConfig {
            drag_threshold: 42,
            click_tolerance: 7,
            ..Default::default()
        };
        let cloned = config.clone();
        assert_eq!(cloned.drag_threshold, 42);
        assert_eq!(cloned.click_tolerance, 7);
        assert_eq!(cloned.multi_click_timeout, config.multi_click_timeout);
    }

    #[test]
    fn scroll_does_not_affect_click_state() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // First click
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50);

        // Scroll in between
        gr.process(&mouse_scroll_up(5, 5), t + MS_100);

        // Second click should still be DoubleClick
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_200);
        let events = gr.process(
            &mouse_up(5, 5, MouseButton::Left),
            t + Duration::from_millis(250),
        );
        assert!(matches!(events[0], SemanticEvent::DoubleClick { .. }));
    }

    #[test]
    fn escape_clears_mouse_down_state() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&esc(), t + MS_50);

        // Long press should not fire (Escape cleared long_press_pos)
        assert!(gr.check_long_press(t + MS_600).is_none());

        // Escape abandoned the press, as it cancels a drag, so its release is
        // not a click.
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_100);
        assert!(events.is_empty(), "{events:?}");

        // The next press and release is an ordinary single click.
        gr.process(&mouse_down(5, 5, MouseButton::Left), t + MS_200);
        let events = gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_200 + MS_50);
        assert!(
            matches!(events[..], [SemanticEvent::Click { .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn focus_loss_clears_long_press_fired_flag() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Fire a long press
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        assert!(gr.check_long_press(t + MS_600).is_some());
        assert!(
            gr.check_long_press(t + Duration::from_millis(700))
                .is_none()
        ); // Already fired

        // Focus loss resets long_press_fired
        gr.process(&Event::Focus(false), t + Duration::from_millis(800));

        // New mouse down + long press should fire again
        gr.process(
            &mouse_down(10, 10, MouseButton::Left),
            t + Duration::from_secs(1),
        );
        assert!(
            gr.check_long_press(t + Duration::from_millis(1600))
                .is_some()
        );
    }

    #[test]
    fn drag_at_u16_max_coordinates() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(u16::MAX - 5, u16::MAX, MouseButton::Left), t);
        let events = gr.process(
            &mouse_drag(u16::MAX, u16::MAX, MouseButton::Left),
            t + MS_50,
        );

        // Manhattan distance = 5, above threshold of 3
        assert!(
            events
                .iter()
                .any(|e| matches!(e, SemanticEvent::DragStart { .. }))
        );

        // Delta: u16::MAX - (u16::MAX - 5) = 5
        if let Some(SemanticEvent::DragMove { delta, .. }) = events
            .iter()
            .find(|e| matches!(e, SemanticEvent::DragMove { .. }))
        {
            assert_eq!(delta.0, 5);
            assert_eq!(delta.1, 0);
        }
    }

    #[test]
    fn drag_delta_crosses_i16_max_and_saturates_huge_jumps() {
        // Each coordinate used to be cast to i16 before subtracting, so a
        // one-cell move from 32767 to 32768 overflowed.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();
        let delta_of = |events: Vec<SemanticEvent>| {
            events.into_iter().find_map(|e| match e {
                SemanticEvent::DragMove { delta, .. } => Some(delta),
                _ => None,
            })
        };
        gr.process(&mouse_down(32_760, 0, MouseButton::Left), t);
        let started = gr.process(&mouse_drag(32_767, 0, MouseButton::Left), t + MS_50);
        assert_eq!(delta_of(started), Some((7, 0)));
        let crossed = gr.process(&mouse_drag(32_768, 0, MouseButton::Left), t + MS_50);
        assert_eq!(delta_of(crossed), Some((1, 0)));
        let back = gr.process(&mouse_drag(0, u16::MAX, MouseButton::Left), t + MS_50);
        assert_eq!(delta_of(back), Some((i16::MIN, i16::MAX)));
    }

    #[test]
    fn reset_during_long_press_pending() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        // Long press is pending but hasn't fired yet
        gr.reset();

        // Long press should NOT fire after reset
        assert!(gr.check_long_press(t + MS_600).is_none());
    }

    // --- A click needs its press ---

    #[test]
    fn release_without_a_press_is_not_a_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();
        assert!(gr.process(&mouse_up(5, 5, MouseButton::Left), t).is_empty());

        // Nor after the press was forgotten by a focus loss.
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        gr.process(&Event::Focus(false), t + MS_50);
        assert!(
            gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_100)
                .is_empty()
        );
    }

    #[test]
    fn release_of_another_button_is_not_a_click() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();
        gr.process(&mouse_down(5, 5, MouseButton::Right), t);
        assert!(
            gr.process(&mouse_up(5, 5, MouseButton::Left), t + MS_50)
                .is_empty()
        );
    }

    // --- Swipe (bd-8hk58) ---

    /// Press at `from`, move once to `via` at `t + first_move`, release at
    /// `to` at `t + release`; returns the release's events.
    fn flick(
        gr: &mut GestureRecognizer,
        from: (u16, u16),
        via: (u16, u16),
        to: (u16, u16),
        first_move: Duration,
        release: Duration,
    ) -> Vec<SemanticEvent> {
        let t = now();
        gr.process(&mouse_down(from.0, from.1, MouseButton::Left), t);
        gr.process(&mouse_drag(via.0, via.1, MouseButton::Left), t + first_move);
        gr.process(&mouse_up(to.0, to.1, MouseButton::Left), t + release)
    }

    fn swipe_of(events: &[SemanticEvent]) -> Option<(SwipeDirection, u16, f32)> {
        events.iter().find_map(|e| match *e {
            SemanticEvent::Swipe {
                direction,
                distance,
                velocity,
            } => Some((direction, distance, velocity)),
            _ => None,
        })
    }

    #[test]
    fn swipe_follows_drag_end_in_each_direction() {
        let cases = [
            ((10, 10), (20, 10), SwipeDirection::Right),
            ((20, 10), (10, 10), SwipeDirection::Left),
            ((10, 20), (10, 10), SwipeDirection::Up),
            ((10, 10), (10, 20), SwipeDirection::Down),
        ];
        for (from, to, want) in cases {
            let mut gr = GestureRecognizer::new(GestureConfig::default());
            let events = flick(&mut gr, from, to, to, MS_50, MS_100);
            assert!(
                matches!(events[0], SemanticEvent::DragEnd { .. }),
                "{events:?}"
            );
            // 10 cells in 50ms = 200 cells/s.
            let (direction, distance, velocity) = swipe_of(&events).expect("swipe");
            assert_eq!((direction, distance), (want, 10));
            assert!((velocity - 200.0).abs() < 1e-3, "velocity {velocity}");
            assert_eq!(events.len(), 2);
        }
    }

    #[test]
    fn swipe_threshold_is_inclusive_and_read_from_config() {
        // 5 cells over 100ms is exactly 50 cells/s: the default admits it.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let at = flick(&mut gr, (0, 0), (5, 0), (5, 0), MS_50, MS_50 + MS_100);
        assert_eq!(swipe_of(&at).map(|s| s.0), Some(SwipeDirection::Right));

        // One millisecond slower is under it.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let under = flick(
            &mut gr,
            (0, 0),
            (5, 0),
            (5, 0),
            MS_50,
            MS_50 + MS_100 + Duration::from_millis(1),
        );
        assert!(
            matches!(under[..], [SemanticEvent::DragEnd { .. }]),
            "{under:?}"
        );

        // Raising the threshold turns the first case off: the field is live.
        let mut gr = GestureRecognizer::new(GestureConfig {
            swipe_velocity_threshold: 51.0,
            ..GestureConfig::default()
        });
        let raised = flick(&mut gr, (0, 0), (5, 0), (5, 0), MS_50, MS_50 + MS_100);
        assert!(swipe_of(&raised).is_none(), "{raised:?}");
    }

    #[test]
    fn slow_drag_is_not_a_swipe() {
        // 20 cells over a second: an ordinary drag, e.g. resizing a pane.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let events = flick(
            &mut gr,
            (0, 0),
            (5, 0),
            (20, 0),
            MS_50,
            MS_50 + Duration::from_secs(1),
        );
        assert!(
            matches!(events[..], [SemanticEvent::DragEnd { .. }]),
            "{events:?}"
        );
    }

    #[test]
    fn swipe_velocity_is_measured_from_first_movement_not_the_press() {
        // Held still for 400ms, then flicked 10 cells in 50ms.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let hold = Duration::from_millis(400);
        let events = flick(&mut gr, (0, 5), (10, 5), (10, 5), hold, hold + MS_50);
        let (direction, _, velocity) = swipe_of(&events).expect("swipe");
        assert_eq!(direction, SwipeDirection::Right);
        assert!((velocity - 200.0).abs() < 1e-3, "velocity {velocity}");
    }

    #[test]
    fn diagonal_and_out_and_back_drags_are_not_swipes() {
        // Equal |dx| and |dy|: no cardinal direction.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let diagonal = flick(&mut gr, (0, 0), (8, 8), (8, 8), MS_50, MS_100);
        assert!(swipe_of(&diagonal).is_none(), "{diagonal:?}");

        // Out 10 cells and back to 1 cell from the start: the drag started,
        // but the net distance is under drag_threshold.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let back = flick(&mut gr, (10, 0), (20, 0), (11, 0), MS_50, MS_100);
        assert!(matches!(back[0], SemanticEvent::DragEnd { .. }));
        assert!(swipe_of(&back).is_none(), "{back:?}");
    }

    #[test]
    fn cancelled_drag_never_swipes() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();
        gr.process(&mouse_down(0, 0, MouseButton::Left), t);
        gr.process(&mouse_drag(10, 0, MouseButton::Left), t + MS_50);
        assert!(matches!(
            gr.process(&esc(), t + MS_50)[..],
            [SemanticEvent::DragCancel]
        ));
        let up = gr.process(&mouse_up(20, 0, MouseButton::Left), t + MS_100);
        assert!(swipe_of(&up).is_none(), "{up:?}");
    }

    #[test]
    fn same_instant_release_has_finite_velocity() {
        // Synthetic input can move and release in one instant; the elapsed
        // time is floored at 1ms rather than dividing by zero.
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let events = flick(&mut gr, (0, 0), (30, 0), (30, 0), MS_50, MS_50);
        let (_, distance, velocity) = swipe_of(&events).expect("swipe");
        assert_eq!(distance, 30);
        assert!(
            velocity.is_finite() && velocity >= 0.0,
            "velocity {velocity}"
        );
        assert!((velocity - 30_000.0).abs() < 1e-1, "velocity {velocity}");
    }

    #[test]
    fn swipe_distance_saturates_on_extreme_coordinates() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let events = flick(&mut gr, (0, 0), (u16::MAX, 0), (u16::MAX, 0), MS_50, MS_100);
        assert_eq!(swipe_of(&events).map(|s| s.1), Some(u16::MAX));
    }

    #[test]
    fn unrelated_button_up_or_drag_does_not_corrupt_active_drag_or_long_press() {
        let mut gr = GestureRecognizer::new(GestureConfig::default());
        let t = now();

        // Start a left-button drag.
        gr.process(&mouse_down(5, 5, MouseButton::Left), t);
        let started = gr.process(&mouse_drag(12, 5, MouseButton::Left), t + MS_50);
        assert!(started.iter().any(|e| matches!(
            e,
            SemanticEvent::DragStart {
                button: MouseButton::Left,
                ..
            }
        )));

        // Stray right-button drag and release must be ignored without ending the left drag.
        assert!(
            gr.process(&mouse_drag(40, 40, MouseButton::Right), t + MS_100)
                .is_empty()
        );
        assert!(
            gr.process(&mouse_up(40, 40, MouseButton::Right), t + MS_100)
                .is_empty()
        );
        assert!(gr.is_dragging());

        // Subsequent left-button drag delta is measured from (12, 5), not corrupted to (40, 40).
        let moved = gr.process(&mouse_drag(15, 5, MouseButton::Left), t + MS_100);
        assert_eq!(
            moved,
            vec![SemanticEvent::DragMove {
                start: Position::new(5, 5),
                current: Position::new(15, 5),
                delta: (3, 0),
            }]
        );
        let ended = gr.process(
            &mouse_up(15, 5, MouseButton::Left),
            t + Duration::from_secs(1),
        );
        assert_eq!(
            ended,
            vec![SemanticEvent::DragEnd {
                start: Position::new(5, 5),
                end: Position::new(15, 5),
            }]
        );

        // Stray right-button release must not cancel a pending left-button long-press.
        let mut gr2 = GestureRecognizer::new(GestureConfig::default());
        gr2.process(&mouse_down(3, 3, MouseButton::Left), t);
        assert!(
            gr2.process(&mouse_up(3, 3, MouseButton::Right), t + MS_50)
                .is_empty()
        );
        assert!(gr2.long_press_deadline().is_some());
        let lp = gr2.check_long_press(t + Duration::from_millis(600));
        assert!(matches!(lp, Some(SemanticEvent::LongPress { .. })));
    }
}
