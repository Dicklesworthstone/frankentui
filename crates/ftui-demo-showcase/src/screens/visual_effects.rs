#![forbid(unsafe_code)]

//! Mind-blowing visual effects screen.
//!
//! Showcases advanced rendering techniques using Braille characters:
//! - Metaballs with organic glow and color mixing
//! - 3D rotating wireframes with depth and starfield
//! - Psychedelic plasma with multiple palettes
//! - Particle fireworks with explosions and trails
//! - Matrix digital rain
//! - Tunnel zoom effect
//! - Fire simulation

use std::cell::{Cell, OnceCell, Ref, RefCell};
use std::collections::{HashSet, VecDeque};
use std::env;
use std::f64::consts::TAU;
use std::fmt::Write as _;
use std::fs;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use web_time::Instant;

use ftui_core::event::{Event, KeyCode, KeyEvent, KeyEventKind, MouseButton, MouseEventKind};
use ftui_core::geometry::Rect;
use ftui_core::with_panic_cleanup_suppressed;
use ftui_extras::canvas::{CanvasPixelRect, CanvasRef, Mode, Painter};
use ftui_extras::markdown::render_markdown;
use ftui_extras::text_effects::{
    AsciiArtStyle, AsciiArtText, ColorGradient, Direction, Easing, Reflection, StyledMultiLine,
    StyledText, TextEffect, TextPreset, TransitionState,
};
use ftui_extras::visual_fx::{
    FxQuality, MetaballsCanvasAdapter, PlasmaCanvasAdapter, PlasmaPalette, ThemeInputs,
};
use ftui_layout::{Constraint, Flex};
use ftui_render::cell::PackedRgba;
use ftui_render::frame::Frame;
use ftui_runtime::Cmd;
use ftui_style::Style;
use ftui_text::{Text, WrapMode, display_width, truncate_to_width};
use ftui_widgets::Widget;
use ftui_widgets::block::{Alignment, Block};
use ftui_widgets::borders::{BorderType, Borders};
use ftui_widgets::paragraph::Paragraph;
use serde_json::Value;

use super::{HelpEntry, Screen};
use crate::theme;

const MARKDOWN_OVERLAY: &str = r#"# FrankenTUI Visual FX

This panel is **real markdown** rendered on top of animated backdrops.

- deterministic output
- alpha-correct compositing
- crisp text over motion

`←/→` switch effects · `p` palette · `t` text mode
"#;

#[derive(Debug)]
struct MarkdownPanelWrapped {
    width: u16,
    paragraph: Paragraph<'static>,
}

fn wrap_text_cached<'a>(base: &Text<'a>, width: u16, mode: WrapMode) -> Text<'a> {
    let wrap_width = usize::from(width.max(1));
    let mut out = Vec::new();
    for line in base.lines() {
        if line.width() > wrap_width {
            out.extend(line.wrap(wrap_width, mode));
        } else {
            out.push(line.clone());
        }
    }
    Text::from_lines(out)
}

/// Visual effects demo screen.
pub struct VisualEffectsScreen {
    /// Current effect being displayed.
    effect: EffectType,
    /// Animation frame counter.
    frame: u64,
    /// Global time for animations.
    time: f64,
    /// Metaballs canvas adapter (high-res via Braille, lazy init).
    metaballs_adapter: OnceCell<RefCell<MetaballsCanvasAdapter>>,
    /// 3D shape state.
    shape3d: Shape3DState,
    /// Plasma canvas adapter (high-res via Braille, lazy init).
    plasma_adapter: OnceCell<RefCell<PlasmaCanvasAdapter>>,
    /// Current plasma palette.
    plasma_palette: PlasmaPalette,
    /// Particle system state.
    particles: ParticleState,
    /// Matrix rain state.
    matrix: MatrixState,
    /// Tunnel state.
    tunnel: TunnelState,
    /// Fire state.
    fire: FireState,
    /// Reaction-diffusion (Gray-Scott) state.
    reaction_diffusion: ReactionDiffusionState,
    /// Strange attractor state.
    attractor: AttractorState,
    /// Mandelbrot zoom state.
    mandelbrot: MandelbrotState,
    /// Lissajous/harmonograph state.
    lissajous: LissajousState,
    /// Flow field particle state.
    flow_field: FlowFieldState,
    /// Julia set state.
    julia: JuliaState,
    /// Wave interference state.
    wave_interference: WaveInterferenceState,
    /// Spiral galaxy/vortex state.
    spiral: SpiralState,
    /// Spin lattice state.
    spin_lattice: SpinLatticeState,
    /// Three.js-style model renderer state (lazy init).
    three_model: RefCell<Option<ThreeJsModelState>>,
    /// Doom E1M1 braille automap state (lazy init).
    doom_e1m1: RefCell<Option<DoomE1M1State>>,
    /// Quake E1M1 braille rasterizer state (lazy init).
    quake_e1m1: RefCell<Option<QuakeE1M1State>>,
    // FPS tracking
    /// Frame times for FPS calculation (microseconds).
    frame_times: VecDeque<u64>,
    /// Last frame instant.
    last_frame: Option<Instant>,
    /// Current FPS.
    fps: f64,
    /// Average frame time in microseconds.
    avg_frame_time_us: f64,
    /// Min frame time (best case).
    min_frame_time_us: f64,
    /// Max frame time (worst case).
    max_frame_time_us: f64,
    /// Transition overlay state for effect changes.
    transition: TransitionState,
    /// Cached painter buffer (grow-only) for canvas rendering.
    painter: RefCell<Painter>,
    /// Last render quality (used to throttle updates).
    last_quality: Cell<FxQuality>,
    /// Last effect that panicked during render (handled on next tick).
    effect_panic: Cell<Option<EffectType>>,
    // Text effects demo (bd-2b82)
    /// Current demo mode: Canvas or TextEffects
    demo_mode: DemoMode,
    /// Text effects demo state (initialized on first TextEffects use).
    text_effects: OnceCell<TextEffectsDemo>,
    /// Markdown overlay base text (parsed once on first overlay render).
    markdown_text: OnceCell<Text<'static>>,
    /// Cached wrapped markdown paragraph for the last seen overlay width.
    markdown_panel_cache: RefCell<Option<MarkdownPanelWrapped>>,
    /// Reused header string buffer to avoid per-frame allocations.
    header_text_buf: RefCell<String>,
    /// Active FPS movement input state (WASD).
    fps_input: FpsInputState,
    /// Armed mouse drag button + last cell position for FPS-style mouse look.
    fps_active_mouse: Option<(MouseButton, u16, u16)>,
    /// Cumulative mouse drag cells since button down (<= 2 still fires on left-click release).
    fps_mouse_drag_dist: u32,
    /// Last rendered FPS canvas viewport for pointer bounds & touch drag-handle hit tests.
    fps_canvas_area: Cell<Rect>,
    /// Mouse sensitivity for FPS-style mouse look.
    fps_mouse_sensitivity: f32,
    /// Render mode for FPS effects (HalfBlock = crisp 2-pixel-per-cell color, Block, Braille).
    fps_render_mode: Mode,
    /// Deterministic mode for harness runs (fixed FPS stats).
    deterministic_mode: bool,
    /// Tick cadence used for deterministic FPS stats.
    deterministic_tick_ms: u64,
}

/// Initial hold window in ticks (~333ms at 60Hz) on non-Kitty terminals,
/// bridging typical 250-500ms OS initial key-repeat delays without hitching.
const FPS_INITIAL_HOLD_TICKS: u8 = 20;
/// Continuation hold window in ticks (~167ms at 60Hz) once repeats are streaming,
/// so releasing a key stops crisply without runaway coasting.
const FPS_CONTINUATION_HOLD_TICKS: u8 = 10;

#[derive(Debug, Default, Clone, Copy)]
struct FpsInputState {
    forward: bool,
    back: bool,
    strafe_left: bool,
    strafe_right: bool,
    turn_left: bool,
    turn_right: bool,
    pitch_up: bool,
    pitch_down: bool,
    seen_key_release: bool,
    look_stepped_this_tick: bool,
    fwd_ttl: u8,
    back_ttl: u8,
    left_ttl: u8,
    right_ttl: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EffectType {
    Metaballs,
    Shape3D,
    Plasma,
    Particles,
    Matrix,
    Tunnel,
    Fire,
    // Mathematical effects
    ReactionDiffusion,
    StrangeAttractor,
    Mandelbrot,
    Lissajous,
    FlowField,
    Julia,
    WaveInterference,
    Spiral,
    SpinLattice,
    ThreeJsModel,
    DoomE1M1,
    QuakeE1M1,
}

impl EffectType {
    const ALL: &[Self] = &[
        Self::Metaballs,
        Self::Shape3D,
        Self::Plasma,
        Self::Particles,
        Self::Matrix,
        Self::Tunnel,
        Self::Fire,
        Self::ReactionDiffusion,
        Self::StrangeAttractor,
        Self::Mandelbrot,
        Self::Lissajous,
        Self::FlowField,
        Self::Julia,
        Self::WaveInterference,
        Self::Spiral,
        Self::SpinLattice,
        Self::ThreeJsModel,
        Self::DoomE1M1,
        Self::QuakeE1M1,
    ];

    fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "metaballs" => Some(Self::Metaballs),
            "shape3d" | "shape-3d" | "shape" => Some(Self::Shape3D),
            "plasma" => Some(Self::Plasma),
            "particles" | "fireworks" => Some(Self::Particles),
            "matrix" => Some(Self::Matrix),
            "tunnel" => Some(Self::Tunnel),
            "fire" => Some(Self::Fire),
            "reaction-diffusion" | "reaction_diffusion" | "rd" => Some(Self::ReactionDiffusion),
            "strange-attractor" | "strange_attractor" | "attractor" => Some(Self::StrangeAttractor),
            "mandelbrot" | "mandel" => Some(Self::Mandelbrot),
            "lissajous" | "harmonograph" => Some(Self::Lissajous),
            "flow-field" | "flow_field" => Some(Self::FlowField),
            "julia" => Some(Self::Julia),
            "wave" | "wave-interference" | "wave_interference" => Some(Self::WaveInterference),
            "spiral" | "galaxy" => Some(Self::Spiral),
            "spin-lattice" | "spin_lattice" => Some(Self::SpinLattice),
            "threejs" | "threejs-model" | "three-model" | "model" | "model-3d" => {
                Some(Self::ThreeJsModel)
            }
            "doom" | "doom-e1m1" => Some(Self::DoomE1M1),
            "quake" | "quake-e1m1" | "e1m1" => Some(Self::QuakeE1M1),
            _ => None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Metaballs => "metaballs",
            Self::Shape3D => "shape3d",
            Self::Plasma => "plasma",
            Self::Particles => "particles",
            Self::Matrix => "matrix",
            Self::Tunnel => "tunnel",
            Self::Fire => "fire",
            Self::ReactionDiffusion => "reaction-diffusion",
            Self::StrangeAttractor => "strange-attractor",
            Self::Mandelbrot => "mandelbrot",
            Self::Lissajous => "lissajous",
            Self::FlowField => "flow-field",
            Self::Julia => "julia",
            Self::WaveInterference => "wave-interference",
            Self::Spiral => "spiral",
            Self::SpinLattice => "spin-lattice",
            Self::ThreeJsModel => "threejs-model",
            Self::DoomE1M1 => "doom-e1m1",
            Self::QuakeE1M1 => "quake-e1m1",
        }
    }

    fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&e| e == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    fn prev(self) -> Self {
        let idx = Self::ALL.iter().position(|&e| e == self).unwrap_or(0);
        Self::ALL[(idx + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    fn name(self) -> &'static str {
        match self {
            Self::Metaballs => "⬤ Metaballs",
            Self::Shape3D => "◇ 3D Shapes",
            Self::Plasma => "≋ Plasma",
            Self::Particles => "✦ Fireworks",
            Self::Matrix => "▓ Matrix Rain",
            Self::Tunnel => "◎ Tunnel",
            Self::Fire => "🔥 Fire",
            Self::ReactionDiffusion => "◉ Gray-Scott",
            Self::StrangeAttractor => "∞ Attractor",
            Self::Mandelbrot => "❋ Mandelbrot",
            Self::Lissajous => "∿ Lissajous",
            Self::FlowField => "〰 Flow Field",
            Self::Julia => "❂ Julia Set",
            Self::WaveInterference => "≈ Wave Interference",
            Self::Spiral => "✦ Spiral Galaxy",
            Self::SpinLattice => "◈ Spin Lattice",
            Self::ThreeJsModel => "◭ Three.js Model",
            Self::DoomE1M1 => "⛦ Doom E1M1",
            Self::QuakeE1M1 => "⛧ Quake E1M1",
        }
    }

    fn description(self) -> &'static str {
        match self {
            Self::Metaballs => "Organic blobs with implicit surface rendering and color mixing",
            Self::Shape3D => "Rotating wireframe geometry with perspective projection",
            Self::Plasma => "Psychedelic sine wave interference patterns",
            Self::Particles => "Explosive particle systems with gravity and trails",
            Self::Matrix => "Classic digital rain cascading down the screen",
            Self::Tunnel => "Flying through an infinite vortex tunnel",
            Self::Fire => "Cellular automaton fire simulation rising upward",
            Self::ReactionDiffusion => "Gray-Scott Turing patterns: morphogenesis simulation",
            Self::StrangeAttractor => "Clifford attractor: deterministic chaos with beauty",
            Self::Mandelbrot => "Deep zoom into the infinite fractal boundary",
            Self::Lissajous => "Harmonograph curves from overlapping oscillations",
            Self::FlowField => "Particles dancing through Perlin noise vector fields",
            Self::Julia => "The Mandelbrot's companion with morphing c parameter",
            Self::WaveInterference => "Multiple wave sources creating interference patterns",
            Self::Spiral => "Logarithmic spiral galaxy with rotating star field",
            Self::SpinLattice => "Landau-Lifshitz spin dynamics on a magnetic lattice",
            Self::ThreeJsModel => "Terminal rasterizer for Three.js mesh JSON (OpenTUI-style)",
            Self::DoomE1M1 => "Textured BSP Doom E1M1 Hangar with sprites, weapons, and physics",
            Self::QuakeE1M1 => "Textured 3D z-buffered Quake E1M1 Slipgate Complex",
        }
    }
}

// =============================================================================
// Text Effects Demo (bd-2b82)
// =============================================================================

/// Demo mode: Canvas-based effects vs Text effects
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum DemoMode {
    /// Canvas-based visual effects (metaballs, plasma, etc.)
    #[default]
    Canvas,
    /// Text effects demo (gradients, animations, typography)
    TextEffects,
}

/// Text effects tab categories (1-6 keys to switch)
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum TextEffectsTab {
    /// Horizontal, Vertical, Diagonal, Radial, Animated gradients
    #[default]
    Gradients,
    /// Wave, Bounce, Shake, Cascade, Pulse, Breathing
    Animations,
    /// Shadow, Glow, Outline, Mirror, ASCII Art
    Typography,
    /// Glitch, Chromatic, Scanline, Matrix
    SpecialFx,
    /// The ftui-extras `TextPreset` library, one preset per item
    Presets,
    /// User-toggleable effect combinations
    Combinations,
}

impl TextEffectsTab {
    const ALL: &[Self] = &[
        Self::Gradients,
        Self::Animations,
        Self::Typography,
        Self::SpecialFx,
        Self::Presets,
        Self::Combinations,
    ];

    fn from_key(n: u8) -> Option<Self> {
        match n {
            1 => Some(Self::Gradients),
            2 => Some(Self::Animations),
            3 => Some(Self::Typography),
            4 => Some(Self::SpecialFx),
            5 => Some(Self::Presets),
            6 => Some(Self::Combinations),
            _ => None,
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|&t| t == self).unwrap_or(0)
    }

    fn name(self) -> &'static str {
        match self {
            Self::Gradients => "Gradients",
            Self::Animations => "Animations",
            Self::Typography => "Typography",
            Self::SpecialFx => "Special FX",
            Self::Presets => "Presets",
            Self::Combinations => "Combos",
        }
    }

    fn effect_count(self) -> usize {
        match self {
            Self::Gradients => 5,  // Horizontal, Vertical, Diagonal, Radial, Animated
            Self::Animations => 6, // Wave, Bounce, Shake, Cascade, Pulse, OrganicPulse
            Self::Typography => 5, // Shadow, Glow, Outline, Mirror, ASCII Art
            Self::SpecialFx => 4,  // Glitch, Chromatic, Scanline, Matrix
            Self::Presets => TextPreset::all().count(),
            Self::Combinations => 4, // Custom combo builder slots
        }
    }
}

/// State for the text effects demo
#[derive(Debug)]
struct TextEffectsDemo {
    /// Current tab
    tab: TextEffectsTab,
    /// Current effect index within tab (0..tab.effect_count())
    effect_idx: usize,
    /// Animation time (0.0..1.0 cycles)
    time: f64,
    /// Easing comparison mode
    easing_mode: bool,
    /// Current easing function
    easing: Easing,
    /// Combination mode: which effects are enabled [gradient, animation, typography, specialfx]
    combo_enabled: [bool; 4],
    /// Demo text to display
    demo_text: &'static str,
    /// ASCII art cache
    ascii_cache: Option<AsciiArtText>,
}

impl Default for TextEffectsDemo {
    fn default() -> Self {
        Self {
            tab: TextEffectsTab::Gradients,
            effect_idx: 0,
            time: 0.0,
            easing_mode: false,
            easing: Easing::Linear,
            combo_enabled: [true, false, false, false],
            demo_text: "FrankenTUI",
            ascii_cache: None,
        }
    }
}

impl TextEffectsDemo {
    /// Get the current effect name
    fn current_effect_name(&self) -> &'static str {
        match self.tab {
            TextEffectsTab::Gradients => match self.effect_idx {
                0 => "Horizontal Gradient",
                1 => "Vertical Gradient",
                2 => "Diagonal Gradient",
                3 => "Radial Gradient",
                _ => "Animated Gradient",
            },
            TextEffectsTab::Animations => match self.effect_idx {
                0 => "Wave",
                1 => "Bounce",
                2 => "Shake",
                3 => "Cascade",
                4 => "Pulse",
                _ => "Organic Breathing",
            },
            TextEffectsTab::Typography => match self.effect_idx {
                0 => "Shadow",
                1 => "Glow",
                2 => "Outline",
                3 => "Mirror Reflection",
                _ => "ASCII Art",
            },
            TextEffectsTab::SpecialFx => match self.effect_idx {
                0 => "Glitch",
                1 => "Chromatic Aberration",
                2 => "Scanline",
                _ => "Matrix Style",
            },
            TextEffectsTab::Presets => self.preset().name(),
            TextEffectsTab::Combinations => "Custom Combo",
        }
    }

    /// Get description for current effect
    fn current_effect_description(&self) -> &'static str {
        match self.tab {
            TextEffectsTab::Gradients => match self.effect_idx {
                0 => "Rainbow colors flowing left to right",
                1 => "Gradient transitioning from top to bottom",
                2 => "45° diagonal color sweep",
                3 => "Colors radiating from center outward",
                _ => "Moving rainbow animation",
            },
            TextEffectsTab::Animations => match self.effect_idx {
                0 => "Characters oscillate in a sine wave pattern",
                1 => "Characters bounce with physics simulation",
                2 => "Random jitter for emphasis or alerts",
                3 => "Sequential reveal from direction",
                4 => "Brightness pulsing at steady rate",
                _ => "Natural breathing with asymmetric timing",
            },
            TextEffectsTab::Typography => match self.effect_idx {
                0 => "Drop shadow for depth perception",
                1 => "Neon-style glow around characters",
                2 => "Bold outline for high contrast",
                3 => "Reflected text below baseline",
                _ => "Large block-style ASCII characters",
            },
            TextEffectsTab::SpecialFx => match self.effect_idx {
                0 => "Random character corruption and flicker",
                1 => "RGB channel separation for 3D effect",
                2 => "CRT-style horizontal lines",
                _ => "Digital rain character styling",
            },
            TextEffectsTab::Presets => self.preset().description(),
            TextEffectsTab::Combinations => "Mix and match effects with number keys",
        }
    }

    /// Cycle to next effect within current tab
    fn next_effect(&mut self) {
        let count = self.tab.effect_count();
        self.effect_idx = (self.effect_idx + 1) % count;
    }

    /// Cycle to previous effect within current tab
    fn prev_effect(&mut self) {
        let count = self.tab.effect_count();
        if count == 0 {
            return;
        }
        self.effect_idx = if self.effect_idx == 0 {
            count.saturating_sub(1)
        } else {
            self.effect_idx - 1
        };
    }

    /// Build the current text effect
    fn build_effect(&self) -> TextEffect {
        match self.tab {
            TextEffectsTab::Gradients => self.build_gradient_effect(),
            TextEffectsTab::Animations => self.build_animation_effect(),
            TextEffectsTab::Typography => self.build_typography_effect(),
            TextEffectsTab::SpecialFx => self.build_special_fx_effect(),
            // A preset is a whole effect chain plus its own colour, easing
            // and weight; the renderer builds it with StyledText::preset.
            TextEffectsTab::Presets => TextEffect::None,
            TextEffectsTab::Combinations => self.build_combo_effect(),
        }
    }

    fn variant_with_effect(&self, effect_idx: usize) -> Self {
        Self {
            tab: self.tab,
            effect_idx: effect_idx % self.tab.effect_count(),
            time: self.time,
            easing_mode: self.easing_mode,
            easing: self.easing,
            combo_enabled: self.combo_enabled,
            demo_text: self.demo_text,
            ascii_cache: self.ascii_cache.clone(),
        }
    }

    fn build_gradient_effect(&self) -> TextEffect {
        match self.effect_idx {
            0 => TextEffect::HorizontalGradient {
                gradient: ColorGradient::rainbow(),
            },
            1 => TextEffect::VerticalGradient {
                gradient: ColorGradient::sunset(),
            },
            2 => TextEffect::DiagonalGradient {
                gradient: ColorGradient::ocean(),
                angle: 45.0,
            },
            3 => TextEffect::RadialGradient {
                gradient: ColorGradient::fire(),
                center: (0.5, 0.5),
                aspect: 1.5,
            },
            _ => TextEffect::AnimatedGradient {
                gradient: ColorGradient::rainbow(),
                speed: 0.5,
            },
        }
    }

    fn build_animation_effect(&self) -> TextEffect {
        match self.effect_idx {
            0 => TextEffect::Wave {
                amplitude: 1.5,
                wavelength: 8.0,
                speed: 2.0,
                direction: Direction::Down,
            },
            1 => TextEffect::Bounce {
                height: 2.0,
                speed: 1.5,
                stagger: 0.1,
                damping: 0.85,
            },
            2 => TextEffect::Shake {
                intensity: 1.0,
                speed: 15.0,
                seed: 42,
            },
            3 => TextEffect::Cascade {
                speed: 8.0,
                direction: Direction::Right,
                stagger: 0.1,
            },
            4 => TextEffect::Pulse {
                speed: 1.5,
                min_alpha: 0.3,
            },
            _ => TextEffect::OrganicPulse {
                speed: 0.5,
                min_brightness: 0.4,
                asymmetry: 0.6,
                phase_variation: 0.2,
                seed: 42,
            },
        }
    }

    fn build_typography_effect(&self) -> TextEffect {
        match self.effect_idx {
            0..=3 => {
                // Shadow, Glow, Outline, Mirror are handled specially in render
                TextEffect::None
            }
            _ => {
                // ASCII Art is handled specially
                TextEffect::None
            }
        }
    }

    fn build_special_fx_effect(&self) -> TextEffect {
        match self.effect_idx {
            0 => TextEffect::Glitch {
                intensity: 0.3 + 0.2 * (self.time * TAU).sin(),
            },
            1 => TextEffect::ChromaticAberration {
                offset: 2,
                direction: Direction::Right,
                animated: true,
                speed: 0.5,
            },
            2 | 3 => {
                // Scanline and Matrix handled specially
                TextEffect::None
            }
            _ => TextEffect::None,
        }
    }

    /// The `TextPreset` the Presets tab shows at `effect_idx`.
    fn preset(&self) -> TextPreset {
        TextPreset::all().nth(self.effect_idx).unwrap_or_default()
    }

    fn build_combo_effect(&self) -> TextEffect {
        // Combinations return the first enabled effect
        // Multiple effects are composed in render
        if self.combo_enabled[0] {
            TextEffect::RainbowGradient { speed: 0.3 }
        } else if self.combo_enabled[1] {
            TextEffect::Wave {
                amplitude: 1.0,
                wavelength: 10.0,
                speed: 1.5,
                direction: Direction::Down,
            }
        } else if self.combo_enabled[2] {
            TextEffect::Glow {
                color: PackedRgba::rgb(100, 200, 255),
                intensity: 0.8,
            }
        } else if self.combo_enabled[3] {
            TextEffect::Glitch { intensity: 0.2 }
        } else {
            TextEffect::None
        }
    }

    /// Update animation time
    fn tick(&mut self) {
        self.time += 0.02;
        if self.time > 1.0 {
            self.time -= 1.0;
        }
    }

    /// Cycle through easing functions
    fn next_easing(&mut self) {
        self.easing = match self.easing {
            Easing::Linear => Easing::EaseIn,
            Easing::EaseIn => Easing::EaseOut,
            Easing::EaseOut => Easing::EaseInOut,
            Easing::EaseInOut => Easing::EaseInQuad,
            Easing::EaseInQuad => Easing::EaseOutQuad,
            Easing::EaseOutQuad => Easing::EaseInOutQuad,
            Easing::EaseInOutQuad => Easing::Bounce,
            Easing::Bounce => Easing::Elastic,
            Easing::Elastic => Easing::Back,
            Easing::Back => Easing::Step(4),
            Easing::Step(_) => Easing::Linear,
        };
    }

    /// Toggle a combo effect by index (1-4)
    fn toggle_combo(&mut self, idx: usize) {
        if idx < 4 {
            self.combo_enabled[idx] = !self.combo_enabled[idx];
        }
    }
}

// =============================================================================
// Color Palettes - Beautiful gradients for effects
// =============================================================================

fn palette_sunset(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Deep purple -> hot pink -> orange -> yellow
    let (r, g, b) = if t < 0.33 {
        let s = t / 0.33;
        lerp_rgb((80, 20, 120), (255, 50, 120), s)
    } else if t < 0.66 {
        let s = (t - 0.33) / 0.33;
        lerp_rgb((255, 50, 120), (255, 150, 50), s)
    } else {
        let s = (t - 0.66) / 0.34;
        lerp_rgb((255, 150, 50), (255, 255, 150), s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_ocean(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Deep blue -> cyan -> turquoise -> seafoam
    let (r, g, b) = if t < 0.5 {
        let s = t / 0.5;
        lerp_rgb((10, 30, 100), (30, 180, 220), s)
    } else {
        let s = (t - 0.5) / 0.5;
        lerp_rgb((30, 180, 220), (150, 255, 200), s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_fire(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Black -> dark red -> orange -> yellow -> white
    let (r, g, b) = if t < 0.2 {
        let s = t / 0.2;
        lerp_rgb((0, 0, 0), (80, 10, 0), s)
    } else if t < 0.4 {
        let s = (t - 0.2) / 0.2;
        lerp_rgb((80, 10, 0), (200, 50, 0), s)
    } else if t < 0.6 {
        let s = (t - 0.4) / 0.2;
        lerp_rgb((200, 50, 0), (255, 150, 20), s)
    } else if t < 0.8 {
        let s = (t - 0.6) / 0.2;
        lerp_rgb((255, 150, 20), (255, 230, 100), s)
    } else {
        let s = (t - 0.8) / 0.2;
        lerp_rgb((255, 230, 100), (255, 255, 220), s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_neon(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Cycling through neon colors
    let hue = t * 360.0;
    let (r, g, b) = hsv_to_rgb(hue, 1.0, 1.0);
    PackedRgba::rgb(r, g, b)
}

fn palette_cyberpunk(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Hot pink -> cyan with purple undertones
    let (r, g, b) = if t < 0.5 {
        let s = t / 0.5;
        lerp_rgb((255, 20, 150), (150, 50, 200), s)
    } else {
        let s = (t - 0.5) / 0.5;
        lerp_rgb((150, 50, 200), (50, 220, 255), s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_doom_wall(idx: usize) -> PackedRgba {
    // Muted browns/greys reminiscent of classic Doom E1M1 (brighter for visibility).
    const PALETTE: &[(u8, u8, u8)] = &[
        (96, 66, 44),
        (128, 88, 60),
        (160, 112, 76),
        (196, 136, 96),
        (118, 118, 118),
        (170, 170, 170),
        (122, 86, 58),
        (188, 138, 96),
        (216, 164, 120),
        (140, 100, 72),
        (164, 118, 84),
        (198, 144, 104),
    ];
    let (r, g, b) = PALETTE[idx % PALETTE.len()];
    PackedRgba::rgb(r, g, b)
}

fn palette_quake_stone(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    // Quake palette approximation (muddy browns + stone greys), brightened for legibility.
    let c1 = (78, 70, 60);
    let c2 = (108, 98, 86);
    let c3 = (148, 136, 124);
    let c4 = (126, 116, 104);

    let (r, g, b) = if t < 0.33 {
        let s = t / 0.33;
        lerp_rgb(c1, c2, s)
    } else if t < 0.66 {
        let s = (t - 0.33) / 0.33;
        lerp_rgb(c2, c3, s)
    } else {
        let s = (t - 0.66) / 0.34;
        lerp_rgb(c3, c4, s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_quake_floor(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    let c1 = (86, 72, 58);
    let c2 = (116, 96, 76);
    let c3 = (148, 122, 96);
    let c4 = (128, 108, 88);

    let (r, g, b) = if t < 0.33 {
        let s = t / 0.33;
        lerp_rgb(c1, c2, s)
    } else if t < 0.66 {
        let s = (t - 0.33) / 0.33;
        lerp_rgb(c2, c3, s)
    } else {
        let s = (t - 0.66) / 0.34;
        lerp_rgb(c3, c4, s)
    };
    PackedRgba::rgb(r, g, b)
}

fn palette_quake_ceiling(t: f64) -> PackedRgba {
    let t = t.clamp(0.0, 1.0);
    let c1 = (70, 76, 92);
    let c2 = (98, 106, 124);
    let c3 = (128, 138, 158);
    let c4 = (110, 118, 136);

    let (r, g, b) = if t < 0.33 {
        let s = t / 0.33;
        lerp_rgb(c1, c2, s)
    } else if t < 0.66 {
        let s = (t - 0.33) / 0.33;
        lerp_rgb(c2, c3, s)
    } else {
        let s = (t - 0.66) / 0.34;
        lerp_rgb(c3, c4, s)
    };
    PackedRgba::rgb(r, g, b)
}

fn lerp_rgb(a: (u8, u8, u8), b: (u8, u8, u8), t: f64) -> (u8, u8, u8) {
    (
        (a.0 as f64 + (b.0 as f64 - a.0 as f64) * t) as u8,
        (a.1 as f64 + (b.1 as f64 - a.1 as f64) * t) as u8,
        (a.2 as f64 + (b.2 as f64 - a.2 as f64) * t) as u8,
    )
}

fn hsv_to_rgb(h: f64, s: f64, v: f64) -> (u8, u8, u8) {
    let h = h % 360.0;
    let c = v * s;
    let x = c * (1.0 - ((h / 60.0) % 2.0 - 1.0).abs());
    let m = v - c;

    let (r, g, b) = match (h / 60.0) as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };

    (
        ((r + m) * 255.0) as u8,
        ((g + m) * 255.0) as u8,
        ((b + m) * 255.0) as u8,
    )
}

const PLASMA_PALETTES: [PlasmaPalette; 6] = [
    PlasmaPalette::Sunset,
    PlasmaPalette::Ocean,
    PlasmaPalette::Fire,
    PlasmaPalette::Neon,
    PlasmaPalette::Cyberpunk,
    PlasmaPalette::Galaxy,
];

fn current_fx_theme() -> ThemeInputs {
    ThemeInputs::from(theme::palette(theme::current_theme()))
}

fn next_plasma_palette(current: PlasmaPalette) -> PlasmaPalette {
    let idx = PLASMA_PALETTES
        .iter()
        .position(|&palette| palette == current)
        .unwrap_or(0);
    PLASMA_PALETTES[(idx + 1) % PLASMA_PALETTES.len()]
}

// =============================================================================
// 3D Wireframe - Multiple shapes with starfield background
// =============================================================================

#[derive(Debug, Clone)]
struct Star {
    x: f64,
    y: f64,
    z: f64,
    brightness: f64,
}

#[derive(Debug, Clone)]
struct Shape3DState {
    rotation_x: f64,
    rotation_y: f64,
    rotation_z: f64,
    shape: Shape3DType,
    stars: Vec<Star>,
    camera_z: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape3DType {
    Cube,
    Octahedron,
    Icosahedron,
    Torus,
}

impl Shape3DType {
    fn next(self) -> Self {
        match self {
            Self::Cube => Self::Octahedron,
            Self::Octahedron => Self::Icosahedron,
            Self::Icosahedron => Self::Torus,
            Self::Torus => Self::Cube,
        }
    }
}

impl Default for Shape3DState {
    fn default() -> Self {
        // 300+ stars for denser starfield (bd-3vbf.27 polish)
        let mut stars = Vec::with_capacity(350);
        for _ in 0..350 {
            stars.push(Star {
                x: rand_simple() * 2.0 - 1.0,
                y: rand_simple() * 2.0 - 1.0,
                z: rand_simple() * 5.0 + 1.0,
                brightness: rand_simple() * 0.5 + 0.5,
            });
        }
        Self {
            rotation_x: 0.0,
            rotation_y: 0.0,
            rotation_z: 0.0,
            shape: Shape3DType::Cube,
            stars,
            camera_z: 0.0,
        }
    }
}

impl Shape3DState {
    fn update(&mut self) {
        self.rotation_x += 0.018;
        self.rotation_y += 0.028;
        self.rotation_z += 0.010;
        self.camera_z += 0.05;

        // Move stars towards camera (warp effect)
        for star in &mut self.stars {
            star.z -= 0.03;
            if star.z < 0.1 {
                star.z = 5.0 + rand_simple();
                star.x = rand_simple() * 2.0 - 1.0;
                star.y = rand_simple() * 2.0 - 1.0;
            }
        }
    }

    fn project(&self, x: f64, y: f64, z: f64, width: f64, height: f64) -> (i32, i32, f64) {
        // Rotate around X
        let (y1, z1) = (
            y * self.rotation_x.cos() - z * self.rotation_x.sin(),
            y * self.rotation_x.sin() + z * self.rotation_x.cos(),
        );
        // Rotate around Y
        let (x2, z2) = (
            x * self.rotation_y.cos() + z1 * self.rotation_y.sin(),
            -x * self.rotation_y.sin() + z1 * self.rotation_y.cos(),
        );
        // Rotate around Z
        let (x3, y3) = (
            x2 * self.rotation_z.cos() - y1 * self.rotation_z.sin(),
            x2 * self.rotation_z.sin() + y1 * self.rotation_z.cos(),
        );

        // Perspective projection
        let fov = 2.0;
        let z_offset = 4.0;
        let scale = fov / (z2 + z_offset);

        let screen_x = (width / 2.0 + x3 * scale * width * 0.4) as i32;
        let screen_y = (height / 2.0 + y3 * scale * height * 0.4) as i32;

        (screen_x, screen_y, z2)
    }

    fn render(
        &self,
        painter: &mut Painter,
        width: u16,
        height: u16,
        time: f64,
        quality: FxQuality,
    ) {
        if matches!(quality, FxQuality::Off) {
            return;
        }
        let w = width as f64;
        let h = height as f64;
        let star_step = match quality {
            FxQuality::Full => 1,
            FxQuality::Reduced => 2,
            FxQuality::Minimal => 4,
            FxQuality::Off => return,
        };

        // Render starfield first
        for (idx, star) in self.stars.iter().enumerate() {
            if star_step > 1 && !idx.is_multiple_of(star_step) {
                continue;
            }
            let scale = 1.0 / star.z;
            let sx = (w / 2.0 + star.x * scale * w * 0.5) as i32;
            let sy = (h / 2.0 + star.y * scale * h * 0.5) as i32;

            let depth_fade = 1.0 - star.z / 6.0;
            let brightness = (star.brightness * depth_fade * 255.0) as u8;
            let twinkle = (1.0 + 0.35 * (time * 6.0 + star.x * 12.0 + star.y * 8.0).sin()) / 1.35;
            let b = (brightness as f64 * twinkle) as u8;

            if sx >= 0 && sx < width as i32 && sy >= 0 && sy < height as i32 {
                // Distant stars get a subtle blue tint for depth
                let blue_tint = ((1.0 - depth_fade) * 40.0) as u8;
                painter.point_colored(
                    sx,
                    sy,
                    PackedRgba::rgb(b, b, b.saturating_add(30 + blue_tint)),
                );
            }
        }

        // Render shape
        match self.shape {
            Shape3DType::Cube => self.render_cube(painter, w, h, time, quality),
            Shape3DType::Octahedron => self.render_octahedron(painter, w, h, time, quality),
            Shape3DType::Icosahedron => self.render_icosahedron(painter, w, h, time, quality),
            Shape3DType::Torus => self.render_torus(painter, w, h, time, quality),
        }
    }

    /// Draw a line with depth-based thickness (bd-3vbf.27 polish).
    /// Closer edges (lower z) are thicker (up to 3 pixels wide).
    #[allow(clippy::too_many_arguments)]
    fn draw_thick_line(
        &self,
        painter: &mut Painter,
        x0: i32,
        y0: i32,
        x1: i32,
        y1: i32,
        depth: f64,
        color: PackedRgba,
        quality: FxQuality,
    ) {
        // Closer edges (lower depth) get thicker lines
        // z ranges roughly from -2 to 2, normalize to thickness 1-3
        let base_thickness = if depth < -0.5 {
            3 // Very close: 3-pixel wide
        } else if depth < 0.5 {
            2 // Medium: 2-pixel wide
        } else {
            1 // Far: 1-pixel wide
        };
        let max_thickness = match quality {
            FxQuality::Full => 3,
            FxQuality::Reduced => 2,
            FxQuality::Minimal | FxQuality::Off => 1,
        };
        let thickness = base_thickness.min(max_thickness);

        painter.line_colored(x0, y0, x1, y1, Some(color));

        if thickness >= 2 {
            // Draw parallel lines for thickness
            painter.line_colored(
                x0.saturating_add(1),
                y0,
                x1.saturating_add(1),
                y1,
                Some(color),
            );
            painter.line_colored(
                x0,
                y0.saturating_add(1),
                x1,
                y1.saturating_add(1),
                Some(color),
            );
        }
        if thickness >= 3 {
            painter.line_colored(
                x0.saturating_sub(1),
                y0,
                x1.saturating_sub(1),
                y1,
                Some(color),
            );
            painter.line_colored(
                x0,
                y0.saturating_sub(1),
                x1,
                y1.saturating_sub(1),
                Some(color),
            );
        }
    }

    fn render_cube(&self, painter: &mut Painter, w: f64, h: f64, time: f64, quality: FxQuality) {
        let vertices = [
            (-1.0, -1.0, -1.0),
            (1.0, -1.0, -1.0),
            (1.0, 1.0, -1.0),
            (-1.0, 1.0, -1.0),
            (-1.0, -1.0, 1.0),
            (1.0, -1.0, 1.0),
            (1.0, 1.0, 1.0),
            (-1.0, 1.0, 1.0),
        ];
        let edges = [
            (0, 1),
            (1, 2),
            (2, 3),
            (3, 0),
            (4, 5),
            (5, 6),
            (6, 7),
            (7, 4),
            (0, 4),
            (1, 5),
            (2, 6),
            (3, 7),
        ];

        let projected: Vec<_> = vertices
            .iter()
            .map(|&(x, y, z)| self.project(x, y, z, w, h))
            .collect();

        for (i, &(a, b)) in edges.iter().enumerate() {
            let (x0, y0, z0) = projected[a];
            let (x1, y1, z1) = projected[b];
            let avg_z = (z0 + z1) / 2.0;
            let brightness = (1.0 - avg_z / 4.0).clamp(0.3, 1.0);

            let hue = (i as f64 / edges.len() as f64 + time * 0.1) % 1.0;
            let (r, g, b) = hsv_to_rgb(hue * 360.0, 0.8, brightness);

            self.draw_thick_line(
                painter,
                x0,
                y0,
                x1,
                y1,
                avg_z,
                PackedRgba::rgb(r, g, b),
                quality,
            );
        }
    }

    fn render_octahedron(
        &self,
        painter: &mut Painter,
        w: f64,
        h: f64,
        time: f64,
        quality: FxQuality,
    ) {
        let s = 1.5;
        let vertices = [
            (0.0, -s, 0.0),
            (0.0, s, 0.0),
            (s, 0.0, 0.0),
            (-s, 0.0, 0.0),
            (0.0, 0.0, s),
            (0.0, 0.0, -s),
        ];
        let edges = [
            (0, 2),
            (0, 3),
            (0, 4),
            (0, 5),
            (1, 2),
            (1, 3),
            (1, 4),
            (1, 5),
            (2, 4),
            (4, 3),
            (3, 5),
            (5, 2),
        ];

        let projected: Vec<_> = vertices
            .iter()
            .map(|&(x, y, z)| self.project(x, y, z, w, h))
            .collect();

        for (i, &(a, b)) in edges.iter().enumerate() {
            let (x0, y0, z0) = projected[a];
            let (x1, y1, z1) = projected[b];
            let avg_z = (z0 + z1) / 2.0;
            let brightness = (1.0 - avg_z / 4.0).clamp(0.3, 1.0);

            let color = palette_ocean((i as f64 / edges.len() as f64 + time * 0.05) % 1.0);
            let (r, g, b_val) = (
                (color.r() as f64 * brightness) as u8,
                (color.g() as f64 * brightness) as u8,
                (color.b() as f64 * brightness) as u8,
            );

            // Depth-based line thickness (bd-3vbf.27 polish)
            self.draw_thick_line(
                painter,
                x0,
                y0,
                x1,
                y1,
                avg_z,
                PackedRgba::rgb(r, g, b_val),
                quality,
            );
        }
    }

    fn render_icosahedron(
        &self,
        painter: &mut Painter,
        w: f64,
        h: f64,
        time: f64,
        quality: FxQuality,
    ) {
        let phi = (1.0 + 5.0_f64.sqrt()) / 2.0;
        let vertices = [
            (-1.0, phi, 0.0),
            (1.0, phi, 0.0),
            (-1.0, -phi, 0.0),
            (1.0, -phi, 0.0),
            (0.0, -1.0, phi),
            (0.0, 1.0, phi),
            (0.0, -1.0, -phi),
            (0.0, 1.0, -phi),
            (phi, 0.0, -1.0),
            (phi, 0.0, 1.0),
            (-phi, 0.0, -1.0),
            (-phi, 0.0, 1.0),
        ];
        let edges = [
            (0, 1),
            (0, 5),
            (0, 7),
            (0, 10),
            (0, 11),
            (1, 5),
            (1, 7),
            (1, 8),
            (1, 9),
            (2, 3),
            (2, 4),
            (2, 6),
            (2, 10),
            (2, 11),
            (3, 4),
            (3, 6),
            (3, 8),
            (3, 9),
            (4, 5),
            (4, 9),
            (4, 11),
            (5, 9),
            (5, 11),
            (6, 7),
            (6, 8),
            (6, 10),
            (7, 8),
            (7, 10),
            (8, 9),
            (10, 11),
        ];

        let projected: Vec<_> = vertices
            .iter()
            .map(|&(x, y, z)| self.project(x, y, z, w, h))
            .collect();

        for (i, &(a, b)) in edges.iter().enumerate() {
            let (x0, y0, z0) = projected[a];
            let (x1, y1, z1) = projected[b];
            let avg_z = (z0 + z1) / 2.0;
            let brightness = (1.0 - avg_z / 5.0).clamp(0.3, 1.0);

            let color = palette_sunset((i as f64 / edges.len() as f64 + time * 0.03) % 1.0);
            let (r, g, b_val) = (
                (color.r() as f64 * brightness) as u8,
                (color.g() as f64 * brightness) as u8,
                (color.b() as f64 * brightness) as u8,
            );

            // Depth-based line thickness (bd-3vbf.27 polish)
            self.draw_thick_line(
                painter,
                x0,
                y0,
                x1,
                y1,
                avg_z,
                PackedRgba::rgb(r, g, b_val),
                quality,
            );
        }
    }

    fn render_torus(&self, painter: &mut Painter, w: f64, h: f64, time: f64, quality: FxQuality) {
        let major_r = 1.2;
        let minor_r = 0.5;
        let (u_steps, v_steps, draw_cross_links) = match quality {
            FxQuality::Full => (24, 12, true),
            FxQuality::Reduced => (16, 8, true),
            FxQuality::Minimal => (10, 6, false),
            FxQuality::Off => return,
        };

        let mut points = Vec::new();
        for u in 0..u_steps {
            for v in 0..v_steps {
                let u_angle = (u as f64 / u_steps as f64) * TAU;
                let v_angle = (v as f64 / v_steps as f64) * TAU;

                let x = (major_r + minor_r * v_angle.cos()) * u_angle.cos();
                let y = (major_r + minor_r * v_angle.cos()) * u_angle.sin();
                let z = minor_r * v_angle.sin();

                points.push((u, v, self.project(x, y, z, w, h)));
            }
        }

        // Draw rings
        for u in 0..u_steps {
            for v in 0..v_steps {
                let idx = u * v_steps + v;
                let next_v = u * v_steps + (v + 1) % v_steps;
                let next_u = ((u + 1) % u_steps) * v_steps + v;

                let (_, _, (x0, y0, z0)) = points[idx];
                let (_, _, (x1, y1, _z1)) = points[next_v];
                let (_, _, (x2, y2, _z2)) = points[next_u];

                let brightness1 = (1.0 - z0 / 4.0).clamp(0.3, 1.0);
                let hue = (u as f64 / u_steps as f64 + time * 0.05) % 1.0;
                let color = palette_cyberpunk(hue);
                let (r, g, b) = (
                    (color.r() as f64 * brightness1) as u8,
                    (color.g() as f64 * brightness1) as u8,
                    (color.b() as f64 * brightness1) as u8,
                );

                painter.line_colored(x0, y0, x1, y1, Some(PackedRgba::rgb(r, g, b)));
                if draw_cross_links {
                    painter.line_colored(x0, y0, x2, y2, Some(PackedRgba::rgb(r, g, b)));
                }
            }
        }
    }
}

// =============================================================================
// Particle Fireworks - Explosions with trails
// =============================================================================

#[derive(Debug, Clone)]
struct Particle {
    x: f64,
    y: f64,
    vx: f64,
    vy: f64,
    life: f64,
    max_life: f64,
    hue: f64,
    is_rocket: bool,
    trail: Vec<(f64, f64)>,
}

#[derive(Debug, Clone)]
struct ParticleState {
    particles: Vec<Particle>,
    spawn_timer: f64,
}

impl Default for ParticleState {
    fn default() -> Self {
        Self {
            particles: Vec::with_capacity(2000),
            spawn_timer: 0.0,
        }
    }
}

impl ParticleState {
    fn update_with_quality(&mut self, quality: FxQuality) {
        if matches!(quality, FxQuality::Off) {
            return;
        }

        let spawn_threshold = match quality {
            FxQuality::Full => 22.0,
            FxQuality::Reduced => 26.0,
            FxQuality::Minimal => 32.0,
            FxQuality::Off => f64::INFINITY,
        };
        let max_particles = match quality {
            FxQuality::Full => 1500,
            FxQuality::Reduced => 1100,
            FxQuality::Minimal => 700,
            FxQuality::Off => 0,
        };
        let max_trail = match quality {
            FxQuality::Full => 14,
            FxQuality::Reduced => 10,
            FxQuality::Minimal => 6,
            FxQuality::Off => 0,
        };
        let min_explosion = match quality {
            FxQuality::Full => 80,
            FxQuality::Reduced => 60,
            FxQuality::Minimal => 40,
            FxQuality::Off => 0,
        };
        let extra_explosion = match quality {
            FxQuality::Full => 60,
            FxQuality::Reduced => 40,
            FxQuality::Minimal => 25,
            FxQuality::Off => 0,
        };

        self.spawn_timer += 1.0;

        // Launch rockets periodically
        if self.spawn_timer >= spawn_threshold {
            self.spawn_timer = 0.0;
            let x = 0.2 + rand_simple() * 0.6;
            self.particles.push(Particle {
                x,
                y: 1.0,
                vx: (rand_simple() - 0.5) * 0.01,
                vy: -0.025 - rand_simple() * 0.015,
                life: 1.0,
                max_life: 1.0,
                hue: rand_simple(),
                is_rocket: true,
                trail: Vec::new(),
            });
        }

        // Update particles
        let mut new_particles = Vec::new();

        for p in &mut self.particles {
            if max_trail > 0 && p.trail.len() > max_trail {
                let excess = p.trail.len() - max_trail;
                p.trail.drain(0..excess);
            }
            // Store trail position - longer trails for more dramatic effect (bd-3vbf.27 polish)
            if p.trail.len() < max_trail {
                p.trail.push((p.x, p.y));
            } else {
                p.trail.remove(0);
                p.trail.push((p.x, p.y));
            }

            p.x += p.vx;
            p.y += p.vy;

            if p.is_rocket {
                p.vy += 0.0005; // Less gravity for rockets
                p.life -= 0.015;

                // Explode when rocket dies or reaches apex
                if p.life <= 0.0 || p.vy > 0.0 {
                    // Create explosion with variety (bd-3vbf.27 polish)
                    // More particles (80-140 range) with varied patterns
                    let num_particles =
                        min_explosion + (rand_simple() * extra_explosion as f64) as usize;
                    let pattern = (rand_simple() * 3.0) as u8; // 0=circular, 1=ring, 2=starburst

                    for i in 0..num_particles {
                        let angle = match pattern {
                            0 => rand_simple() * TAU, // Circular: random angles
                            1 => (i as f64 / num_particles as f64) * TAU + rand_simple() * 0.1, // Ring: evenly spaced
                            _ => {
                                // Starburst: concentrated in rays
                                let ray = (rand_simple() * 8.0).floor();
                                ray / 8.0 * TAU + (rand_simple() - 0.5) * 0.15
                            }
                        };

                        // More varied speeds for dynamic look
                        let base_speed = match pattern {
                            1 => 0.015 + rand_simple() * 0.01,  // Ring: tighter speed range
                            _ => 0.008 + rand_simple() * 0.025, // Others: wider speed range
                        };

                        let hue_variation = p.hue + (rand_simple() - 0.5) * 0.15; // Slightly more color variation
                        let life_variation = 0.8 + rand_simple() * 0.4; // Varied lifetimes

                        new_particles.push(Particle {
                            x: p.x,
                            y: p.y,
                            vx: angle.cos() * base_speed,
                            vy: angle.sin() * base_speed,
                            life: life_variation,
                            max_life: life_variation,
                            hue: hue_variation.rem_euclid(1.0),
                            is_rocket: false,
                            trail: Vec::new(),
                        });
                    }
                    p.life = 0.0;
                }
            } else {
                p.vy += 0.0006; // Gravity
                p.life -= 0.012;
                p.vx *= 0.99; // Air resistance
                p.vy *= 0.99;
            }
        }

        // Remove dead particles and add new ones
        self.particles.retain(|p| p.life > 0.0);
        self.particles.extend(new_particles);

        // Limit total particles
        if self.particles.len() > max_particles {
            let drain = (self.particles.len() - max_particles).min(500);
            self.particles.drain(0..drain);
        }
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        for p in &self.particles {
            // Draw trail with hue shift along length for sparkle effect
            for (i, &(tx, ty)) in p.trail.iter().enumerate() {
                let trail_frac = i as f64 / p.trail.len() as f64;
                let trail_life = trail_frac * p.life;
                if trail_life > 0.1 {
                    let px = (tx * width as f64) as i32;
                    let py = (ty * height as f64) as i32;
                    let trail_hue = (p.hue + trail_frac * 0.08).rem_euclid(1.0);
                    let (r, g, b) = hsv_to_rgb(trail_hue * 360.0, 0.75, trail_life * 0.55);
                    painter.point_colored(px, py, PackedRgba::rgb(r, g, b));
                }
            }

            // Draw particle
            let px = (p.x * width as f64) as i32;
            let py = (p.y * height as f64) as i32;

            let brightness = p.life / p.max_life;
            let saturation = if p.is_rocket { 0.3 } else { 0.9 };
            let (r, g, b) = hsv_to_rgb(p.hue * 360.0, saturation, brightness);

            painter.point_colored(px, py, PackedRgba::rgb(r, g, b));

            // Glow for bright particles — warm-tinted halo
            if brightness > 0.65 && !p.is_rocket {
                let glow_v = brightness * 0.45;
                let (gr, gg, gb) = hsv_to_rgb(p.hue * 360.0, 0.3, glow_v);
                let glow = PackedRgba::rgb(gr, gg, gb);
                painter.point_colored(px.saturating_add(1), py, glow);
                painter.point_colored(px.saturating_sub(1), py, glow);
                painter.point_colored(px, py.saturating_add(1), glow);
                painter.point_colored(px, py.saturating_sub(1), glow);
            }
        }
    }
}

// =============================================================================
// Matrix Rain - Digital rain effect
// =============================================================================

#[derive(Debug, Clone)]
struct MatrixDrop {
    x: usize,
    y: f64,
    speed: f64,
    length: usize,
    chars: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
struct MatrixState {
    drops: Vec<MatrixDrop>,
    width: usize,
    initialized: bool,
}

impl MatrixState {
    fn init(&mut self, width: usize) {
        if self.initialized && self.width == width {
            return;
        }
        self.width = width;
        self.drops.clear();

        // Create drops for each column
        for x in 0..width {
            if rand_simple() < 0.7 {
                self.spawn_drop(x);
            }
        }
        self.initialized = true;
    }

    fn spawn_drop(&mut self, x: usize) {
        let length = 8 + (rand_simple() * 20.0) as usize;
        let mut chars = Vec::with_capacity(length);
        for _ in 0..length {
            chars.push((rand_simple() * 94.0 + 33.0) as u8); // Printable ASCII
        }
        self.drops.push(MatrixDrop {
            x,
            y: -(rand_simple() * 20.0),
            speed: 0.3 + rand_simple() * 0.4,
            length,
            chars,
        });
    }

    fn update(&mut self, height: usize) {
        if !self.initialized {
            return;
        }

        for drop in &mut self.drops {
            drop.y += drop.speed;

            // Randomly change characters
            if rand_simple() < 0.1 {
                let idx = (rand_simple() * drop.chars.len() as f64) as usize;
                if idx < drop.chars.len() {
                    drop.chars[idx] = (rand_simple() * 94.0 + 33.0) as u8;
                }
            }
        }

        // Remove drops that are off screen and spawn new ones
        self.drops
            .retain(|d| (d.y as i32 - d.length as i32) < height as i32);

        for x in 0..self.width {
            if !self.drops.iter().any(|d| d.x == x) && rand_simple() < 0.03 {
                self.spawn_drop(x);
            }
        }
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        if !self.initialized {
            return;
        }

        // Scale from character columns to pixel columns
        let char_width = width as usize / self.width.max(1);

        for drop in &self.drops {
            let px = (drop.x * char_width.max(1)) as i32;

            for (i, &_ch) in drop.chars.iter().enumerate() {
                let char_y = drop.y as i32 - i as i32;
                if char_y < 0 || char_y >= height as i32 {
                    continue;
                }

                // Calculate brightness - head is brightest
                let brightness = if i == 0 {
                    1.0
                } else {
                    1.0 - (i as f64 / drop.length as f64)
                };

                let (r, g, b) = if i == 0 {
                    (200, 255, 200) // White-green head
                } else {
                    let g = (brightness * 200.0) as u8;
                    (0, g, (g / 4).min(50))
                };

                // Draw the "character" as a small cluster of braille dots
                for dy in 0..2 {
                    for dx in 0..char_width.min(2) as i32 {
                        painter.point_colored(px + dx, char_y * 2 + dy, PackedRgba::rgb(r, g, b));
                    }
                }
            }
        }
    }
}

// =============================================================================
// Tunnel - Flying through a tunnel effect
// =============================================================================

#[derive(Debug, Clone, Default)]
struct TunnelState {
    offset: f64,
}

impl TunnelState {
    fn update(&mut self) {
        self.offset += 0.08;
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        let cx = width as f64 / 2.0;
        let cy = height as f64 / 2.0;
        let max_dist = (cx * cx + cy * cy).sqrt();

        for py in 0..height as i32 {
            for px in 0..width as i32 {
                let dx = px as f64 - cx;
                let dy = py as f64 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let angle = dy.atan2(dx);

                if dist < 2.0 {
                    continue; // Center void
                }

                // Tunnel depth based on distance from center
                let depth = max_dist / dist;
                let u = angle / TAU + 0.5;
                let v = depth * 0.5 + self.offset;

                // Create tunnel rings pattern
                let ring = ((v * 8.0).floor() as i32).rem_euclid(2) as f64;
                let segment = ((u * 16.0).floor() as i32).rem_euclid(2) as f64;
                let checker = (ring + segment).rem_euclid(2.0);

                // Color based on depth and pattern
                let depth_fade = (1.0 - 1.0 / depth.max(1.0)).clamp(0.0, 1.0);
                let base_brightness = 0.2 + 0.6 * checker;
                let brightness = base_brightness * depth_fade;

                let hue = (u + self.offset * 0.1) % 1.0;
                let color = palette_cyberpunk(hue);
                let r = (color.r() as f64 * brightness) as u8;
                let g = (color.g() as f64 * brightness) as u8;
                let b = (color.b() as f64 * brightness) as u8;

                painter.point_colored(px, py, PackedRgba::rgb(r, g, b));
            }
        }
    }
}

// =============================================================================
// Fire - Realistic fire simulation
// =============================================================================

#[derive(Debug, Clone, Default)]
struct FireState {
    buffer: Vec<f64>,
    width: usize,
    height: usize,
    initialized: bool,
}

impl FireState {
    fn init(&mut self, width: usize, height: usize) {
        if self.initialized && self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        self.buffer = vec![0.0; width * height];
        self.initialized = true;
    }

    fn update(&mut self) {
        if !self.initialized || self.width == 0 || self.height == 0 {
            return;
        }

        // Set fire source at bottom
        let bottom = self.height - 1;
        for x in 0..self.width {
            self.buffer[bottom * self.width + x] = 0.8 + rand_simple() * 0.2;
        }

        // Propagate fire upward with cooling
        for y in 0..self.height - 1 {
            for x in 0..self.width {
                let below = (y + 1) * self.width + x;
                let left = if x > 0 {
                    (y + 1) * self.width + x - 1
                } else {
                    below
                };
                let right = if x < self.width - 1 {
                    (y + 1) * self.width + x + 1
                } else {
                    below
                };
                let below2 = if y + 2 < self.height {
                    (y + 2) * self.width + x
                } else {
                    below
                };

                // Average with neighbors and cool down
                let avg = (self.buffer[below]
                    + self.buffer[left]
                    + self.buffer[right]
                    + self.buffer[below2])
                    / 4.0;

                // Random cooling factor
                let cooling = 0.02 + rand_simple() * 0.03;
                let new_val = (avg - cooling).max(0.0);

                // Add some turbulence
                let turbulence = if rand_simple() < 0.1 {
                    (rand_simple() - 0.5) * 0.1
                } else {
                    0.0
                };

                self.buffer[y * self.width + x] = (new_val + turbulence).clamp(0.0, 1.0);
            }
        }
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        if !self.initialized || self.width == 0 || self.height == 0 || width == 0 || height == 0 {
            return;
        }

        let scale_x = self.width as f64 / width as f64;
        let scale_y = self.height as f64 / height as f64;

        for py in 0..height as i32 {
            for px in 0..width as i32 {
                let gx = ((px as f64 * scale_x) as usize).min(self.width - 1);
                let gy = ((py as f64 * scale_y) as usize).min(self.height - 1);
                let val = self.buffer[gy * self.width + gx];

                if val > 0.01 {
                    let color = palette_fire(val);
                    painter.point_colored(px, py, color);
                }
            }
        }
    }
}

// =============================================================================
// Reaction-Diffusion (Gray-Scott) - Turing pattern morphogenesis
// =============================================================================

#[derive(Debug, Clone)]
struct ReactionDiffusionState {
    // Chemical concentrations: U (activator) and V (inhibitor)
    u: Vec<f64>,
    v: Vec<f64>,
    u_next: Vec<f64>,
    v_next: Vec<f64>,
    width: usize,
    height: usize,
    initialized: bool,
    // Gray-Scott parameters - these create beautiful organic patterns
    feed: f64, // Feed rate (F)
    kill: f64, // Kill rate (k)
    du: f64,   // Diffusion rate of U
    dv: f64,   // Diffusion rate of V
}

impl Default for ReactionDiffusionState {
    fn default() -> Self {
        Self {
            u: Vec::new(),
            v: Vec::new(),
            u_next: Vec::new(),
            v_next: Vec::new(),
            width: 0,
            height: 0,
            initialized: false,
            // Classic coral/maze pattern parameters
            feed: 0.055,
            kill: 0.062,
            du: 1.0,
            dv: 0.5,
        }
    }
}

impl ReactionDiffusionState {
    fn init(&mut self, width: usize, height: usize) {
        if self.initialized && self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        let size = width * height;
        self.u = vec![1.0; size];
        self.v = vec![0.0; size];
        self.u_next = vec![0.0; size];
        self.v_next = vec![0.0; size];

        // Seed with random spots of V
        for _ in 0..15 {
            let cx = (rand_simple() * width as f64) as usize;
            let cy = (rand_simple() * height as f64) as usize;
            let r = 3 + (rand_simple() * 5.0) as usize;
            for dy in 0..r * 2 {
                for dx in 0..r * 2 {
                    let x = (cx + dx).saturating_sub(r);
                    let y = (cy + dy).saturating_sub(r);
                    if x < width && y < height {
                        let dist =
                            ((dx as i32 - r as i32).pow(2) + (dy as i32 - r as i32).pow(2)) as f64;
                        if dist < (r * r) as f64 {
                            let idx = y * width + x;
                            self.u[idx] = 0.5;
                            self.v[idx] = 0.25;
                        }
                    }
                }
            }
        }
        self.initialized = true;
    }

    fn update(&mut self) {
        if !self.initialized || self.width < 3 || self.height < 3 {
            return;
        }

        let w = self.width;
        let h = self.height;
        let size = w * h;
        if self.u_next.len() != size {
            self.u_next = vec![0.0; size];
            self.v_next = vec![0.0; size];
        }
        self.u_next.copy_from_slice(&self.u);
        self.v_next.copy_from_slice(&self.v);
        {
            let (u, v) = (&self.u, &self.v);
            let (new_u, new_v) = (&mut self.u_next, &mut self.v_next);

            // Gray-Scott reaction-diffusion equations
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let idx = y * w + x;
                    let u_val = u[idx];
                    let v_val = v[idx];

                    // Laplacian (5-point stencil)
                    let lap_u = u[idx - 1] + u[idx + 1] + u[idx - w] + u[idx + w] - 4.0 * u_val;
                    let lap_v = v[idx - 1] + v[idx + 1] + v[idx - w] + v[idx + w] - 4.0 * v_val;

                    // Reaction terms
                    let uvv = u_val * v_val * v_val;
                    let du_dt = self.du * lap_u - uvv + self.feed * (1.0 - u_val);
                    let dv_dt = self.dv * lap_v + uvv - (self.feed + self.kill) * v_val;

                    // Euler integration with dt = 1.0
                    new_u[idx] = (u_val + du_dt).clamp(0.0, 1.0);
                    new_v[idx] = (v_val + dv_dt).clamp(0.0, 1.0);
                }
            }
        }

        std::mem::swap(&mut self.u, &mut self.u_next);
        std::mem::swap(&mut self.v, &mut self.v_next);
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        if !self.initialized || self.width == 0 || self.height == 0 {
            return;
        }

        let scale_x = self.width as f64 / width as f64;
        let scale_y = self.height as f64 / height as f64;

        for py in 0..height as i32 {
            for px in 0..width as i32 {
                let gx = ((px as f64 * scale_x) as usize).min(self.width - 1);
                let gy = ((py as f64 * scale_y) as usize).min(self.height - 1);
                let idx = gy * self.width + gx;

                let v = self.v[idx];
                if v > 0.05 {
                    // Beautiful organic palette based on concentration
                    let color = palette_ocean(v * 1.5);
                    painter.point_colored(px, py, color);
                }
            }
        }
    }
}

// =============================================================================
// Strange Attractor - Clifford attractor with beautiful chaos
// =============================================================================

#[derive(Debug, Clone)]
struct AttractorPoint {
    x: f64,
    y: f64,
    age: f64,
    hue: f64,
}

#[derive(Debug, Clone)]
struct AttractorState {
    points: Vec<AttractorPoint>,
    // Clifford attractor parameters: x' = sin(a*y) + c*cos(a*x), y' = sin(b*x) + d*cos(b*y)
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    time: f64,
}

impl Default for AttractorState {
    fn default() -> Self {
        Self {
            points: Vec::new(),
            // Beautiful swirling parameters
            a: -1.4,
            b: 1.6,
            c: 1.0,
            d: 0.7,
            time: 0.0,
        }
    }
}

impl AttractorState {
    fn update(&mut self) {
        self.time += 0.002;

        // Slowly evolve parameters for morphing patterns
        let t = self.time;
        self.a = -1.4 + 0.3 * (t * 0.7).sin();
        self.b = 1.6 + 0.2 * (t * 0.5).cos();
        self.c = 1.0 + 0.3 * (t * 0.3).sin();
        self.d = 0.7 + 0.2 * (t * 0.4).cos();

        // Spawn new points
        if self.points.len() < 5000 {
            for _ in 0..50 {
                self.points.push(AttractorPoint {
                    x: rand_simple() * 4.0 - 2.0,
                    y: rand_simple() * 4.0 - 2.0,
                    age: 0.0,
                    hue: rand_simple(),
                });
            }
        }

        // Update points using Clifford attractor equations
        for p in &mut self.points {
            let new_x = (self.a * p.y).sin() + self.c * (self.a * p.x).cos();
            let new_y = (self.b * p.x).sin() + self.d * (self.b * p.y).cos();
            p.x = new_x;
            p.y = new_y;
            p.age += 0.01;
            p.hue = (p.hue + 0.001) % 1.0;
        }

        // Remove old points
        self.points.retain(|p| p.age < 2.0);
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        let w = width as f64;
        let h = height as f64;
        let scale = (w.min(h) / 5.0).max(1.0);
        let cx = w / 2.0;
        let cy = h / 2.0;

        for p in &self.points {
            let sx = (cx + p.x * scale) as i32;
            let sy = (cy + p.y * scale) as i32;

            if sx >= 0 && sx < width as i32 && sy >= 0 && sy < height as i32 {
                let brightness = 1.0 - (p.age / 2.0).min(1.0);
                let (r, g, b) = hsv_to_rgb(p.hue * 360.0, 0.9, brightness);
                painter.point_colored(sx, sy, PackedRgba::rgb(r, g, b));
            }
        }
    }
}

// =============================================================================
// Mandelbrot - Deep zoom into the fractal with smooth coloring
// =============================================================================

#[derive(Debug, Clone)]
struct MandelbrotState {
    center_x: f64,
    center_y: f64,
    zoom: f64,
    max_iter: u32,
    time: f64,
}

impl Default for MandelbrotState {
    fn default() -> Self {
        Self {
            // Interesting zoom target near the "seahorse valley"
            center_x: -0.743643887037151,
            center_y: 0.131825904205330,
            zoom: 1.0,
            max_iter: 100,
            time: 0.0,
        }
    }
}

impl MandelbrotState {
    fn update(&mut self) {
        self.time += 0.02;
        // Continuous zoom with periodic reset
        self.zoom *= 1.015;
        if self.zoom > 1e8 {
            self.zoom = 1.0;
            // Pick a new interesting location
            let locations = [
                (-0.743643887037151, 0.131825904205330), // Seahorse valley
                (-0.16, 1.0405),                         // Branch tip
                (-1.25066, 0.02012),                     // Mini Mandelbrot
                (-0.77568377, 0.13646737),               // Spiral
            ];
            let idx = (rand_simple() * locations.len() as f64) as usize;
            let loc = locations[idx.min(locations.len() - 1)];
            self.center_x = loc.0;
            self.center_y = loc.1;
        }
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        if width == 0 || height == 0 {
            return;
        }

        let w = width as f64;
        let h = height as f64;
        let scale = 3.5 / (self.zoom * w.min(h));
        let ln2 = 2.0_f64.ln();
        let max_iter = self.max_iter;
        let time_hue_offset = self.time * 0.1;
        let half_w = w / 2.0;
        let half_h = h / 2.0;

        for py in 0..height as i32 {
            let y0 = self.center_y + (py as f64 - half_h) * scale;
            let y0_sq = y0 * y0;

            for px in 0..width as i32 {
                let x0 = self.center_x + (px as f64 - half_w) * scale;

                // Cardioid check: points inside the main cardioid never escape.
                // q = (x0 - 1/4)^2 + y0^2; if q*(q + (x0 - 1/4)) <= y0^2/4 → interior.
                let xm = x0 - 0.25;
                let q = xm * xm + y0_sq;
                if q * (q + xm) <= 0.25 * y0_sq {
                    continue; // same as reaching max_iter → no color output
                }
                // Period-2 bulb check: (x0+1)^2 + y0^2 <= 1/16 → interior.
                let xp1 = x0 + 1.0;
                if xp1 * xp1 + y0_sq <= 0.0625 {
                    continue;
                }

                let mut x = 0.0_f64;
                let mut y = 0.0_f64;
                let mut x2 = 0.0_f64;
                let mut y2 = 0.0_f64;
                let mut iter = 0u32;

                while x2 + y2 <= 256.0 && iter < max_iter {
                    y = 2.0 * x * y + y0;
                    x = x2 - y2 + x0;
                    x2 = x * x;
                    y2 = y * y;
                    iter += 1;
                }

                if iter < max_iter {
                    let log_zn = (x2 + y2).ln() / 2.0;
                    let nu = (log_zn / ln2).ln() / ln2;
                    let smooth_iter = iter as f64 + 1.0 - nu;

                    let t = (smooth_iter / 50.0 + time_hue_offset) % 1.0;
                    let color = palette_sunset(t);
                    painter.point_colored(px, py, color);
                }
            }
        }
    }
}

// =============================================================================
// Lissajous - Harmonograph-style overlapping harmonic curves
// =============================================================================

#[derive(Debug, Clone)]
struct LissajousCurve {
    freq_x: f64,
    freq_y: f64,
    phase_x: f64,
    phase_y: f64,
    decay: f64,
    hue: f64,
}

#[derive(Debug, Clone)]
struct LissajousState {
    curves: Vec<LissajousCurve>,
    time: f64,
    trail_buffer: Vec<(i32, i32, f64, f64)>, // x, y, age, hue
}

impl Default for LissajousState {
    fn default() -> Self {
        // Create multiple overlapping harmonograph curves
        let curves = vec![
            LissajousCurve {
                freq_x: 3.0,
                freq_y: 2.0,
                phase_x: 0.0,
                phase_y: TAU / 4.0,
                decay: 0.002,
                hue: 0.0,
            },
            LissajousCurve {
                freq_x: 5.0,
                freq_y: 4.0,
                phase_x: TAU / 3.0,
                phase_y: 0.0,
                decay: 0.003,
                hue: 0.33,
            },
            LissajousCurve {
                freq_x: 7.0,
                freq_y: 6.0,
                phase_x: TAU / 6.0,
                phase_y: TAU / 2.0,
                decay: 0.001,
                hue: 0.66,
            },
        ];
        Self {
            curves,
            time: 0.0,
            trail_buffer: Vec::with_capacity(10000),
        }
    }
}

impl LissajousState {
    fn update(&mut self) {
        self.time += 0.05;

        // Age and remove old trail points
        for point in &mut self.trail_buffer {
            point.2 += 0.02; // age
        }
        self.trail_buffer.retain(|p| p.2 < 1.5);
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        let w = width as f64;
        let h = height as f64;
        let cx = w / 2.0;
        let cy = h / 2.0;
        let scale = (w.min(h) * 0.4).max(1.0);

        // Draw trail buffer
        for &(px, py, age, hue) in &self.trail_buffer {
            if px >= 0 && px < width as i32 && py >= 0 && py < height as i32 {
                let brightness = (1.0 - age / 1.5).max(0.0);
                let (r, g, b) = hsv_to_rgb(hue * 360.0, 0.8, brightness);
                painter.point_colored(px, py, PackedRgba::rgb(r, g, b));
            }
        }

        // Draw each curve with many sample points
        let t = self.time;
        for curve in &self.curves {
            let decay_factor = (-curve.decay * t).exp();
            for i in 0..500 {
                let ti = t - i as f64 * 0.02;
                if ti < 0.0 {
                    continue;
                }
                let d = (-curve.decay * ti).exp();

                let x = (curve.freq_x * ti + curve.phase_x).sin() * d;
                let y = (curve.freq_y * ti + curve.phase_y).sin() * d;

                let sx = (cx + x * scale) as i32;
                let sy = (cy + y * scale) as i32;

                if sx >= 0 && sx < width as i32 && sy >= 0 && sy < height as i32 {
                    let brightness = (d / decay_factor).min(1.0) * (1.0 - i as f64 / 500.0);
                    let hue = (curve.hue + ti * 0.01) % 1.0;
                    let (r, g, b) = hsv_to_rgb(hue * 360.0, 0.9, brightness);
                    painter.point_colored(sx, sy, PackedRgba::rgb(r, g, b));
                }
            }
        }
    }
}

// =============================================================================
// Flow Field - Particles following Perlin noise vector field
// =============================================================================

#[derive(Debug, Clone)]
struct FlowParticle {
    x: f64,
    y: f64,
    prev_x: f64,
    prev_y: f64,
    hue: f64,
    age: f64,
}

#[derive(Debug, Clone)]
struct FlowFieldState {
    particles: Vec<FlowParticle>,
    time: f64,
    noise_scale: f64,
}

impl Default for FlowFieldState {
    fn default() -> Self {
        Self {
            particles: Vec::with_capacity(2000),
            time: 0.0,
            noise_scale: 0.008,
        }
    }
}

impl FlowFieldState {
    fn update_with_quality(&mut self, quality: FxQuality) {
        if matches!(quality, FxQuality::Off) {
            return;
        }

        let target_particles = match quality {
            FxQuality::Full => 1500,
            FxQuality::Reduced => 1100,
            FxQuality::Minimal => 700,
            FxQuality::Off => 0,
        };

        if self.particles.len() > target_particles {
            self.particles.truncate(target_particles);
        }

        self.time += 0.03;

        // Spawn new particles
        while self.particles.len() < target_particles {
            let x = rand_simple();
            let y = rand_simple();
            self.particles.push(FlowParticle {
                x,
                y,
                prev_x: x,
                prev_y: y,
                hue: rand_simple(),
                age: 0.0,
            });
        }

        // Update particles following the flow field
        let time = self.time;
        let noise_scale = self.noise_scale;
        for p in &mut self.particles {
            p.prev_x = p.x;
            p.prev_y = p.y;

            // Sample noise field to get flow direction (inline to avoid borrow issues)
            let nx = p.x / noise_scale + time;
            let ny = p.y / noise_scale;
            let n1 = (nx * 1.0 + ny * 1.7).sin();
            let n2 = (nx * 2.3 - ny * 1.2 + time * 0.5).sin() * 0.5;
            let n3 = (nx * 4.1 + ny * 3.7 - time * 0.3).sin() * 0.25;
            let n4 = ((nx + ny) * 0.7 + time * 0.2).cos() * 0.3;
            let noise = (n1 + n2 + n3 + n4) / 2.05;
            let angle = noise * TAU * 2.0;

            // Move particle along flow
            let speed = 0.005;
            p.x += angle.cos() * speed;
            p.y += angle.sin() * speed;
            p.age += 0.01;
            p.hue = (p.hue + 0.001) % 1.0;

            // Wrap around edges
            if p.x < 0.0 {
                p.x = 1.0;
                p.prev_x = 1.0;
            }
            if p.x > 1.0 {
                p.x = 0.0;
                p.prev_x = 0.0;
            }
            if p.y < 0.0 {
                p.y = 1.0;
                p.prev_y = 1.0;
            }
            if p.y > 1.0 {
                p.y = 0.0;
                p.prev_y = 0.0;
            }
        }

        // Remove old particles
        self.particles.retain(|p| p.age < 3.0);
        if self.particles.len() > target_particles {
            self.particles.truncate(target_particles);
        }
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        let w = width as f64;
        let h = height as f64;

        for p in &self.particles {
            let sx = (p.x * w) as i32;
            let sy = (p.y * h) as i32;
            let px = (p.prev_x * w) as i32;
            let py = (p.prev_y * h) as i32;

            // Only draw if within bounds and not wrapping
            let dx = (sx - px).abs();
            let dy = (sy - py).abs();
            if dx < width as i32 / 2 && dy < height as i32 / 2 {
                let brightness = (1.0 - p.age / 3.0).max(0.0);
                let (r, g, b) = hsv_to_rgb(p.hue * 360.0, 0.85, brightness);
                let color = PackedRgba::rgb(r, g, b);

                // Draw line from previous to current position
                painter.line_colored(px, py, sx, sy, Some(color));
            }
        }
    }
}

// =============================================================================
// Julia Set - Animated companion to Mandelbrot with morphing c parameter
// =============================================================================

#[derive(Debug, Clone)]
struct JuliaState {
    // Complex c parameter that animates around interesting values
    c_real: f64,
    c_imag: f64,
    time: f64,
    max_iter: u32,
    zoom: f64,
}

impl Default for JuliaState {
    fn default() -> Self {
        Self {
            c_real: -0.7269,
            c_imag: 0.1889,
            time: 0.0,
            max_iter: 80,
            zoom: 1.0,
        }
    }
}

impl JuliaState {
    fn update(&mut self) {
        self.time += 0.015;
        // Animate c along a lemniscate (figure-8 curve) for beautiful morphing
        let t = self.time;
        self.c_real = 0.7885 * (t * 0.4).cos();
        self.c_imag = 0.7885 * (t * 0.4).sin() * (2.0 * t * 0.4).cos();
        // Gentle zoom oscillation
        self.zoom = 1.0 + 0.3 * (t * 0.2).sin();
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16) {
        if width == 0 || height == 0 {
            return;
        }

        let w = width as f64;
        let h = height as f64;
        let scale = 3.0 / (self.zoom * w.min(h));

        for py in 0..height as i32 {
            for px in 0..width as i32 {
                // Map pixel to complex plane centered at origin
                let mut x = (px as f64 - w / 2.0) * scale;
                let mut y = (py as f64 - h / 2.0) * scale;

                let mut iter = 0u32;
                while x * x + y * y <= 256.0 && iter < self.max_iter {
                    let xtemp = x * x - y * y + self.c_real;
                    y = 2.0 * x * y + self.c_imag;
                    x = xtemp;
                    iter += 1;
                }

                if iter < self.max_iter {
                    // Smooth coloring
                    let log_zn = (x * x + y * y).ln() / 2.0;
                    let nu = (log_zn / 2.0_f64.ln()).ln() / 2.0_f64.ln();
                    let smooth_iter = iter as f64 + 1.0 - nu;
                    let t = (smooth_iter / 40.0 + self.time * 0.05) % 1.0;
                    let color = palette_cyberpunk(t);
                    painter.point_colored(px, py, color);
                }
            }
        }
    }
}

// =============================================================================
// Wave Interference - Multiple wave sources creating interference patterns
// =============================================================================

#[derive(Debug, Clone)]
struct WaveSource {
    x: f64,
    y: f64,
    freq: f64,
    phase: f64,
    amplitude: f64,
}

#[derive(Debug, Clone)]
struct WaveInterferenceState {
    sources: Vec<WaveSource>,
    time: f64,
}

impl Default for WaveInterferenceState {
    fn default() -> Self {
        Self {
            sources: vec![
                WaveSource {
                    x: 0.25,
                    y: 0.5,
                    freq: 15.0,
                    phase: 0.0,
                    amplitude: 1.0,
                },
                WaveSource {
                    x: 0.75,
                    y: 0.5,
                    freq: 15.0,
                    phase: 0.0,
                    amplitude: 1.0,
                },
                WaveSource {
                    x: 0.5,
                    y: 0.25,
                    freq: 12.0,
                    phase: TAU / 3.0,
                    amplitude: 0.8,
                },
                WaveSource {
                    x: 0.5,
                    y: 0.75,
                    freq: 12.0,
                    phase: TAU / 3.0,
                    amplitude: 0.8,
                },
            ],
            time: 0.0,
        }
    }
}

impl WaveInterferenceState {
    fn update(&mut self) {
        if self.sources.len() < 2 {
            return;
        }
        self.time += 0.08;
        // Slowly move sources in circular patterns
        let t = self.time * 0.1;
        self.sources[0].x = 0.25 + 0.1 * t.cos();
        self.sources[0].y = 0.5 + 0.1 * t.sin();
        self.sources[1].x = 0.75 + 0.1 * (t + TAU / 2.0).cos();
        self.sources[1].y = 0.5 + 0.1 * (t + TAU / 2.0).sin();
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16, quality: FxQuality) {
        if width == 0 || height == 0 {
            return;
        }
        if self.sources.is_empty() {
            return;
        }

        let stride = fx_stride_for_area(quality, width, height, 12_000);
        if stride == 0 {
            return;
        }

        let w = width as f64;
        let h = height as f64;
        let inv_w = 1.0 / w;
        let inv_h = 1.0 / h;
        let sources = &self.sources;
        let denom = sources.len() as f64;

        for py in (0..height as usize).step_by(stride) {
            for px in (0..width as usize).step_by(stride) {
                let x = px as f64 * inv_w;
                let y = py as f64 * inv_h;

                // Sum waves from all sources (superposition principle)
                let mut sum = 0.0;
                for source in sources {
                    let dx = x - source.x;
                    let dy = y - source.y;
                    let dist = (dx * dx + dy * dy).sqrt();
                    // Wave equation: A * sin(k*r - omega*t + phi)
                    let wave =
                        source.amplitude * (source.freq * dist - self.time + source.phase).sin();
                    sum += wave;
                }

                // Normalize and map to color
                let normalized = (sum / denom + 1.0) / 2.0;
                let color = palette_ocean(normalized);
                painter.point_colored(px as i32, py as i32, color);
            }
        }
    }
}

// =============================================================================
// Spiral Galaxy - Logarithmic spirals with rotating star field
// =============================================================================

#[derive(Debug, Clone)]
struct SpiralStar {
    angle: f64, // Position along spiral
    arm: usize, // Which spiral arm
    radial_offset: f64,
    brightness: f64,
    hue_offset: f64,
}

#[derive(Debug, Clone)]
struct SpiralState {
    stars: Vec<SpiralStar>,
    rotation: f64,
    num_arms: usize,
    spiral_tightness: f64,
}

impl Default for SpiralState {
    fn default() -> Self {
        let num_arms = 4;
        let mut stars = Vec::with_capacity(3000);

        for _ in 0..3000 {
            stars.push(SpiralStar {
                angle: rand_simple() * TAU * 3.0, // Multiple rotations
                arm: (rand_simple() * num_arms as f64) as usize,
                radial_offset: (rand_simple() - 0.5) * 0.15,
                brightness: 0.3 + rand_simple() * 0.7,
                hue_offset: rand_simple() * 0.1,
            });
        }

        Self {
            stars,
            rotation: 0.0,
            num_arms,
            spiral_tightness: 0.3,
        }
    }
}

impl SpiralState {
    fn update(&mut self) {
        self.rotation += 0.008;
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16, quality: FxQuality) {
        if width == 0 || height == 0 {
            return;
        }

        let step = fx_stride_for_area(quality, width, height, 12_000);
        if step == 0 {
            return;
        }

        let w = width as f64;
        let h = height as f64;
        let cx = w / 2.0;
        let cy = h / 2.0;
        let scale = w.min(h) * 0.4;

        let max_stars = match quality {
            FxQuality::Full => 3000,
            FxQuality::Reduced => 2000,
            FxQuality::Minimal => 1200,
            FxQuality::Off => 0,
        };
        for (idx, star) in self.stars.iter().take(max_stars).enumerate() {
            if idx % step != 0 {
                continue;
            }
            // Logarithmic spiral: r = a * e^(b*theta)
            let arm_angle = (star.arm as f64 / self.num_arms as f64) * TAU;
            let theta = star.angle + arm_angle + self.rotation;
            // Clamp exponent to prevent infinity/overflow which can cause render artifacts or hangs
            let exponent = (self.spiral_tightness * star.angle).min(50.0);
            let r = 0.05 * exponent.exp() + star.radial_offset;

            // Clamp radius
            if r > 1.0 {
                continue;
            }

            let sx = cx + r * scale * theta.cos();
            let sy = cy + r * scale * theta.sin();

            let px = sx as i32;
            let py = sy as i32;

            if px >= 0 && px < width as i32 && py >= 0 && py < height as i32 {
                // Color based on radius and arm
                let hue = (r + star.hue_offset + self.rotation * 0.1) % 1.0;
                let brightness = star.brightness * (1.0 - r * 0.5);
                let (red, g, b) = hsv_to_rgb(hue * 360.0 * 0.3 + 200.0, 0.6, brightness);
                painter.point_colored(px, py, PackedRgba::rgb(red, g, b));
            }
        }

        // Draw bright galactic core
        for dy in -3..=3 {
            for dx in -3..=3 {
                let dist = ((dx * dx + dy * dy) as f64).sqrt();
                if dist < 3.0 {
                    let brightness = (1.0 - dist / 3.0) * 255.0;
                    let b = brightness as u8;
                    let px = (cx as i32 + dx).clamp(0, width as i32 - 1);
                    let py = (cy as i32 + dy).clamp(0, height as i32 - 1);
                    painter.point_colored(px, py, PackedRgba::rgb(255, b.saturating_add(100), b));
                }
            }
        }
    }
}

// =============================================================================
// Spin Lattice - Landau-Lifshitz spin dynamics on a 2D lattice
// =============================================================================

#[derive(Debug, Clone)]
struct SpinLatticeState {
    // Spin vectors stored as (theta, phi) spherical coordinates
    theta: Vec<f64>, // Polar angle
    phi: Vec<f64>,   // Azimuthal angle
    theta_next: Vec<f64>,
    phi_next: Vec<f64>,
    width: usize,
    height: usize,
    initialized: bool,
    // Physical parameters
    exchange_j: f64,   // Exchange coupling
    anisotropy_k: f64, // Uniaxial anisotropy
    damping: f64,      // Gilbert damping
    temperature: f64,  // Thermal noise
    time: f64,
}

impl Default for SpinLatticeState {
    fn default() -> Self {
        Self {
            theta: Vec::new(),
            phi: Vec::new(),
            theta_next: Vec::new(),
            phi_next: Vec::new(),
            width: 0,
            height: 0,
            initialized: false,
            exchange_j: 1.0,
            anisotropy_k: 0.3,
            damping: 0.1,
            temperature: 0.05,
            time: 0.0,
        }
    }
}

impl SpinLatticeState {
    fn init(&mut self, width: usize, height: usize) {
        if self.initialized && self.width == width && self.height == height {
            return;
        }
        self.width = width;
        self.height = height;
        let size = width * height;

        // Initialize with slightly perturbed ferromagnetic state + domain walls
        self.theta = vec![0.0; size];
        self.phi = vec![0.0; size];
        self.theta_next = vec![0.0; size];
        self.phi_next = vec![0.0; size];

        for y in 0..height {
            for x in 0..width {
                let idx = y * width + x;
                // Create initial domain structure
                let domain = ((x / 10) + (y / 10)) % 2;
                self.theta[idx] = if domain == 0 { 0.2 } else { TAU / 2.0 - 0.2 };
                self.phi[idx] = rand_simple() * TAU;
            }
        }
        self.initialized = true;
    }

    fn update(&mut self) {
        if !self.initialized || self.width < 3 || self.height < 3 {
            return;
        }

        self.time += 0.05;
        let w = self.width;
        let h = self.height;
        let dt = 0.1;

        let size = w * h;
        if self.theta_next.len() != size {
            self.theta_next = vec![0.0; size];
            self.phi_next = vec![0.0; size];
        }
        self.theta_next.copy_from_slice(&self.theta);
        self.phi_next.copy_from_slice(&self.phi);
        {
            let (theta, phi) = (&self.theta, &self.phi);
            let (new_theta, new_phi) = (&mut self.theta_next, &mut self.phi_next);

            // Landau-Lifshitz-Gilbert dynamics
            for y in 1..h - 1 {
                for x in 1..w - 1 {
                    let idx = y * w + x;

                    // Current spin in Cartesian
                    let theta_val = theta[idx];
                    let phi_val = phi[idx];
                    let sx = theta_val.sin() * phi_val.cos();
                    let sy = theta_val.sin() * phi_val.sin();
                    let sz = theta_val.cos();

                    // Effective field from exchange (sum of neighbor spins)
                    let mut hx = 0.0;
                    let mut hy = 0.0;
                    let mut hz = 0.0;

                    for &(dx, dy) in &[(1i32, 0i32), (-1, 0), (0, 1), (0, -1)] {
                        let nx = (x as i32 + dx) as usize;
                        let ny = (y as i32 + dy) as usize;
                        let nidx = ny * w + nx;
                        let nt = theta[nidx];
                        let np = phi[nidx];
                        hx += self.exchange_j * nt.sin() * np.cos();
                        hy += self.exchange_j * nt.sin() * np.sin();
                        hz += self.exchange_j * nt.cos();
                    }

                    // Anisotropy field (easy axis along z)
                    hz += self.anisotropy_k * sz;

                    // Thermal noise
                    hx += (rand_simple() - 0.5) * self.temperature;
                    hy += (rand_simple() - 0.5) * self.temperature;
                    hz += (rand_simple() - 0.5) * self.temperature;

                    // Torque: -S x H
                    let tx = sy * hz - sz * hy;
                    let ty = sz * hx - sx * hz;
                    let tz = sx * hy - sy * hx;

                    // Damping torque: -alpha * S x (S x H)
                    let dtx = self.damping * (sy * tz - sz * ty);
                    let dty = self.damping * (sz * tx - sx * tz);
                    let dtz = self.damping * (sx * ty - sy * tx);

                    // Update spin
                    let new_sx = sx + dt * (tx + dtx);
                    let new_sy = sy + dt * (ty + dty);
                    let new_sz = sz + dt * (tz + dtz);

                    // Normalize and convert back to spherical
                    let norm = (new_sx * new_sx + new_sy * new_sy + new_sz * new_sz).sqrt();
                    if norm > 0.001 {
                        let nsx = new_sx / norm;
                        let nsy = new_sy / norm;
                        let nsz = new_sz / norm;

                        new_theta[idx] = nsz.clamp(-1.0, 1.0).acos();
                        new_phi[idx] = nsy.atan2(nsx);
                    }
                }
            }
        }

        std::mem::swap(&mut self.theta, &mut self.theta_next);
        std::mem::swap(&mut self.phi, &mut self.phi_next);
    }

    fn render(&self, painter: &mut Painter, width: u16, height: u16, quality: FxQuality) {
        if !self.initialized || self.width == 0 || self.height == 0 {
            return;
        }
        if width == 0 || height == 0 {
            return;
        }

        let stride = fx_stride(quality);
        if stride == 0 {
            return;
        }

        let scale_x = self.width as f64 / width as f64;
        let scale_y = self.height as f64 / height as f64;

        for py in (0..height as usize).step_by(stride) {
            for px in (0..width as usize).step_by(stride) {
                let gx = ((px as f64 * scale_x) as usize).min(self.width - 1);
                let gy = ((py as f64 * scale_y) as usize).min(self.height - 1);
                let idx = gy * self.width + gx;

                let theta = self.theta[idx];
                let phi = self.phi[idx];

                // Color based on spin direction
                // z-component (theta) maps to brightness
                // xy-plane angle (phi) maps to hue
                let sz = theta.cos();
                let brightness = (sz + 1.0) / 2.0; // Map [-1,1] to [0,1]
                let hue = (phi / TAU + 0.5) % 1.0;

                let (r, g, b) = hsv_to_rgb(hue * 360.0, 0.9, brightness);
                painter.point_colored(px as i32, py as i32, PackedRgba::rgb(r, g, b));
            }
        }
    }
}

// =============================================================================
// Doom E1M1 - First-person BSP raycaster
// =============================================================================

const DOOM_TAP_TURN_STEP: f32 = 0.095;
const DOOM_TAP_PITCH_STEP: f32 = 0.065;
const DOOM_HELD_TURN_RATE: f32 = 0.055;
const DOOM_HELD_PITCH_RATE: f32 = 0.038;

/// Scale internal FPS framebuffer resolution smoothly by quality tier while
/// preserving viewport aspect ratio proportionally (no ultrawide horizontal stretch)
/// and always blitting at `stride = 1` so HalfBlock/Block/Braille render solidly.
fn fps_scaled_resolution(quality: FxQuality, width: u16, height: u16) -> Option<(u32, u32)> {
    let (scale, max_w, max_h) = match quality {
        FxQuality::Full => (1.0f32, 320.0f32, 200.0f32),
        FxQuality::Reduced => (0.75f32, 240.0f32, 150.0f32),
        FxQuality::Minimal => (0.50f32, 160.0f32, 100.0f32),
        FxQuality::Off => return None,
    };
    let mut w = (f32::from(width) * scale).max(32.0);
    let mut h = (f32::from(height) * scale).max(20.0);
    // Clamp proportionally if either axis exceeds the quality budget so ultrawide
    // terminals never distort aspect ratio.
    let shrink = (max_w / w).min(max_h / h).min(1.0);
    w = (w * shrink).round().max(32.0);
    h = (h * shrink).round().max(20.0);
    Some((w as u32, h as u32))
}

fn fps_pixel_aspect(mode: Mode) -> f32 {
    match mode {
        Mode::Block => 0.5,
        Mode::HalfBlock | Mode::Braille => 1.0,
    }
}

/// Doom E1M1 state wrapping the full BSP-based Doom engine.
#[derive(Debug)]
struct DoomE1M1State {
    engine: ftui_extras::doom::DoomEngine,
}

impl Default for DoomE1M1State {
    fn default() -> Self {
        let mut engine = ftui_extras::doom::DoomEngine::new();
        engine.load_e1m1_map();
        Self { engine }
    }
}

impl Clone for DoomE1M1State {
    fn clone(&self) -> Self {
        // DoomEngine is not Clone-able due to renderer state, so create fresh
        Self::default()
    }
}

impl DoomE1M1State {
    fn look(&mut self, yaw: f32, pitch: f32) {
        self.engine.engage_player_control();
        self.engine.look(yaw, pitch);
    }

    fn jump(&mut self) {
        self.engine.engage_player_control();
        self.engine.jump();
    }

    fn fire(&mut self) {
        self.engine.engage_player_control();
        self.engine.fire();
    }

    fn set_wish_move(&mut self, forward: f32, strafe: f32) {
        if forward.abs() > 0.01 || strafe.abs() > 0.01 {
            self.engine.engage_player_control();
        }
        self.engine.set_wish_move(forward, strafe);
    }

    fn toggle_minimap(&mut self) {
        self.engine.show_minimap = !self.engine.show_minimap;
    }

    fn toggle_noclip(&mut self) {
        self.engine.engage_player_control();
        self.engine.toggle_noclip();
    }

    fn toggle_run(&mut self) {
        self.engine.engage_player_control();
        self.engine.toggle_run();
    }

    fn set_weapon(&mut self, weapon: u8) {
        self.engine.engage_player_control();
        self.engine.set_weapon(weapon);
    }

    fn cycle_weapon(&mut self) {
        self.engine.engage_player_control();
        let next = (self.engine.weapon + 1) % 3;
        self.engine.set_weapon(next);
    }

    fn reset(&mut self) {
        self.engine.reset();
    }

    fn set_attract_mode(&mut self, enabled: bool) {
        self.engine.set_attract_mode(enabled);
    }

    fn update_dt(&mut self, dt_secs: f64) {
        self.engine.update(dt_secs);
    }

    fn hud_summary(&self, mode: Mode, width: u16) -> String {
        let mode_label = match mode {
            Mode::HalfBlock => "HalfBlock",
            Mode::Block => "Quadrant",
            Mode::Braille => "Braille",
        };
        let demo_tag = if self.engine.is_attract_mode() {
            " DEMO │"
        } else {
            ""
        };
        let flags = match (self.engine.player.noclip, self.engine.player.running) {
            (true, true) => " NOCLIP RUN",
            (true, false) => " NOCLIP",
            (false, true) => " RUN",
            (false, false) => "",
        };
        if width < 96 {
            let short_mode = match mode {
                Mode::HalfBlock => "Half",
                Mode::Block => "Quad",
                Mode::Braille => "Brl",
            };
            return format!(
                " DOOM │{demo_tag} HP{:>3} A{:>3} │ {}({}) │ K{}/{} │ {} │ [1-3]Gun [F]Fire [M]Map [B]",
                self.engine.player.health,
                self.engine.player.armor,
                self.engine.weapon_name(),
                self.engine.ammo,
                self.engine.kills,
                self.engine.total_enemies,
                short_mode,
            );
        }
        format!(
            " DOOM E1M1 │{demo_tag} HP {:>3} │ ARM {:>3} │ {} ({:02}) │ KILLS {}/{} │ {} │{flags} [1-3]Gun [F]Fire [M]Map [B]Mode [R]Rst",
            self.engine.player.health,
            self.engine.player.armor,
            self.engine.weapon_name(),
            self.engine.ammo,
            self.engine.kills,
            self.engine.total_enemies,
            mode_label,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        painter: &mut Painter,
        width: u16,
        height: u16,
        quality: FxQuality,
        mode: Mode,
        _time: f64,
        _frame: u64,
    ) {
        let Some((rw, rh)) = fps_scaled_resolution(quality, width, height) else {
            return;
        };
        self.engine.set_resolution(rw, rh);
        self.engine.set_pixel_aspect(fps_pixel_aspect(mode));
        self.engine.render(painter, width, height, 1);
    }
}

// =============================================================================
// Quake E1M1 - Real Quake-ported 3D engine wrapper
// =============================================================================

const QUAKE_TAP_TURN_STEP: f32 = 0.095;
const QUAKE_TAP_PITCH_STEP: f32 = 0.065;
const QUAKE_HELD_TURN_RATE: f32 = 0.055;
const QUAKE_HELD_PITCH_RATE: f32 = 0.038;

/// Quake E1M1 state wrapping the full face-based Quake engine.
#[derive(Debug, Default)]
struct QuakeE1M1State {
    engine: ftui_extras::quake::QuakeEngine,
}

impl Clone for QuakeE1M1State {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl QuakeE1M1State {
    fn look(&mut self, yaw: f32, pitch: f32) {
        self.engine.engage_player_control();
        self.engine.look(yaw, pitch);
    }

    fn jump(&mut self) {
        self.engine.engage_player_control();
        self.engine.jump();
    }

    fn fire(&mut self) {
        self.engine.engage_player_control();
        self.engine.fire();
    }

    #[cfg(test)]
    fn move_forward(&mut self, amount: f32) {
        self.engine.move_forward(amount);
    }

    fn set_wish_move(&mut self, forward: f32, strafe: f32) {
        if forward.abs() > 0.01 || strafe.abs() > 0.01 {
            self.engine.engage_player_control();
        }
        self.engine.set_wish_move(forward, strafe);
    }

    fn toggle_minimap(&mut self) {
        self.engine.show_minimap = !self.engine.show_minimap;
    }

    fn toggle_noclip(&mut self) {
        self.engine.engage_player_control();
        self.engine.toggle_noclip();
    }

    fn toggle_run(&mut self) {
        self.engine.engage_player_control();
        self.engine.toggle_run();
    }

    fn set_weapon(&mut self, weapon: u8) {
        self.engine.engage_player_control();
        self.engine.set_weapon(weapon);
    }

    fn cycle_weapon(&mut self) {
        self.engine.engage_player_control();
        let next = (self.engine.weapon + 1) % 3;
        self.engine.set_weapon(next);
    }

    fn reset(&mut self) {
        self.engine.reset();
    }

    fn set_attract_mode(&mut self, enabled: bool) {
        self.engine.set_attract_mode(enabled);
    }

    #[cfg(test)]
    fn update(&mut self) {
        self.engine.update(1.0 / 60.0);
    }

    fn update_dt(&mut self, dt_secs: f64) {
        self.engine.update(dt_secs);
    }

    fn hud_summary(&self, mode: Mode, width: u16) -> String {
        let mode_label = match mode {
            Mode::HalfBlock => "HalfBlock",
            Mode::Block => "Quadrant",
            Mode::Braille => "Braille",
        };
        let demo_tag = if self.engine.is_attract_mode() {
            " DEMO │"
        } else {
            ""
        };
        let flags = match (self.engine.player.noclip, self.engine.player.running) {
            (true, true) => " NOCLIP RUN",
            (true, false) => " NOCLIP",
            (false, true) => " RUN",
            (false, false) => "",
        };
        if width < 96 {
            let short_mode = match mode {
                Mode::HalfBlock => "Half",
                Mode::Block => "Quad",
                Mode::Braille => "Brl",
            };
            return format!(
                " QUAKE │{demo_tag} HP{:>3} A{:>3} │ {}({}) │ K{}/{} │ {} │ [1-3]Gun [F]Fire [M]Map [B]",
                self.engine.player.health,
                self.engine.player.armor,
                self.engine.weapon_name(),
                self.engine.ammo,
                self.engine.kills,
                self.engine.total_enemies,
                short_mode,
            );
        }
        format!(
            " QUAKE E1M1 │{demo_tag} HP {:>3} │ ARM {:>3} │ {} ({:02}) │ KILLS {}/{} │ {} │{flags} [1-3]Gun [F]Fire [M]Map [B]Mode [R]Rst",
            self.engine.player.health,
            self.engine.player.armor,
            self.engine.weapon_name(),
            self.engine.ammo,
            self.engine.kills,
            self.engine.total_enemies,
            mode_label,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn render(
        &mut self,
        painter: &mut Painter,
        width: u16,
        height: u16,
        quality: FxQuality,
        mode: Mode,
        _time: f64,
        _frame: u64,
    ) {
        let Some((rw, rh)) = fps_scaled_resolution(quality, width, height) else {
            return;
        };
        self.engine.set_resolution(rw, rh);
        self.engine.set_pixel_aspect(fps_pixel_aspect(mode));
        self.engine.render(painter, width, height, 1);
    }
}

// =============================================================================
// Three.js Model Viewer - terminal 3D mesh renderer
// =============================================================================

#[derive(Debug, Clone)]
struct ThreeJsModelMesh {
    name: String,
    vertices: Vec<[f32; 3]>,
    indices: Vec<[u32; 3]>,
    edges: Vec<(u32, u32)>,
    center: [f32; 3],
    inv_radius: f32,
}

impl ThreeJsModelMesh {
    fn fallback_cube() -> Self {
        let vertices = vec![
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, 1.0, -1.0],
            [-1.0, 1.0, -1.0],
            [-1.0, -1.0, 1.0],
            [1.0, -1.0, 1.0],
            [1.0, 1.0, 1.0],
            [-1.0, 1.0, 1.0],
        ];
        let indices = vec![
            [0, 1, 2],
            [0, 2, 3],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [2, 3, 7],
            [2, 7, 6],
            [1, 2, 6],
            [1, 6, 5],
            [0, 3, 7],
            [0, 7, 4],
        ];
        Self::finalize("Built-in Cube".to_string(), vertices, indices).expect("valid cube mesh")
    }

    fn from_json(raw: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(raw).ok()?;
        Self::from_value(&value)
    }

    fn from_value(value: &Value) -> Option<Self> {
        let mut roots = Vec::with_capacity(4);
        roots.push(value);
        if let Some(data) = value.get("data") {
            roots.push(data);
        }
        if let Some(geometries) = value.get("geometries").and_then(Value::as_array)
            && let Some(first) = geometries.first()
        {
            roots.push(first);
            if let Some(data) = first.get("data") {
                roots.push(data);
            }
        }

        let mut position_stream = None;
        for root in &roots {
            if let Some(stream) = extract_position_stream(root) {
                position_stream = Some(stream);
                break;
            }
        }
        let (positions, item_size) = position_stream?;
        if item_size < 3 {
            return None;
        }

        let mut vertices = Vec::with_capacity(positions.len() / item_size.max(1));
        for chunk in positions.chunks(item_size) {
            if chunk.len() >= 3 {
                vertices.push([chunk[0], chunk[1], chunk[2]]);
            }
        }
        if vertices.len() < 3 {
            return None;
        }

        let mut indices_flat = None;
        for root in &roots {
            if let Some(stream) = extract_index_stream(root) {
                indices_flat = Some(stream);
                break;
            }
        }

        let mut indices = Vec::new();
        if let Some(flat) = indices_flat {
            for tri in flat.chunks(3) {
                if tri.len() == 3 {
                    indices.push([tri[0], tri[1], tri[2]]);
                }
            }
        }
        if indices.is_empty() {
            for i in (0..vertices.len()).step_by(3) {
                if i + 2 < vertices.len() {
                    indices.push([i as u32, (i + 1) as u32, (i + 2) as u32]);
                }
            }
        }

        let name = value
            .get("name")
            .and_then(Value::as_str)
            .or_else(|| {
                value
                    .get("metadata")
                    .and_then(|meta| meta.get("generator"))
                    .and_then(Value::as_str)
            })
            .unwrap_or("Three.js Mesh")
            .to_string();

        Self::finalize(name, vertices, indices)
    }

    fn finalize(name: String, vertices: Vec<[f32; 3]>, indices: Vec<[u32; 3]>) -> Option<Self> {
        if vertices.len() < 3 || indices.is_empty() {
            return None;
        }

        let max_index = vertices.len() as u32;
        let mut filtered = Vec::with_capacity(indices.len());
        for [a, b, c] in indices {
            if a < max_index && b < max_index && c < max_index && a != b && b != c && a != c {
                filtered.push([a, b, c]);
            }
        }
        if filtered.is_empty() {
            return None;
        }

        let mut min = [f32::INFINITY; 3];
        let mut max = [f32::NEG_INFINITY; 3];
        for v in &vertices {
            min[0] = min[0].min(v[0]);
            min[1] = min[1].min(v[1]);
            min[2] = min[2].min(v[2]);
            max[0] = max[0].max(v[0]);
            max[1] = max[1].max(v[1]);
            max[2] = max[2].max(v[2]);
        }

        let center = [
            (min[0] + max[0]) * 0.5,
            (min[1] + max[1]) * 0.5,
            (min[2] + max[2]) * 0.5,
        ];
        let mut radius = 0.0f32;
        for v in &vertices {
            let dx = v[0] - center[0];
            let dy = v[1] - center[1];
            let dz = v[2] - center[2];
            radius = radius.max((dx * dx + dy * dy + dz * dz).sqrt());
        }
        let inv_radius = if radius > 1.0e-6 { 1.0 / radius } else { 1.0 };

        let mut edge_set = HashSet::with_capacity(filtered.len() * 2);
        for [a, b, c] in &filtered {
            for (u, v) in [(*a, *b), (*b, *c), (*c, *a)] {
                let edge = if u < v { (u, v) } else { (v, u) };
                edge_set.insert(edge);
            }
        }
        let mut edges = edge_set.into_iter().collect::<Vec<_>>();
        edges.sort_unstable();

        Some(Self {
            name,
            vertices,
            indices: filtered,
            edges,
            center,
            inv_radius,
        })
    }
}

fn parse_f32_array(value: &Value) -> Option<Vec<f32>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        out.push(item.as_f64()? as f32);
    }
    Some(out)
}

fn parse_u32_array(value: &Value) -> Option<Vec<u32>> {
    let arr = value.as_array()?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let value = item.as_u64()?;
        if value > u32::MAX as u64 {
            return None;
        }
        out.push(value as u32);
    }
    Some(out)
}

fn parse_stream_with_item_size(value: &Value) -> Option<(Vec<f32>, usize)> {
    if let Some(array) = parse_f32_array(value) {
        return Some((array, 3));
    }
    let obj = value.as_object()?;
    let array = parse_f32_array(obj.get("array")?)?;
    let item_size = obj
        .get("itemSize")
        .and_then(Value::as_u64)
        .map_or(3, |v| v as usize);
    Some((array, item_size.max(1)))
}

fn parse_index_stream(value: &Value) -> Option<Vec<u32>> {
    if let Some(array) = parse_u32_array(value) {
        return Some(array);
    }
    let obj = value.as_object()?;
    parse_u32_array(obj.get("array")?)
}

fn value_at_path<'a>(root: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = root;
    for segment in path {
        current = current.get(*segment)?;
    }
    Some(current)
}

fn extract_position_stream(root: &Value) -> Option<(Vec<f32>, usize)> {
    root.get("positions")
        .and_then(parse_stream_with_item_size)
        .or_else(|| root.get("vertices").and_then(parse_stream_with_item_size))
        .or_else(|| {
            value_at_path(root, &["attributes", "position"]).and_then(parse_stream_with_item_size)
        })
        .or_else(|| {
            value_at_path(root, &["data", "attributes", "position"])
                .and_then(parse_stream_with_item_size)
        })
        .or_else(|| root.get("position").and_then(parse_stream_with_item_size))
}

fn extract_index_stream(root: &Value) -> Option<Vec<u32>> {
    root.get("indices")
        .and_then(parse_index_stream)
        .or_else(|| root.get("index").and_then(parse_index_stream))
        .or_else(|| value_at_path(root, &["data", "index"]).and_then(parse_index_stream))
}

fn load_threejs_model_from_env() -> Option<ThreeJsModelMesh> {
    for key in ["FTUI_DEMO_VFX_MODEL_JSON", "FTUI_VFX_MODEL_JSON"] {
        if let Ok(raw) = env::var(key)
            && let Some(model) = ThreeJsModelMesh::from_json(&raw)
        {
            return Some(model);
        }
    }

    for key in ["FTUI_DEMO_VFX_MODEL_PATH", "FTUI_VFX_MODEL_PATH"] {
        if let Ok(path) = env::var(key)
            && let Ok(raw) = fs::read_to_string(path)
            && let Some(model) = ThreeJsModelMesh::from_json(&raw)
        {
            return Some(model);
        }
    }

    None
}

#[derive(Debug, Clone, Copy)]
struct ThreeJsProjectedVertex {
    sx: f32,
    sy: f32,
    z: f32,
    wx: f32,
    wy: f32,
    wz: f32,
}

#[derive(Debug, Clone)]
struct ThreeJsModelState {
    mesh: ThreeJsModelMesh,
    rot_x: f32,
    rot_y: f32,
    rot_z: f32,
    depth_buffer: Vec<f32>,
}

impl Default for ThreeJsModelState {
    fn default() -> Self {
        let mesh = load_threejs_model_from_env().unwrap_or_else(ThreeJsModelMesh::fallback_cube);
        Self {
            mesh,
            rot_x: 0.35,
            rot_y: 0.0,
            rot_z: 0.12,
            depth_buffer: Vec::new(),
        }
    }
}

impl ThreeJsModelState {
    fn update(&mut self) {
        self.rot_y += 0.028;
        self.rot_x += 0.004;
        self.rot_z += 0.002;
    }

    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::cast_sign_loss)]
    #[allow(clippy::cast_precision_loss)]
    #[allow(clippy::too_many_lines)]
    fn render(
        &mut self,
        painter: &mut Painter,
        width: u16,
        height: u16,
        quality: FxQuality,
        time: f64,
    ) {
        if matches!(quality, FxQuality::Off) || width < 4 || height < 4 {
            return;
        }
        let len = width as usize * height as usize;
        if self.depth_buffer.len() < len {
            self.depth_buffer.resize(len, f32::INFINITY);
        } else {
            self.depth_buffer[..len].fill(f32::INFINITY);
        }

        let (sin_x, cos_x) = self.rot_x.sin_cos();
        let (sin_y, cos_y) = self.rot_y.sin_cos();
        let (sin_z, cos_z) = self.rot_z.sin_cos();

        let mut projected = Vec::with_capacity(self.mesh.vertices.len());
        let half_w = width as f32 * 0.5;
        let half_h = height as f32 * 0.5;

        for v in &self.mesh.vertices {
            let nx = (v[0] - self.mesh.center[0]) * self.mesh.inv_radius;
            let ny = (v[1] - self.mesh.center[1]) * self.mesh.inv_radius;
            let nz = (v[2] - self.mesh.center[2]) * self.mesh.inv_radius;

            let x1 = nx * cos_y + nz * sin_y;
            let z1 = -nx * sin_y + nz * cos_y;
            let y2 = ny * cos_x - z1 * sin_x;
            let z2 = ny * sin_x + z1 * cos_x;
            let x3 = x1 * cos_z - y2 * sin_z;
            let y3 = x1 * sin_z + y2 * cos_z;

            let z = z2 + 3.2;
            let inv_z = 1.0 / z.max(0.2);
            let sx = half_w + x3 * inv_z * half_w * 1.25;
            let sy = half_h + y3 * inv_z * half_h * 1.1;

            projected.push(ThreeJsProjectedVertex {
                sx,
                sy,
                z,
                wx: x3,
                wy: y3,
                wz: z2,
            });
        }

        let max_triangles = match quality {
            FxQuality::Full => 1800usize,
            FxQuality::Reduced => 1100usize,
            FxQuality::Minimal => 520usize,
            FxQuality::Off => 0usize,
        };
        let base_tri_step = match quality {
            FxQuality::Full => 1usize,
            FxQuality::Reduced => 2usize,
            FxQuality::Minimal => 4usize,
            FxQuality::Off => return,
        };
        let tri_count = self.mesh.indices.len().max(1);
        let adaptive_step = tri_count.div_ceil(max_triangles.max(1));
        let tri_step = base_tri_step.max(adaptive_step.max(1));

        let light = {
            let lx = 0.35f32;
            let ly = -0.45f32;
            let lz = -1.0f32;
            let norm = (lx * lx + ly * ly + lz * lz).sqrt();
            [lx / norm, ly / norm, lz / norm]
        };

        for (tri_idx, tri) in self.mesh.indices.iter().enumerate().step_by(tri_step) {
            let [ia, ib, ic] = *tri;
            let a = projected[ia as usize];
            let b = projected[ib as usize];
            let c = projected[ic as usize];
            if a.z <= 0.2 || b.z <= 0.2 || c.z <= 0.2 {
                continue;
            }

            // Back-face culling in projected space (clockwise winding only).
            let cross = (b.sx - a.sx) * (c.sy - a.sy) - (b.sy - a.sy) * (c.sx - a.sx);
            if cross >= 0.0 {
                continue;
            }

            let ux = b.wx - a.wx;
            let uy = b.wy - a.wy;
            let uz = b.wz - a.wz;
            let vx = c.wx - a.wx;
            let vy = c.wy - a.wy;
            let vz = c.wz - a.wz;
            let nx = uy * vz - uz * vy;
            let ny = uz * vx - ux * vz;
            let nz = ux * vy - uy * vx;
            let norm = (nx * nx + ny * ny + nz * nz).sqrt();
            if norm <= 1.0e-5 {
                continue;
            }
            let lambert =
                ((nx / norm) * light[0] + (ny / norm) * light[1] + (nz / norm) * light[2]).abs();
            let shade = (0.22 + 0.78 * lambert).clamp(0.0, 1.0);
            let depth = ((a.z + b.z + c.z) / 3.0).clamp(0.2, 8.0);
            let depth_fade = (1.15 - depth / 8.0).clamp(0.25, 1.0);

            let hue = ((tri_idx as f64 / tri_count as f64) + time * 0.08) % 1.0;
            let (r, g, bcol) = hsv_to_rgb(hue * 360.0, 0.6, (shade * depth_fade) as f64);
            let face_color = PackedRgba::rgb(r, g, bcol);
            Self::rasterize_triangle(
                painter,
                &mut self.depth_buffer[..len],
                width as usize,
                height as usize,
                (a.sx, a.sy, a.z),
                (b.sx, b.sy, b.z),
                (c.sx, c.sy, c.z),
                face_color,
            );
        }

        let max_edges = match quality {
            FxQuality::Full => 2600usize,
            FxQuality::Reduced => 1500usize,
            FxQuality::Minimal => 700usize,
            FxQuality::Off => 0usize,
        };
        let base_edge_step = match quality {
            FxQuality::Full => 1usize,
            FxQuality::Reduced => 2usize,
            FxQuality::Minimal => 4usize,
            FxQuality::Off => return,
        };
        let edge_count = self.mesh.edges.len().max(1);
        let adaptive_edge_step = edge_count.div_ceil(max_edges.max(1));
        let edge_step = base_edge_step.max(adaptive_edge_step.max(1));

        for (edge_idx, (ia, ib)) in self.mesh.edges.iter().enumerate().step_by(edge_step) {
            let a = projected[*ia as usize];
            let b = projected[*ib as usize];
            if a.z <= 0.2 || b.z <= 0.2 {
                continue;
            }
            let avg_depth = ((a.z + b.z) * 0.5).clamp(0.2, 8.0);
            let depth_fade = (1.25 - avg_depth / 8.0).clamp(0.3, 1.0);
            let hue = ((edge_idx as f64 / edge_count as f64) + time * 0.08 + 0.07) % 1.0;
            let (r, g, bcol) = hsv_to_rgb(hue * 360.0, 0.35, (0.55 * depth_fade) as f64);
            painter.line_colored(
                a.sx as i32,
                a.sy as i32,
                b.sx as i32,
                b.sy as i32,
                Some(PackedRgba::rgb(r, g, bcol)),
            );
        }
    }

    #[allow(clippy::cast_precision_loss)]
    #[allow(clippy::cast_possible_truncation)]
    #[allow(clippy::too_many_arguments)]
    fn rasterize_triangle(
        painter: &mut Painter,
        depth_buffer: &mut [f32],
        width: usize,
        height: usize,
        a: (f32, f32, f32),
        b: (f32, f32, f32),
        c: (f32, f32, f32),
        color: PackedRgba,
    ) {
        let min_x = a.0.min(b.0).min(c.0).floor().max(0.0) as i32;
        let max_x = a.0.max(b.0).max(c.0).ceil().min((width - 1) as f32) as i32;
        let min_y = a.1.min(b.1).min(c.1).floor().max(0.0) as i32;
        let max_y = a.1.max(b.1).max(c.1).ceil().min((height - 1) as f32) as i32;

        if min_x > max_x || min_y > max_y {
            return;
        }

        let area = (b.0 - a.0) * (c.1 - a.1) - (b.1 - a.1) * (c.0 - a.0);
        if area.abs() <= 1.0e-5 {
            return;
        }

        for yi in min_y..=max_y {
            let y = yi as f32 + 0.5;
            for xi in min_x..=max_x {
                let x = xi as f32 + 0.5;

                let w0 = (b.0 - x) * (c.1 - y) - (b.1 - y) * (c.0 - x);
                let w1 = (c.0 - x) * (a.1 - y) - (c.1 - y) * (a.0 - x);
                let w2 = (a.0 - x) * (b.1 - y) - (a.1 - y) * (b.0 - x);
                let inside = if area > 0.0 {
                    w0 >= 0.0 && w1 >= 0.0 && w2 >= 0.0
                } else {
                    w0 <= 0.0 && w1 <= 0.0 && w2 <= 0.0
                };
                if !inside {
                    continue;
                }

                let alpha = w0 / area;
                let beta = w1 / area;
                let gamma = w2 / area;
                let z = alpha * a.2 + beta * b.2 + gamma * c.2;

                let x_u = xi as usize;
                let y_u = yi as usize;
                let idx = y_u * width + x_u;
                if z < depth_buffer[idx] {
                    depth_buffer[idx] = z;
                    painter.point_colored_in_bounds(x_u, y_u, color);
                }
            }
        }
    }
}

// =============================================================================
// Helper functions
// =============================================================================

const RAND_SEED: u64 = 12345;
static RAND_STATE: AtomicU64 = AtomicU64::new(RAND_SEED);

fn reset_rand_state(seed: u64) {
    RAND_STATE.store(seed, Ordering::Relaxed);
}

fn effect_seed(effect: EffectType) -> u64 {
    let mut hash = 0xcbf29ce484222325u64 ^ RAND_SEED;
    for byte in effect.key().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn rand_simple() -> f64 {
    let old = RAND_STATE
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |s| {
            Some(s.wrapping_mul(6364136223846793005).wrapping_add(1))
        })
        .unwrap();
    let new = old.wrapping_mul(6364136223846793005).wrapping_add(1);
    (new >> 33) as f64 / (1u64 << 31) as f64
}

fn fx_stride(quality: FxQuality) -> usize {
    match quality {
        FxQuality::Full => 1,
        FxQuality::Reduced => 2,
        FxQuality::Minimal => 3,
        FxQuality::Off => 0,
    }
}

fn fx_stride_for_area(quality: FxQuality, width: u16, height: u16, max_samples: usize) -> usize {
    let mut stride = fx_stride(quality);
    if stride == 0 {
        return 0;
    }
    if width == 0 || height == 0 || max_samples == 0 {
        return stride;
    }

    let area = width as usize * height as usize;
    if area <= max_samples {
        return stride;
    }

    let desired = ((area as f64 / max_samples as f64).sqrt().ceil() as usize).max(1);
    stride = stride.max(desired);
    stride
}

// =============================================================================
// Screen implementation
// =============================================================================

impl Default for VisualEffectsScreen {
    fn default() -> Self {
        let plasma_palette = PlasmaPalette::Sunset;
        let effect = initial_effect_from_env().unwrap_or(EffectType::Metaballs);
        reset_rand_state(effect_seed(effect));

        Self {
            effect,
            frame: 0,
            time: 0.0,
            metaballs_adapter: OnceCell::new(),
            shape3d: Shape3DState::default(),
            plasma_adapter: OnceCell::new(),
            plasma_palette,
            particles: ParticleState::default(),
            matrix: MatrixState::default(),
            tunnel: TunnelState::default(),
            fire: FireState::default(),
            reaction_diffusion: ReactionDiffusionState::default(),
            attractor: AttractorState::default(),
            mandelbrot: MandelbrotState::default(),
            lissajous: LissajousState::default(),
            flow_field: FlowFieldState::default(),
            julia: JuliaState::default(),
            wave_interference: WaveInterferenceState::default(),
            spiral: SpiralState::default(),
            spin_lattice: SpinLatticeState::default(),
            three_model: RefCell::new(None),
            doom_e1m1: RefCell::new(None),
            quake_e1m1: RefCell::new(None),
            // FPS tracking
            frame_times: VecDeque::with_capacity(60),
            last_frame: None,
            fps: 0.0,
            avg_frame_time_us: 0.0,
            min_frame_time_us: 0.0,
            max_frame_time_us: 0.0,
            // Transition overlay
            transition: TransitionState::new(),
            painter: RefCell::new(Painter::new(0, 0, Mode::Braille)),
            last_quality: Cell::new(FxQuality::Full),
            effect_panic: Cell::new(None),
            // Text effects demo (bd-2b82)
            demo_mode: DemoMode::Canvas,
            text_effects: OnceCell::new(),
            markdown_text: OnceCell::new(),
            markdown_panel_cache: RefCell::new(None),
            header_text_buf: RefCell::new(String::with_capacity(196)),
            fps_input: FpsInputState::default(),
            fps_active_mouse: None,
            fps_mouse_drag_dist: 0,
            fps_canvas_area: Cell::new(Rect::default()),
            fps_mouse_sensitivity: 0.032,
            fps_render_mode: Mode::HalfBlock,
            deterministic_mode: false,
            deterministic_tick_ms: 0,
        }
    }
}

fn initial_effect_from_env() -> Option<EffectType> {
    let raw = env::var("FTUI_DEMO_VFX_EFFECT")
        .or_else(|_| env::var("FTUI_VFX_EFFECT"))
        .ok()?;
    EffectType::from_name(&raw)
}

impl VisualEffectsScreen {
    fn text_effects(&self) -> &TextEffectsDemo {
        self.text_effects.get_or_init(TextEffectsDemo::default)
    }

    fn text_effects_mut(&mut self) -> &mut TextEffectsDemo {
        if self.text_effects.get().is_none() {
            let _ = self.text_effects.get_or_init(TextEffectsDemo::default);
        }
        self.text_effects
            .get_mut()
            .expect("text effects should be initialized")
    }

    fn set_text_effects_tab(&mut self, tab: TextEffectsTab) {
        let text_effects = self.text_effects_mut();
        text_effects.tab = tab;
        text_effects.effect_idx = 0;
    }

    fn markdown_panel(&self, width: u16) -> Ref<'_, Paragraph<'static>> {
        {
            let base = self
                .markdown_text
                .get_or_init(|| render_markdown(MARKDOWN_OVERLAY));

            let mut cache = self.markdown_panel_cache.borrow_mut();
            let needs_rebuild = match cache.as_ref() {
                Some(c) => c.width != width,
                None => true,
            };
            if needs_rebuild {
                // Paragraph wraps by allocating a Vec<Line> per render. Pre-wrapping moves that
                // work to the (rare) width-change path, reducing steady-state per-frame churn.
                let wrapped = wrap_text_cached(base, width, WrapMode::Word);
                *cache = Some(MarkdownPanelWrapped {
                    width,
                    paragraph: Paragraph::new(wrapped),
                });
            }
        }

        Ref::map(self.markdown_panel_cache.borrow(), |cache| {
            &cache
                .as_ref()
                .expect("markdown panel cache should be populated")
                .paragraph
        })
    }

    fn with_metaballs_adapter_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut MetaballsCanvasAdapter) -> R,
    {
        let adapter = self
            .metaballs_adapter
            .get_or_init(|| RefCell::new(MetaballsCanvasAdapter::new()));
        f(&mut adapter.borrow_mut())
    }

    fn with_plasma_adapter_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut PlasmaCanvasAdapter) -> R,
    {
        let palette = self.plasma_palette;
        let adapter = self
            .plasma_adapter
            .get_or_init(|| RefCell::new(PlasmaCanvasAdapter::new(palette)));
        f(&mut adapter.borrow_mut())
    }

    fn with_doom_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut DoomE1M1State) -> R,
    {
        let mut guard = self.doom_e1m1.borrow_mut();
        if guard.is_none() {
            let mut state = DoomE1M1State::default();
            if !self.deterministic_mode {
                state.set_attract_mode(true);
            }
            *guard = Some(state);
        }
        f(guard.as_mut().expect("doom state should be initialized"))
    }

    fn with_quake_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut QuakeE1M1State) -> R,
    {
        let mut guard = self.quake_e1m1.borrow_mut();
        if guard.is_none() {
            let mut state = QuakeE1M1State::default();
            if !self.deterministic_mode {
                state.set_attract_mode(true);
            }
            *guard = Some(state);
        }
        f(guard.as_mut().expect("quake state should be initialized"))
    }

    fn with_three_model_mut<F, R>(&self, f: F) -> R
    where
        F: FnOnce(&mut ThreeJsModelState) -> R,
    {
        let mut guard = self.three_model.borrow_mut();
        if guard.is_none() {
            *guard = Some(ThreeJsModelState::default());
        }
        f(guard
            .as_mut()
            .expect("three.js model state should be initialized"))
    }

    fn is_fps_effect(&self) -> bool {
        matches!(self.effect, EffectType::DoomE1M1 | EffectType::QuakeE1M1)
    }

    pub(crate) fn is_fps_active(&self) -> bool {
        matches!(self.demo_mode, DemoMode::Canvas) && self.is_fps_effect()
    }

    fn canvas_mode_for_effect(&self, _quality: FxQuality, _area_cells: usize) -> Mode {
        match self.effect {
            // FPS effects: user-toggleable between Braille (high density) and HalfBlock (colored pixels).
            EffectType::DoomE1M1 | EffectType::QuakeE1M1 => self.fps_render_mode,
            _ => Mode::Braille,
        }
    }

    /// Clear all held FPS movement/look/mouse inputs while preserving `seen_key_release`.
    pub fn clear_fps_held_inputs(&mut self) {
        let seen_release = self.fps_input.seen_key_release;
        self.fps_input = FpsInputState {
            seen_key_release: seen_release,
            ..FpsInputState::default()
        };
        self.fps_active_mouse = None;
        self.fps_mouse_drag_dist = 0;
        if let Some(doom) = self.doom_e1m1.borrow_mut().as_mut() {
            doom.set_wish_move(0.0, 0.0);
        }
        if let Some(quake) = self.quake_e1m1.borrow_mut().as_mut() {
            quake.set_wish_move(0.0, 0.0);
        }
    }

    /// Whether `(x, y)` sits inside the rendered Doom/Quake viewport (for touch drag-look).
    pub fn is_fps_drag_handle_hit(&self, x: u16, y: u16) -> bool {
        self.is_fps_active() && self.fps_canvas_area.get().contains(x, y)
    }

    /// Whether an FPS mouse-look drag is currently armed (must still receive `MouseUp`).
    pub fn is_fps_mouse_drag_active(&self) -> bool {
        self.is_fps_active() && self.fps_active_mouse.is_some()
    }

    /// Ensure the Guided Tour `"effects"`/`"textfx"` steps start in non-FPS Canvas mode
    /// even if the user previously switched this screen to Doom or Quake.
    pub(crate) fn ensure_non_fps_canvas_for_tour(&mut self) {
        if self.is_fps_effect() || !matches!(self.demo_mode, DemoMode::Canvas) {
            self.demo_mode = DemoMode::Canvas;
            self.switch_effect(EffectType::Metaballs);
        }
    }

    fn switch_effect(&mut self, effect: EffectType) {
        self.effect = effect;
        reset_rand_state(effect_seed(effect));
        self.clear_fps_held_inputs();
        self.start_transition();
    }

    pub(crate) fn set_effect_by_name(&mut self, name: &str) -> bool {
        let Some(effect) = EffectType::from_name(name) else {
            return false;
        };
        self.effect = effect;
        reset_rand_state(effect_seed(effect));
        self.clear_fps_held_inputs();
        true
    }

    pub(crate) fn effect_key(&self) -> &'static str {
        self.effect.key()
    }

    pub fn effect_count(&self) -> usize {
        EffectType::ALL.len()
    }

    pub(crate) fn enable_deterministic_mode(&mut self, tick_ms: u64) {
        let tick_ms = tick_ms.max(1);
        if self.deterministic_mode && self.deterministic_tick_ms == tick_ms {
            return;
        }
        self.deterministic_mode = true;
        self.deterministic_tick_ms = tick_ms;
        self.frame_times.clear();
        self.last_frame = None;
    }

    pub(crate) fn sim_time(&self) -> f64 {
        self.time
    }

    fn update_fps_input(&mut self, code: KeyCode, kind: KeyEventKind) {
        let is_down = matches!(kind, KeyEventKind::Press | KeyEventKind::Repeat);
        let is_repeat = matches!(kind, KeyEventKind::Repeat);
        if matches!(kind, KeyEventKind::Release) {
            self.fps_input.seen_key_release = true;
        }
        let non_kitty = !self.fps_input.seen_key_release;

        match code {
            KeyCode::Char('w' | 'W') | KeyCode::Up => {
                let hold = if is_repeat || self.fps_input.fwd_ttl > 0 {
                    FPS_CONTINUATION_HOLD_TICKS
                } else {
                    FPS_INITIAL_HOLD_TICKS
                };
                self.fps_input.forward = is_down;
                self.fps_input.fwd_ttl = if is_down { hold } else { 0 };
                if is_down && non_kitty {
                    self.fps_input.back = false;
                    self.fps_input.back_ttl = 0;
                }
            }
            KeyCode::Char('s' | 'S') | KeyCode::Down => {
                let hold = if is_repeat || self.fps_input.back_ttl > 0 {
                    FPS_CONTINUATION_HOLD_TICKS
                } else {
                    FPS_INITIAL_HOLD_TICKS
                };
                self.fps_input.back = is_down;
                self.fps_input.back_ttl = if is_down { hold } else { 0 };
                if is_down && non_kitty {
                    self.fps_input.forward = false;
                    self.fps_input.fwd_ttl = 0;
                }
            }
            KeyCode::Char('a' | 'A') => {
                let hold = if is_repeat || self.fps_input.left_ttl > 0 {
                    FPS_CONTINUATION_HOLD_TICKS
                } else {
                    FPS_INITIAL_HOLD_TICKS
                };
                self.fps_input.strafe_left = is_down;
                self.fps_input.left_ttl = if is_down { hold } else { 0 };
                if is_down && non_kitty {
                    self.fps_input.strafe_right = false;
                    self.fps_input.right_ttl = 0;
                }
            }
            KeyCode::Char('d' | 'D') => {
                let hold = if is_repeat || self.fps_input.right_ttl > 0 {
                    FPS_CONTINUATION_HOLD_TICKS
                } else {
                    FPS_INITIAL_HOLD_TICKS
                };
                self.fps_input.strafe_right = is_down;
                self.fps_input.right_ttl = if is_down { hold } else { 0 };
                if is_down && non_kitty {
                    self.fps_input.strafe_left = false;
                    self.fps_input.left_ttl = 0;
                }
            }
            KeyCode::Left | KeyCode::Char('j' | 'J' | ',') => {
                self.fps_input.turn_left = is_down;
                let step = is_down
                    && (non_kitty
                        || (matches!(kind, KeyEventKind::Press) && !self.fps_input.turn_right));
                if step {
                    self.apply_fps_look_step(1.0, 0.0);
                    if !non_kitty {
                        self.fps_input.look_stepped_this_tick = true;
                    }
                }
            }
            KeyCode::Right | KeyCode::Char('l' | 'L' | '.') => {
                self.fps_input.turn_right = is_down;
                let step = is_down
                    && (non_kitty
                        || (matches!(kind, KeyEventKind::Press) && !self.fps_input.turn_left));
                if step {
                    self.apply_fps_look_step(-1.0, 0.0);
                    if !non_kitty {
                        self.fps_input.look_stepped_this_tick = true;
                    }
                }
            }
            KeyCode::Char('i' | 'I') | KeyCode::PageUp => {
                self.fps_input.pitch_up = is_down;
                let step = is_down
                    && (non_kitty
                        || (matches!(kind, KeyEventKind::Press) && !self.fps_input.pitch_down));
                if step {
                    self.apply_fps_look_step(0.0, 1.0);
                    if !non_kitty {
                        self.fps_input.look_stepped_this_tick = true;
                    }
                }
            }
            KeyCode::Char('k' | 'K') | KeyCode::PageDown => {
                self.fps_input.pitch_down = is_down;
                let step = is_down
                    && (non_kitty
                        || (matches!(kind, KeyEventKind::Press) && !self.fps_input.pitch_up));
                if step {
                    self.apply_fps_look_step(0.0, -1.0);
                    if !non_kitty {
                        self.fps_input.look_stepped_this_tick = true;
                    }
                }
            }
            _ => {}
        }
    }

    fn apply_fps_look_step(&mut self, turn_sign: f32, pitch_sign: f32) {
        match self.effect {
            EffectType::DoomE1M1 => self.with_doom_mut(|doom| {
                doom.look(
                    turn_sign * DOOM_TAP_TURN_STEP,
                    pitch_sign * DOOM_TAP_PITCH_STEP,
                );
            }),
            EffectType::QuakeE1M1 => self.with_quake_mut(|quake| {
                // In quake/player.rs, negative pitch looks upward, positive pitch looks downward.
                quake.look(
                    turn_sign * QUAKE_TAP_TURN_STEP,
                    -pitch_sign * QUAKE_TAP_PITCH_STEP,
                );
            }),
            _ => {}
        }
    }

    fn apply_fps_movement(&mut self, update_stride: u8) {
        if !self.is_fps_effect() {
            return;
        }
        let stride = update_stride.max(1);
        let stride_f = f32::from(stride);

        // On terminals that do not emit KeyEventKind::Release, expire each movement
        // direction compensated for `update_stride` so `Reduced` quality keeps identical feel.
        if !self.fps_input.seen_key_release {
            for (held, ttl) in [
                (&mut self.fps_input.forward, &mut self.fps_input.fwd_ttl),
                (&mut self.fps_input.back, &mut self.fps_input.back_ttl),
                (
                    &mut self.fps_input.strafe_left,
                    &mut self.fps_input.left_ttl,
                ),
                (
                    &mut self.fps_input.strafe_right,
                    &mut self.fps_input.right_ttl,
                ),
            ] {
                if *ttl > 0 {
                    *ttl = ttl.saturating_sub(stride);
                    if *ttl == 0 {
                        *held = false;
                    }
                }
            }
            // Non-Kitty look is applied discretely on Press/Repeat, never latched across ticks.
            self.fps_input.turn_left = false;
            self.fps_input.turn_right = false;
            self.fps_input.pitch_up = false;
            self.fps_input.pitch_down = false;
        }

        let mut forward = (self.fps_input.forward as i8 - self.fps_input.back as i8) as f32;
        let mut strafe =
            (self.fps_input.strafe_right as i8 - self.fps_input.strafe_left as i8) as f32;
        // Skip held look on the exact tick a Kitty Press already applied a crisp tap step.
        let apply_held_look =
            self.fps_input.seen_key_release && !self.fps_input.look_stepped_this_tick;
        self.fps_input.look_stepped_this_tick = false;
        // Counter-clockwise yaw: +turn_left increases yaw, +turn_right decreases yaw.
        let turn = if apply_held_look {
            (self.fps_input.turn_left as i8 - self.fps_input.turn_right as i8) as f32
        } else {
            0.0
        };
        let pitch = if apply_held_look {
            (self.fps_input.pitch_up as i8 - self.fps_input.pitch_down as i8) as f32
        } else {
            0.0
        };

        let mag = (forward * forward + strafe * strafe).sqrt();
        if mag > 1.0 {
            forward /= mag;
            strafe /= mag;
        }

        match self.effect {
            EffectType::DoomE1M1 => {
                self.with_doom_mut(|doom| {
                    doom.set_wish_move(forward, strafe);
                    if turn != 0.0 || pitch != 0.0 {
                        doom.look(
                            turn * DOOM_HELD_TURN_RATE * stride_f,
                            pitch * DOOM_HELD_PITCH_RATE * stride_f,
                        );
                    }
                });
            }
            EffectType::QuakeE1M1 => {
                self.with_quake_mut(|quake| {
                    quake.set_wish_move(forward, strafe);
                    if turn != 0.0 || pitch != 0.0 {
                        // In quake/player.rs, +pitch tilts forward.z downward, so negate pitch_up.
                        quake.look(
                            turn * QUAKE_HELD_TURN_RATE * stride_f,
                            -pitch * QUAKE_HELD_PITCH_RATE * stride_f,
                        );
                    }
                });
            }
            _ => {}
        }
    }

    fn handle_fps_key(&mut self, code: KeyCode, kind: KeyEventKind) {
        self.update_fps_input(code, kind);
        let is_press = matches!(kind, KeyEventKind::Press);
        let is_repeat = matches!(kind, KeyEventKind::Repeat);
        if !(is_press || is_repeat) {
            return;
        }

        // Allow holding F/Enter to auto-fire rapid weapons (Chaingun / Nailgun)
        // rate-limited by each engine's internal weapon cooldown.
        if matches!(code, KeyCode::Char('f' | 'F') | KeyCode::Enter) {
            match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.fire()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.fire()),
                _ => {}
            }
            return;
        }

        if !is_press {
            return;
        }

        match code {
            KeyCode::Char(' ') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.jump()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.jump()),
                _ => {}
            },
            KeyCode::Char('1') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.set_weapon(0)),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.set_weapon(0)),
                _ => {}
            },
            KeyCode::Char('2') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.set_weapon(1)),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.set_weapon(1)),
                _ => {}
            },
            KeyCode::Char('3') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.set_weapon(2)),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.set_weapon(2)),
                _ => {}
            },
            KeyCode::Char('e' | 'E') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.cycle_weapon()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.cycle_weapon()),
                _ => {}
            },
            KeyCode::Char('m' | 'M') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.toggle_minimap()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.toggle_minimap()),
                _ => {}
            },
            KeyCode::Char('r' | 'R' | 'g' | 'G') => {
                self.clear_fps_held_inputs();
                match self.effect {
                    EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.reset()),
                    EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.reset()),
                    _ => {}
                }
            }
            KeyCode::Char('n' | 'N') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.toggle_noclip()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.toggle_noclip()),
                _ => {}
            },
            KeyCode::Char('x' | 'X') => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.toggle_run()),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.toggle_run()),
                _ => {}
            },
            KeyCode::Char('[') => {
                let effect = self.effect.prev();
                self.switch_effect(effect);
            }
            KeyCode::Char(']') => {
                let effect = self.effect.next();
                self.switch_effect(effect);
            }
            KeyCode::Char('b' | 'B') => {
                // Unified across Doom, Quake VFX, and Quake Easter Egg:
                // cycle HalfBlock -> 2x2 Quadrant Block -> Braille.
                self.fps_render_mode = match self.fps_render_mode {
                    Mode::HalfBlock => Mode::Block,
                    Mode::Block => Mode::Braille,
                    Mode::Braille => Mode::HalfBlock,
                };
            }
            _ => {}
        }
    }

    fn handle_fps_mouse(&mut self, kind: MouseEventKind, x: u16, y: u16) {
        let canvas = self.fps_canvas_area.get();
        match kind {
            MouseEventKind::Down(btn @ (MouseButton::Left | MouseButton::Right)) => {
                if !canvas.is_empty() && !canvas.contains(x, y) {
                    return;
                }
                self.fps_active_mouse = Some((btn, x, y));
                self.fps_mouse_drag_dist = 0;
            }
            // Only armed Left/Right drag-look turns the camera (never bare hover or Middle drag).
            MouseEventKind::Drag(btn) => {
                if let Some((active_btn, lx, ly)) = self.fps_active_mouse
                    && active_btn == btn
                {
                    let dx = i32::from(x) - i32::from(lx);
                    let dy = i32::from(y) - i32::from(ly);
                    if dx != 0 || dy != 0 {
                        self.fps_mouse_drag_dist = self
                            .fps_mouse_drag_dist
                            .saturating_add(dx.unsigned_abs() + dy.unsigned_abs());
                        // Drag right turns right (-yaw). Drag down looks down:
                        // Doom (+pitch = up) => -pitch_delta; Quake (+pitch = down) => +pitch_delta.
                        let yaw_delta = -(dx as f32) * self.fps_mouse_sensitivity;
                        let pitch_mag = dy as f32 * self.fps_mouse_sensitivity * 0.75;
                        match self.effect {
                            EffectType::DoomE1M1 => {
                                self.with_doom_mut(|doom| doom.look(yaw_delta, -pitch_mag));
                            }
                            EffectType::QuakeE1M1 => {
                                self.with_quake_mut(|quake| quake.look(yaw_delta, pitch_mag));
                            }
                            _ => {}
                        }
                    }
                    self.fps_active_mouse = Some((active_btn, x, y));
                }
            }
            MouseEventKind::Up(btn) => {
                if let Some((active_btn, _, _)) = self.fps_active_mouse
                    && active_btn == btn
                {
                    if btn == MouseButton::Left && self.fps_mouse_drag_dist <= 2 {
                        match self.effect {
                            EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.fire()),
                            EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.fire()),
                            _ => {}
                        }
                    }
                    self.fps_active_mouse = None;
                    self.fps_mouse_drag_dist = 0;
                }
            }
            MouseEventKind::ScrollUp => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.look(0.0, 0.06)),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.look(0.0, -0.06)),
                _ => {}
            },
            MouseEventKind::ScrollDown => match self.effect {
                EffectType::DoomE1M1 => self.with_doom_mut(|doom| doom.look(0.0, -0.06)),
                EffectType::QuakeE1M1 => self.with_quake_mut(|quake| quake.look(0.0, 0.06)),
                _ => {}
            },
            _ => {}
        }
    }

    /// Start a transition overlay for the current effect.
    fn start_transition(&mut self) {
        // Use a rainbow gradient for the transition
        self.transition.start_with_gradient(
            self.effect.name(),
            self.effect.description(),
            ColorGradient::cyberpunk(),
        );
        self.transition.set_speed(0.04); // Smooth transition
    }

    fn cycle_plasma_palette(&mut self) {
        self.plasma_palette = next_plasma_palette(self.plasma_palette);
        if let Some(adapter) = self.plasma_adapter.get() {
            adapter.borrow_mut().set_palette(self.plasma_palette);
        }
    }

    /// Start a transition overlay for text effects.
    fn start_text_effects_transition(&mut self) {
        let (name, description) = {
            let text_effects = self.text_effects();
            (
                text_effects.current_effect_name().to_string(),
                text_effects.current_effect_description().to_string(),
            )
        };
        self.transition
            .start_with_gradient(&name, &description, ColorGradient::rainbow());
        self.transition.set_speed(0.05);
    }

    fn markdown_overlay_area(area: Rect) -> Option<Rect> {
        let min_width = 32u16;
        let min_height = 10u16;
        if area.width < min_width || area.height < min_height {
            return None;
        }

        let max_width = area.width.saturating_sub(4).max(min_width);
        let max_height = area.height.saturating_sub(4).max(min_height);
        let panel_width = ((area.width as f32) * 0.45).round() as u16;
        let panel_height = ((area.height as f32) * 0.6).round() as u16;
        let panel_width = panel_width.clamp(min_width, max_width);
        let panel_height = panel_height.clamp(min_height, max_height);

        let x = area.x + (area.width - panel_width) / 2;
        let y = area.y + (area.height - panel_height) / 2;
        Some(Rect::new(x, y, panel_width, panel_height))
    }

    fn render_markdown_overlay(&self, frame: &mut Frame, area: Rect) {
        let Some(panel_area) = Self::markdown_overlay_area(area) else {
            return;
        };
        self.render_markdown_overlay_panel(frame, panel_area);
    }

    fn render_markdown_overlay_panel(&self, frame: &mut Frame, panel_area: Rect) {
        let border_style = Style::new().fg(PackedRgba::rgb(140, 190, 255));
        let panel_style = Style::new()
            .fg(PackedRgba::rgb(220, 230, 255))
            .bg(PackedRgba::rgb(16, 18, 26));
        let block = Block::new()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .title("Markdown Overlay")
            .title_alignment(Alignment::Center)
            .border_style(border_style)
            .style(panel_style);

        let inner = block.inner(panel_area);
        block.render(panel_area, frame);

        if inner.is_empty() {
            return;
        }

        self.markdown_panel(inner.width).render(inner, frame);
    }

    /// Render text effects demo area
    fn render_text_effects(&self, frame: &mut Frame, area: Rect) {
        if area.width < 10 || area.height < 5 {
            return;
        }

        // Tab bar at top
        let tab_bar_height = 2u16;
        let tab_bar_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: tab_bar_height,
        };
        self.render_text_effects_tabs(frame, tab_bar_area);

        // Demo content area
        let content_area = Rect {
            x: area.x,
            y: area.y + tab_bar_height,
            width: area.width,
            height: area.height.saturating_sub(tab_bar_height + 3),
        };
        self.render_text_effects_demo(frame, content_area);

        // Help bar at bottom
        let help_area = Rect {
            x: area.x,
            y: area.y + area.height.saturating_sub(2),
            width: area.width,
            height: 2,
        };
        self.render_text_effects_help(frame, help_area);
    }

    /// Render tab bar for text effects
    fn render_text_effects_tabs(&self, frame: &mut Frame, area: Rect) {
        let mut text = String::with_capacity(area.width as usize);
        text.push(' ');
        let text_effects = self.text_effects();

        for (i, tab) in TextEffectsTab::ALL.iter().enumerate() {
            let is_active = *tab == text_effects.tab;
            let name = tab.name();

            if is_active {
                text.push_str(&format!("[{}] ", name));
            } else {
                text.push_str(&format!(" {}  ", name));
            }

            if i < 5 {
                text.push('│');
            }
        }

        let style = Style::new().bold().fg(PackedRgba::rgb(200, 200, 255));
        let para = Paragraph::new(text).style(style);
        para.render(area, frame);

        // Render tab numbers hint on second line
        if area.height > 1 {
            let hint_area = Rect {
                y: area.y + 1,
                height: 1,
                ..area
            };
            let hint = " [1-6] Switch tabs │ [Space] Cycle effect │ [t] Canvas mode";
            let hint_para =
                Paragraph::new(hint).style(Style::new().fg(PackedRgba::rgb(120, 120, 150)));
            hint_para.render(hint_area, frame);
        }
    }

    /// Render the main text effects demo content
    fn render_text_effects_demo(&self, frame: &mut Frame, area: Rect) {
        let slots = if area.width >= 100 {
            3
        } else if area.width >= 70 {
            2
        } else {
            1
        };
        let text_effects = self.text_effects();

        let mut constraints = Vec::new();
        for _ in 0..slots {
            constraints.push(Constraint::Ratio(1, slots as u32));
        }
        let cols = Flex::horizontal().constraints(constraints).split(area);

        for (idx, col) in cols.iter().enumerate() {
            if col.width < 10 || col.height < 4 {
                continue;
            }

            let effect_idx = (text_effects.effect_idx + idx) % text_effects.tab.effect_count();
            let demo = text_effects.variant_with_effect(effect_idx);
            let rows = Flex::vertical()
                .constraints([
                    Constraint::Fixed(1),
                    Constraint::Min(2),
                    Constraint::Fixed(1),
                ])
                .split(*col);

            let label = format!("{} · {}", idx + 1, demo.current_effect_name());
            Paragraph::new(truncate_to_width(&label, rows[0].width.into()))
                .style(Style::new().fg(PackedRgba::rgb(160, 190, 220)))
                .render(rows[0], frame);

            self.render_text_effect_variant(frame, rows[1], &demo);

            let desc = truncate_to_width(demo.current_effect_description(), rows[2].width.into());
            Paragraph::new(desc)
                .style(Style::new().fg(PackedRgba::rgb(120, 140, 160)))
                .render(rows[2], frame);
        }
    }

    fn render_text_effect_variant(&self, frame: &mut Frame, area: Rect, demo: &TextEffectsDemo) {
        if area.is_empty() || area.height < 2 {
            return;
        }

        let demo_text = demo.demo_text;
        let text_y = area.y + area.height / 2;
        let text_width = display_width(demo_text) as u16;
        let text_x = area.x + (area.width.saturating_sub(text_width)) / 2;
        let text_area = Rect {
            x: text_x,
            y: text_y,
            width: area.width.saturating_sub(text_x - area.x),
            height: 3,
        };

        let effect = demo.build_effect();
        match demo.tab {
            TextEffectsTab::Typography => {
                self.render_typography_demo(frame, text_area, demo_text, demo);
            }
            TextEffectsTab::SpecialFx if demo.effect_idx >= 2 => {
                self.render_special_fx_demo(frame, text_area, demo_text, demo);
            }
            TextEffectsTab::Presets => {
                StyledText::preset(demo.preset(), demo_text)
                    .time(demo.time)
                    .render(text_area, frame);
            }
            _ => {
                let styled = StyledText::new(demo_text)
                    .bold()
                    .effect(effect)
                    .time(demo.time + (demo.effect_idx as f64 * 0.1));
                styled.render(text_area, frame);
            }
        }
    }

    /// Render typography-specific demos (Shadow, Glow, Mirror, ASCII)
    fn render_typography_demo(
        &self,
        frame: &mut Frame,
        area: Rect,
        text: &str,
        demo: &TextEffectsDemo,
    ) {
        match demo.effect_idx {
            0 => {
                // Shadow effect - render shadow first, then main text
                let shadow_offset = 1;
                let shadow_area = Rect {
                    x: area.x + shadow_offset,
                    y: area.y + 1,
                    ..area
                };
                let shadow_styled = StyledText::new(text).base_color(PackedRgba::rgb(50, 50, 80));
                shadow_styled.render(shadow_area, frame);

                let main_styled = StyledText::new(text)
                    .bold()
                    .base_color(PackedRgba::rgb(255, 255, 255));
                main_styled.render(area, frame);
            }
            1 => {
                // Glow effect
                let glow_effect = TextEffect::PulsingGlow {
                    color: PackedRgba::rgb(100, 200, 255),
                    speed: 1.5,
                };
                let styled = StyledText::new(text)
                    .bold()
                    .effect(glow_effect)
                    .time(demo.time);
                styled.render(area, frame);
            }
            2 => {
                // Outline effect - approximated with bright text
                let outline_styled = StyledText::new(text)
                    .bold()
                    .base_color(PackedRgba::rgb(255, 255, 100));
                outline_styled.render(area, frame);
            }
            3 => {
                // Mirror reflection
                let reflection = Reflection {
                    gap: 1,
                    start_opacity: 0.5,
                    end_opacity: 0.1,
                    height_ratio: 1.0,
                    wave: 0.0,
                };
                let styled = StyledMultiLine::new(vec![text.to_string()])
                    .bold()
                    .base_color(PackedRgba::rgb(200, 220, 255))
                    .reflection(reflection)
                    .time(demo.time);
                styled.render(area, frame);
            }
            _ => {
                // ASCII Art
                let ascii = AsciiArtText::new(text, AsciiArtStyle::Block);
                let ascii_styled = StyledMultiLine::from_ascii_art(ascii)
                    .effect(TextEffect::RainbowGradient { speed: 0.3 })
                    .time(demo.time);
                ascii_styled.render(area, frame);
            }
        }
    }

    /// Render special FX demos (scanline, matrix style)
    fn render_special_fx_demo(
        &self,
        frame: &mut Frame,
        area: Rect,
        text: &str,
        demo: &TextEffectsDemo,
    ) {
        match demo.effect_idx {
            2 => {
                // Scanline effect - alternate brightness
                let scanline_time = (demo.time * 10.0) as usize;
                let brightness = if scanline_time.is_multiple_of(2) {
                    255u8
                } else {
                    180u8
                };
                let styled = StyledText::new(text)
                    .bold()
                    .base_color(PackedRgba::rgb(brightness, brightness, brightness));
                styled.render(area, frame);
            }
            _ => {
                // Matrix style - green on black
                let matrix_effect = TextEffect::HorizontalGradient {
                    gradient: ColorGradient::new(vec![
                        (0.0, PackedRgba::rgb(0, 100, 0)),
                        (0.5, PackedRgba::rgb(0, 255, 0)),
                        (1.0, PackedRgba::rgb(100, 255, 100)),
                    ]),
                };
                let styled = StyledText::new(text)
                    .bold()
                    .effect(matrix_effect)
                    .time(demo.time);
                styled.render(area, frame);
            }
        }
    }

    /// Render help bar for text effects
    fn render_text_effects_help(&self, frame: &mut Frame, area: Rect) {
        let text_effects = self.text_effects();
        let help_text = match text_effects.tab {
            TextEffectsTab::Combinations => {
                format!(
                    "Combos: [1]Gradient:{} [2]Anim:{} [3]Typo:{} [4]FX:{}",
                    if text_effects.combo_enabled[0] {
                        "ON"
                    } else {
                        "off"
                    },
                    if text_effects.combo_enabled[1] {
                        "ON"
                    } else {
                        "off"
                    },
                    if text_effects.combo_enabled[2] {
                        "ON"
                    } else {
                        "off"
                    },
                    if text_effects.combo_enabled[3] {
                        "ON"
                    } else {
                        "off"
                    },
                )
            }
            _ => {
                format!(
                    "FPS: {:.1} │ Time: {:.2} │ Easing: {:?}",
                    self.fps, text_effects.time, text_effects.easing
                )
            }
        };

        let help_para = Paragraph::new(format!(" {} │ [e] Easing │ [t] Canvas mode", help_text))
            .style(Style::new().fg(PackedRgba::rgb(100, 100, 130)));
        help_para.render(area, frame);
    }
}

impl Screen for VisualEffectsScreen {
    type Message = ();

    fn update(&mut self, event: &Event) -> Cmd<Self::Message> {
        if let Event::Focus(false) = event {
            self.clear_fps_held_inputs();
            return Cmd::None;
        }

        if let Event::Mouse(mouse) = event
            && matches!(self.demo_mode, DemoMode::Canvas)
            && self.is_fps_effect()
        {
            self.handle_fps_mouse(mouse.kind, mouse.x, mouse.y);
            return Cmd::None;
        }

        if let Event::Key(KeyEvent { code, kind, .. }) = event {
            if matches!(kind, KeyEventKind::Press) {
                // 't' toggles between Canvas and TextEffects modes (disabled during active
                // Doom/Quake FPS gameplay so stray typing never kicks you out mid-game).
                if matches!(code, KeyCode::Char('t')) && !self.is_fps_active() {
                    self.demo_mode = match self.demo_mode {
                        DemoMode::Canvas => DemoMode::TextEffects,
                        DemoMode::TextEffects => DemoMode::Canvas,
                    };
                    self.clear_fps_held_inputs();
                    return Cmd::None;
                }

                // Escape in TextEffects mode returns to Canvas mode
                if matches!(code, KeyCode::Escape)
                    && matches!(self.demo_mode, DemoMode::TextEffects)
                {
                    self.demo_mode = DemoMode::Canvas;
                    self.clear_fps_held_inputs();
                    return Cmd::None;
                }
            }

            match self.demo_mode {
                DemoMode::Canvas => {
                    if self.is_fps_effect() {
                        self.handle_fps_key(*code, *kind);
                        // FPS mode must not fall through to the canvas
                        // effect-switching handler — otherwise keys like 'h',
                        // 'l', and 'p' would trigger effect/palette changes
                        // mid-game.  Global shortcuts (Tab, q, Escape, etc.)
                        // are already handled at the app level before this
                        // screen receives the event.
                        return Cmd::None;
                    }
                    let is_press = matches!(kind, KeyEventKind::Press);
                    let is_repeat = matches!(kind, KeyEventKind::Repeat);
                    if !(is_press || is_repeat) {
                        return Cmd::None;
                    }
                    // Canvas mode key handling (original behavior)
                    match code {
                        KeyCode::Left | KeyCode::Char('h') if is_press || is_repeat => {
                            let effect = self.effect.prev();
                            self.switch_effect(effect);
                        }
                        KeyCode::Right | KeyCode::Char('l') | KeyCode::Char(' ')
                            if is_press || is_repeat =>
                        {
                            let effect = self.effect.next();
                            self.switch_effect(effect);
                        }
                        KeyCode::Char('p') => match self.effect {
                            EffectType::Shape3D if is_press => {
                                self.shape3d.shape = self.shape3d.shape.next();
                            }
                            EffectType::Plasma if is_press => {
                                self.cycle_plasma_palette();
                            }
                            _ => {}
                        },
                        _ => {}
                    }
                }
                DemoMode::TextEffects => {
                    let is_press = matches!(kind, KeyEventKind::Press);
                    let is_repeat = matches!(kind, KeyEventKind::Repeat);
                    if !(is_press || is_repeat) {
                        return Cmd::None;
                    }
                    // Text effects mode key handling
                    match code {
                        // 1-6 keys switch tabs
                        KeyCode::Char('1') => {
                            if self.text_effects().tab == TextEffectsTab::Combinations {
                                self.text_effects_mut().toggle_combo(0);
                            } else if let Some(tab) = TextEffectsTab::from_key(1) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        KeyCode::Char('2') => {
                            if self.text_effects().tab == TextEffectsTab::Combinations {
                                self.text_effects_mut().toggle_combo(1);
                            } else if let Some(tab) = TextEffectsTab::from_key(2) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        KeyCode::Char('3') => {
                            if self.text_effects().tab == TextEffectsTab::Combinations {
                                self.text_effects_mut().toggle_combo(2);
                            } else if let Some(tab) = TextEffectsTab::from_key(3) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        KeyCode::Char('4') => {
                            if self.text_effects().tab == TextEffectsTab::Combinations {
                                self.text_effects_mut().toggle_combo(3);
                            } else if let Some(tab) = TextEffectsTab::from_key(4) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        KeyCode::Char('5') => {
                            if let Some(tab) = TextEffectsTab::from_key(5) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        KeyCode::Char('6') => {
                            if let Some(tab) = TextEffectsTab::from_key(6) {
                                self.set_text_effects_tab(tab);
                                self.start_text_effects_transition();
                            }
                        }
                        // Space cycles effects within tab
                        KeyCode::Char(' ') | KeyCode::Right if is_press || is_repeat => {
                            self.text_effects_mut().next_effect();
                            self.start_text_effects_transition();
                        }
                        KeyCode::Left if is_press || is_repeat => {
                            self.text_effects_mut().prev_effect();
                            self.start_text_effects_transition();
                        }
                        // 'e' cycles easing functions
                        KeyCode::Char('e') if is_press => {
                            let text_effects = self.text_effects_mut();
                            text_effects.easing_mode = !text_effects.easing_mode;
                            text_effects.next_easing();
                        }
                        // 'c' jumps to combinations tab
                        KeyCode::Char('c') if is_press => {
                            self.set_text_effects_tab(TextEffectsTab::Combinations);
                            self.start_text_effects_transition();
                        }
                        _ => {}
                    }
                }
            }
        }
        Cmd::None
    }

    fn view(&self, frame: &mut Frame, area: Rect) {
        if area.width < 10 || area.height < 5 {
            return;
        }

        // Branch based on demo mode
        match self.demo_mode {
            DemoMode::TextEffects => {
                // Render text effects demo
                self.render_text_effects(frame, area);

                // Render transition overlay if active
                if self.transition.is_visible() {
                    self.transition.overlay().render(area, frame);
                }
                return;
            }
            DemoMode::Canvas => {
                // Continue with canvas rendering below
            }
        }

        // Header with effect name, controls, and FPS stats
        let header_area = Rect {
            x: area.x,
            y: area.y,
            width: area.width,
            height: 1,
        };
        let space_hint = match self.effect {
            EffectType::Shape3D => " │ Space: Shape",
            EffectType::Plasma => " │ Space: Palette",
            _ => "",
        };
        let mut header_text = self.header_text_buf.borrow_mut();
        header_text.clear();
        header_text.push(' ');
        header_text.push_str(self.effect.name());

        if self.is_fps_effect() {
            if header_area.width >= 96 {
                header_text.push_str(
                    " │ WASD │ ←/→/Drag │ Space Jump │ F/Click Fire │ 1-3 Gun │ [ / ] FX",
                );
                let _ = write!(
                    &mut *header_text,
                    " │ {:.0} FPS ({:.1}ms)",
                    self.fps,
                    self.avg_frame_time_us / 1000.0
                );
            } else {
                header_text.push_str(" │ WASD │ ←/→/Drag │ F/Click │ 1-3 Gun │ [ / ] FX");
                let _ = write!(&mut *header_text, " │ {:.0} FPS", self.fps);
            }
        } else {
            header_text.push_str(" │ ←/→ Switch │ [t] Text FX");
            header_text.push_str(space_hint);
            let _ = write!(
                &mut *header_text,
                " │ {:.1} FPS │ {:.1}ms avg │ {:.1}/{:.1}ms",
                self.fps,
                self.avg_frame_time_us / 1000.0,
                self.min_frame_time_us / 1000.0,
                self.max_frame_time_us / 1000.0
            );
        }

        let header = Paragraph::new(header_text.as_str())
            .style(Style::new().bold().fg(PackedRgba::rgb(200, 200, 255)));
        header.render(header_area, frame);

        // Reserve 1 bottom row for the Doom/Quake status HUD when there is room.
        let show_fps_hud = self.is_fps_effect() && area.height >= 7;
        let canvas_height = area.height.saturating_sub(if show_fps_hud { 2 } else { 1 });

        // Canvas area
        let canvas_area = Rect {
            x: area.x,
            y: area.y + 1,
            width: area.width,
            height: canvas_height,
        };
        self.fps_canvas_area.set(canvas_area);
        let hud_area = if show_fps_hud {
            Some(Rect {
                x: area.x,
                y: area.y + 1 + canvas_height,
                width: area.width,
                height: 1,
            })
        } else {
            None
        };

        // Reuse cached painter (grow-only) and render at sub-pixel resolution.
        let markdown_overlay_area =
            if matches!(self.effect, EffectType::Metaballs | EffectType::Plasma) {
                Self::markdown_overlay_area(canvas_area)
            } else {
                None
            };
        {
            let area_cells = canvas_area.width as usize * canvas_area.height as usize;
            let mut quality = FxQuality::from_degradation_with_area(frame.degradation, area_cells);
            if self.is_fps_effect() {
                quality = match quality {
                    FxQuality::Minimal => FxQuality::Reduced,
                    other => other,
                };
            }
            self.last_quality.set(quality);
            let theme_inputs = current_fx_theme();

            let mut painter = self.painter.borrow_mut();
            let mode = self.canvas_mode_for_effect(quality, area_cells);
            painter.ensure_for_area(canvas_area, mode);
            painter.clear();
            let (pw, ph) = painter.size();
            let skip_pixels = markdown_overlay_area.and_then(|overlay| {
                CanvasPixelRect::from_cell_intersection(overlay, canvas_area, mode)
            });

            let mut effect_panicked = false;
            if !matches!(quality, FxQuality::Off) {
                let result = with_panic_cleanup_suppressed(|| {
                    catch_unwind(AssertUnwindSafe(|| match self.effect {
                        EffectType::Shape3D => {
                            self.shape3d
                                .render(&mut painter, pw, ph, self.time, quality)
                        }
                        EffectType::Particles => self.particles.render(&mut painter, pw, ph),
                        EffectType::Matrix => self.matrix.render(&mut painter, pw, ph),
                        EffectType::Tunnel => self.tunnel.render(&mut painter, pw, ph),
                        EffectType::Fire => self.fire.render(&mut painter, pw, ph),
                        EffectType::ReactionDiffusion => {
                            self.reaction_diffusion.render(&mut painter, pw, ph)
                        }
                        EffectType::StrangeAttractor => self.attractor.render(&mut painter, pw, ph),
                        EffectType::Mandelbrot => self.mandelbrot.render(&mut painter, pw, ph),
                        EffectType::Lissajous => self.lissajous.render(&mut painter, pw, ph),
                        EffectType::FlowField => self.flow_field.render(&mut painter, pw, ph),
                        EffectType::Julia => self.julia.render(&mut painter, pw, ph),
                        EffectType::WaveInterference => {
                            self.wave_interference.render(&mut painter, pw, ph, quality)
                        }
                        EffectType::Spiral => self.spiral.render(&mut painter, pw, ph, quality),
                        EffectType::SpinLattice => {
                            self.spin_lattice.render(&mut painter, pw, ph, quality)
                        }
                        EffectType::DoomE1M1 => {
                            self.with_doom_mut(|doom| {
                                doom.render(
                                    &mut painter,
                                    pw,
                                    ph,
                                    quality,
                                    mode,
                                    self.time,
                                    self.frame,
                                );
                            });
                        }
                        EffectType::QuakeE1M1 => {
                            self.with_quake_mut(|quake| {
                                quake.render(
                                    &mut painter,
                                    pw,
                                    ph,
                                    quality,
                                    mode,
                                    self.time,
                                    self.frame,
                                );
                            });
                        }
                        EffectType::ThreeJsModel => self.with_three_model_mut(|model| {
                            model.render(&mut painter, pw, ph, quality, self.time);
                        }),
                        // Canvas adapters for metaballs and plasma (bd-l8x9.5.3)
                        EffectType::Metaballs => {
                            self.with_metaballs_adapter_mut(|adapter| {
                                adapter.fill_frame_excluding(
                                    &mut painter,
                                    self.time,
                                    quality,
                                    &theme_inputs,
                                    skip_pixels,
                                );
                            });
                        }
                        EffectType::Plasma => {
                            self.with_plasma_adapter_mut(|adapter| {
                                adapter.fill(&mut painter, self.time, quality, &theme_inputs);
                            });
                        }
                    }))
                });
                if result.is_err() {
                    effect_panicked = true;
                    painter.clear();
                    self.effect_panic.set(Some(self.effect));
                }
            }

            // Render canvas to frame without cloning painter buffers.
            let canvas = CanvasRef::from_painter(&painter).aria_label("Visual effects canvas");
            if let Some(overlay) = markdown_overlay_area {
                canvas.render_excluding(canvas_area, frame, overlay);
            } else {
                canvas.render(canvas_area, frame);
            }

            if effect_panicked {
                let crash_block = Block::new()
                    .borders(Borders::ALL)
                    .border_type(BorderType::Double)
                    .title("Effect Error")
                    .title_alignment(Alignment::Center)
                    .style(Style::new().fg(PackedRgba::rgb(255, 120, 120)));
                let crash_area = crash_block.inner(canvas_area);
                crash_block.render(canvas_area, frame);
                if !crash_area.is_empty() {
                    Paragraph::new(
                        "This effect panicked and was disabled.\nSwitch effects with ←/→.",
                    )
                    .style(Style::new().fg(PackedRgba::rgb(255, 220, 220)))
                    .render(crash_area, frame);
                }
            }

            if let Some(hud_rect) = hud_area {
                let (hud_text, hud_style) = match self.effect {
                    EffectType::DoomE1M1 => (
                        self.with_doom_mut(|doom| doom.hud_summary(mode, hud_rect.width)),
                        if frame.degradation.apply_styling() {
                            Style::new()
                                .bold()
                                .fg(PackedRgba::rgb(255, 212, 118))
                                .bg(PackedRgba::rgb(42, 16, 16))
                        } else {
                            Style::new()
                        },
                    ),
                    EffectType::QuakeE1M1 => (
                        self.with_quake_mut(|quake| quake.hud_summary(mode, hud_rect.width)),
                        if frame.degradation.apply_styling() {
                            Style::new()
                                .bold()
                                .fg(PackedRgba::rgb(225, 195, 138))
                                .bg(PackedRgba::rgb(34, 26, 20))
                        } else {
                            Style::new()
                        },
                    ),
                    _ => (String::new(), Style::new()),
                };
                if !hud_text.is_empty() {
                    Paragraph::new(hud_text)
                        .style(hud_style)
                        .render(hud_rect, frame);
                }
            }
        }

        // Render markdown overlay for metaballs/plasma
        if markdown_overlay_area.is_some() {
            self.render_markdown_overlay(frame, canvas_area);
        }

        // Render transition overlay if active
        if self.transition.is_visible() {
            self.transition.overlay().render(canvas_area, frame);
        }
    }

    fn tick(&mut self, _tick_count: u64) {
        if let Some(failed) = self.effect_panic.replace(None) {
            // Fall back to a safe effect and show a transition banner.
            if self.effect == failed {
                self.effect = EffectType::Plasma;
                self.start_transition();
            }
        }

        // FPS tracking
        if self.deterministic_mode {
            let frame_us = self.deterministic_tick_ms.max(1) as f64 * 1000.0;
            self.avg_frame_time_us = frame_us;
            self.min_frame_time_us = frame_us;
            self.max_frame_time_us = frame_us;
            self.fps = if frame_us > 0.0 {
                1_000_000.0 / frame_us
            } else {
                0.0
            };
        } else {
            let now = Instant::now();
            if let Some(last) = self.last_frame {
                let elapsed_us = now.duration_since(last).as_micros() as u64;
                self.frame_times.push_back(elapsed_us);

                // Keep last 60 frames for averaging
                while self.frame_times.len() > 60 {
                    self.frame_times.pop_front();
                }

                // Calculate FPS stats
                if !self.frame_times.is_empty() {
                    let sum: u64 = self.frame_times.iter().sum();
                    self.avg_frame_time_us = sum as f64 / self.frame_times.len() as f64;
                    self.fps = if self.avg_frame_time_us > 0.0 {
                        1_000_000.0 / self.avg_frame_time_us
                    } else {
                        0.0
                    };

                    // Min/max over recent frames
                    self.min_frame_time_us = *self.frame_times.iter().min().unwrap_or(&0) as f64;
                    self.max_frame_time_us = *self.frame_times.iter().max().unwrap_or(&0) as f64;
                }
            }
            self.last_frame = Some(now);
        }

        self.frame += 1;
        self.time += 0.1;

        let quality = self.last_quality.get();
        let update_stride = fx_stride(quality) as u64;
        let update_this_frame =
            update_stride != 0 && (self.frame == 1 || self.frame.is_multiple_of(update_stride));
        if update_this_frame && matches!(self.demo_mode, DemoMode::Canvas) && self.is_fps_effect() {
            self.apply_fps_movement(update_stride.min(u64::from(u8::MAX)) as u8);
        }
        let spin_update_stride = if update_stride == 0 {
            0
        } else {
            update_stride.saturating_mul(2).max(1)
        };
        let spin_update_this_frame = spin_update_stride != 0
            && (self.frame == 1 || self.frame.is_multiple_of(spin_update_stride));

        let (matrix_width, matrix_height) = match quality {
            FxQuality::Full => (80, 60),
            FxQuality::Reduced => (60, 45),
            FxQuality::Minimal => (45, 30),
            FxQuality::Off => (0, 0),
        };
        let (fire_width, fire_height) = match quality {
            FxQuality::Full => (80, 50),
            FxQuality::Reduced => (60, 36),
            FxQuality::Minimal => (40, 28),
            FxQuality::Off => (0, 0),
        };
        let (reaction_width, reaction_height) = match quality {
            FxQuality::Full => (100, 60),
            FxQuality::Reduced => (72, 45),
            FxQuality::Minimal => (50, 30),
            FxQuality::Off => (0, 0),
        };
        let (spin_width, spin_height) = match quality {
            FxQuality::Full => (60, 40),
            FxQuality::Reduced => (45, 30),
            FxQuality::Minimal => (30, 20),
            FxQuality::Off => (0, 0),
        };
        let fractal_iters = match quality {
            FxQuality::Full => 80,
            FxQuality::Reduced => 60,
            FxQuality::Minimal => 40,
            FxQuality::Off => 0,
        };
        self.mandelbrot.max_iter = fractal_iters;
        self.julia.max_iter = fractal_iters;

        // Update only the active effect to avoid heavy background work.
        match self.effect {
            EffectType::Shape3D => {
                if update_this_frame {
                    self.shape3d.update();
                }
            }
            EffectType::Particles => {
                if update_this_frame {
                    self.particles.update_with_quality(quality);
                }
            }
            EffectType::Matrix => {
                if matrix_width > 0
                    && (!self.matrix.initialized || self.matrix.width != matrix_width)
                {
                    self.matrix.init(matrix_width);
                }
                if update_this_frame && matrix_width > 0 && matrix_height > 0 {
                    self.matrix.update(matrix_height);
                }
            }
            EffectType::Tunnel => {
                if update_this_frame {
                    self.tunnel.update();
                }
            }
            EffectType::Fire => {
                if fire_width > 0
                    && fire_height > 0
                    && (!self.fire.initialized
                        || self.fire.width != fire_width
                        || self.fire.height != fire_height)
                {
                    self.fire.init(fire_width, fire_height);
                }
                if update_this_frame && fire_width > 0 && fire_height > 0 {
                    self.fire.update();
                }
            }
            EffectType::ReactionDiffusion => {
                if reaction_width > 0
                    && reaction_height > 0
                    && (!self.reaction_diffusion.initialized
                        || self.reaction_diffusion.width != reaction_width
                        || self.reaction_diffusion.height != reaction_height)
                {
                    self.reaction_diffusion
                        .init(reaction_width, reaction_height);
                }
                if update_this_frame && reaction_width > 0 && reaction_height > 0 {
                    let iterations = match quality {
                        FxQuality::Full => {
                            if self.frame.is_multiple_of(2) {
                                4
                            } else {
                                6
                            }
                        }
                        FxQuality::Reduced => 3,
                        FxQuality::Minimal => 2,
                        FxQuality::Off => 0,
                    };
                    for _ in 0..iterations {
                        self.reaction_diffusion.update();
                    }
                }
            }
            EffectType::StrangeAttractor => {
                if update_this_frame {
                    self.attractor.update();
                }
            }
            EffectType::Mandelbrot => {
                if update_this_frame {
                    self.mandelbrot.update();
                }
            }
            EffectType::Lissajous => {
                if update_this_frame {
                    self.lissajous.update();
                }
            }
            EffectType::FlowField => {
                if update_this_frame {
                    self.flow_field.update_with_quality(quality);
                }
            }
            EffectType::Julia => {
                if update_this_frame {
                    self.julia.update();
                }
            }
            EffectType::WaveInterference => {
                if update_this_frame {
                    self.wave_interference.update();
                }
            }
            EffectType::Spiral => {
                if update_this_frame {
                    self.spiral.update();
                }
            }
            EffectType::SpinLattice => {
                if spin_width > 0
                    && spin_height > 0
                    && (!self.spin_lattice.initialized
                        || self.spin_lattice.width != spin_width
                        || self.spin_lattice.height != spin_height)
                {
                    self.spin_lattice.init(spin_width, spin_height);
                }
                if spin_update_this_frame && spin_width > 0 && spin_height > 0 {
                    self.spin_lattice.update();
                }
            }
            EffectType::ThreeJsModel => {
                if update_this_frame {
                    self.with_three_model_mut(ThreeJsModelState::update);
                }
            }
            EffectType::DoomE1M1 => {
                if update_this_frame {
                    let fps_dt = (1.0 / 60.0) * update_stride.max(1) as f64;
                    self.with_doom_mut(|doom| doom.update_dt(fps_dt));
                }
            }
            EffectType::QuakeE1M1 => {
                if update_this_frame {
                    let fps_dt = (1.0 / 60.0) * update_stride.max(1) as f64;
                    self.with_quake_mut(|quake| quake.update_dt(fps_dt));
                }
            }
            EffectType::Metaballs | EffectType::Plasma => {}
        }

        // Update text effects only when the text demo is visible (bd-2b82).
        if matches!(self.demo_mode, DemoMode::TextEffects) {
            self.text_effects_mut().tick();
        }

        // Update transition overlay animation
        self.transition.tick();
    }

    fn keybindings(&self) -> Vec<HelpEntry> {
        match self.demo_mode {
            DemoMode::Canvas => {
                if self.is_fps_effect() {
                    vec![
                        HelpEntry {
                            key: "WASD/↑↓",
                            action: "Move / strafe",
                        },
                        HelpEntry {
                            key: "←/→/Mouse",
                            action: "Turn / look",
                        },
                        HelpEntry {
                            key: "I/K/Wheel",
                            action: "Look pitch",
                        },
                        HelpEntry {
                            key: "Space",
                            action: "Jump",
                        },
                        HelpEntry {
                            key: "F / Click",
                            action: "Fire weapon",
                        },
                        HelpEntry {
                            key: "1-3 / e",
                            action: "Switch / cycle weapon",
                        },
                        HelpEntry {
                            key: "m",
                            action: "Toggle minimap",
                        },
                        HelpEntry {
                            key: "b",
                            action: "Cycle render mode",
                        },
                        HelpEntry {
                            key: "r / n / x",
                            action: "Reset / noclip / run",
                        },
                        HelpEntry {
                            key: "[ / ]",
                            action: "Switch effect",
                        },
                    ]
                } else {
                    vec![
                        HelpEntry {
                            key: "Space/→",
                            action: "Next effect",
                        },
                        HelpEntry {
                            key: "←",
                            action: "Prev effect",
                        },
                        HelpEntry {
                            key: "p",
                            action: "Cycle options",
                        },
                        HelpEntry {
                            key: "t",
                            action: "Text Effects mode",
                        },
                    ]
                }
            }
            DemoMode::TextEffects => {
                vec![
                    HelpEntry {
                        key: "1-6",
                        action: "Switch tab",
                    },
                    HelpEntry {
                        key: "Space/→",
                        action: "Next effect",
                    },
                    HelpEntry {
                        key: "←",
                        action: "Prev effect",
                    },
                    HelpEntry {
                        key: "e",
                        action: "Cycle easing",
                    },
                    HelpEntry {
                        key: "c",
                        action: "Combos tab",
                    },
                    HelpEntry {
                        key: "t",
                        action: "Canvas mode",
                    },
                ]
            }
        }
    }

    fn consumes_key(&self, key: char) -> bool {
        match self.demo_mode {
            DemoMode::TextEffects => matches!(key, '1'..='6'),
            DemoMode::Canvas => {
                self.is_fps_effect()
                    && matches!(
                        key,
                        '0'..='9'
                            | 'a'
                            | 'A'
                            | 'b'
                            | 'B'
                            | 'e'
                            | 'E'
                            | 'f'
                            | 'F'
                            | 'g'
                            | 'G'
                            | 'H'
                            | 'i'
                            | 'I'
                            | 'j'
                            | 'J'
                            | 'k'
                            | 'K'
                            | 'l'
                            | 'L'
                            | 'm'
                            | 'M'
                            | 'n'
                            | 'N'
                            | 'r'
                            | 'R'
                            | 't'
                            | 'x'
                            | 'X'
                    )
            }
        }
    }

    fn title(&self) -> &'static str {
        "Visual Effects"
    }

    fn tab_label(&self) -> &'static str {
        "VFX"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ftui_render::frame::Frame;
    use ftui_render::grapheme_pool::GraphemePool;

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn painter_buffer_reused_at_stable_size() {
        let mut screen = VisualEffectsScreen::default();
        screen.effect = EffectType::Shape3D;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 20, &mut pool);
        let area = Rect::new(0, 0, 60, 20);

        screen.view(&mut frame, area);
        let len1 = screen.painter.borrow().buffer_len();
        screen.view(&mut frame, area);
        let len2 = screen.painter.borrow().buffer_len();

        assert_eq!(len1, len2);
    }

    #[test]
    #[allow(clippy::field_reassign_with_default)]
    fn painter_buffer_grows_only_on_resize() {
        let mut screen = VisualEffectsScreen::default();
        screen.effect = EffectType::Shape3D;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 40, &mut pool);

        let small = Rect::new(0, 0, 30, 12);
        screen.view(&mut frame, small);
        let len_small = screen.painter.borrow().buffer_len();

        let large = Rect::new(0, 0, 80, 40);
        screen.view(&mut frame, large);
        let len_large = screen.painter.borrow().buffer_len();
        assert!(len_large >= len_small);

        let smaller = Rect::new(0, 0, 20, 8);
        screen.view(&mut frame, smaller);
        let len_after = screen.painter.borrow().buffer_len();
        assert_eq!(len_after, len_large);
    }

    #[test]
    fn effect_seed_is_stable() {
        let seed_a = effect_seed(EffectType::Metaballs);
        let seed_b = effect_seed(EffectType::Metaballs);
        assert_eq!(seed_a, seed_b);
        assert_ne!(seed_a, effect_seed(EffectType::QuakeE1M1));
    }

    #[test]
    fn heavy_ui_state_is_lazy_initialized() {
        let mut screen = VisualEffectsScreen::default();
        assert!(screen.text_effects.get().is_none());
        assert!(screen.markdown_text.get().is_none());
        assert!(screen.markdown_panel_cache.borrow().is_none());
        assert!(screen.metaballs_adapter.get().is_none());
        assert!(screen.plasma_adapter.get().is_none());

        // Text-effects state initializes when text-effects mode first renders.
        screen.demo_mode = DemoMode::TextEffects;
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 80, 24));
        assert!(screen.text_effects.get().is_some());
        assert!(screen.markdown_text.get().is_none());
        assert!(screen.markdown_panel_cache.borrow().is_none());
        assert!(screen.metaballs_adapter.get().is_none());
        assert!(screen.plasma_adapter.get().is_none());

        // Markdown overlay initializes when canvas overlay is first rendered.
        screen.demo_mode = DemoMode::Canvas;
        screen.effect = EffectType::Metaballs;
        screen.view(&mut frame, Rect::new(0, 0, 80, 24));
        assert!(screen.markdown_text.get().is_some());
        assert!(screen.markdown_panel_cache.borrow().is_some());
        assert!(screen.metaballs_adapter.get().is_some());
        assert!(screen.plasma_adapter.get().is_none());

        screen.effect = EffectType::Plasma;
        screen.view(&mut frame, Rect::new(0, 0, 80, 24));
        assert!(screen.plasma_adapter.get().is_some());
    }

    /// `.23.22`: the Presets tab is the real `TextPreset` library (it used to
    /// be three hand-rolled stand-ins): every preset is listed with its own
    /// name and description and renders through `StyledText::preset`.
    #[test]
    fn presets_tab_shows_every_text_preset() {
        let mut screen = VisualEffectsScreen {
            demo_mode: DemoMode::TextEffects,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();
        let area = Rect::new(0, 0, 100, 30);
        {
            let mut frame = Frame::new(100, 30, &mut pool);
            screen.view(&mut frame, area);
        }
        assert_eq!(
            TextEffectsTab::Presets.effect_count(),
            TextPreset::all().count()
        );
        let mut names = std::collections::HashSet::new();
        for (idx, preset) in TextPreset::all().enumerate() {
            let demo = screen.text_effects_mut();
            demo.tab = TextEffectsTab::Presets;
            demo.effect_idx = idx;
            // Late enough for the Typewriter reveal and fades to finish.
            demo.time = 10.0;
            assert_eq!(demo.current_effect_name(), preset.name());
            assert_eq!(demo.current_effect_description(), preset.description());
            assert!(names.insert(preset.name()), "duplicate preset name");

            let mut frame = Frame::new(100, 30, &mut pool);
            screen.view(&mut frame, area);
            let rows: Vec<String> = (0..30)
                .map(|y| {
                    (0..100)
                        .map(|x| {
                            frame
                                .buffer
                                .get(x, y)
                                .and_then(|cell| cell.content.as_char())
                                .unwrap_or(' ')
                        })
                        .collect()
                })
                .collect();
            assert!(
                rows.iter().any(|row| row.contains(preset.name())),
                "{} is not shown on the Presets tab",
                preset.name()
            );
        }
    }

    // =========================================================================
    // bd-3vbf.27 Unit Tests for Visual Effects Polish
    // =========================================================================

    /// Verify metaballs renders without panicking and produces visible output.
    #[test]
    fn metaballs_render() {
        let screen = VisualEffectsScreen {
            effect: EffectType::Metaballs,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        let area = Rect::new(0, 0, 80, 24);

        // Should not panic
        screen.view(&mut frame, area);

        // Should have rendered something (not all cells empty)
        let has_content = (0..area.height).any(|y| {
            (0..area.width).any(|x| {
                frame
                    .buffer
                    .get(area.x + x, area.y + y)
                    .map(|c| c.content.as_char() != Some(' '))
                    .unwrap_or(false)
            })
        });
        assert!(has_content, "Metaballs should render visible content");
    }

    /// Verify Doom renders visible output (not a blank screen).
    #[test]
    fn doom_render_visible() {
        let screen = VisualEffectsScreen {
            effect: EffectType::DoomE1M1,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        let area = Rect::new(0, 0, 80, 24);

        screen.view(&mut frame, area);

        let has_content = (0..area.height).any(|y| {
            (0..area.width).any(|x| {
                frame
                    .buffer
                    .get(area.x + x, area.y + y)
                    .map(|c| c.content.as_char() != Some(' '))
                    .unwrap_or(false)
            })
        });
        assert!(has_content, "Doom should render visible content");
    }

    /// Verify Quake renders visible output (not a blank screen).
    #[test]
    fn quake_render_visible() {
        let screen = VisualEffectsScreen {
            effect: EffectType::QuakeE1M1,
            ..Default::default()
        };
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(80, 24, &mut pool);
        let area = Rect::new(0, 0, 80, 24);

        screen.view(&mut frame, area);

        let has_content = (0..area.height).any(|y| {
            (0..area.width).any(|x| {
                frame
                    .buffer
                    .get(area.x + x, area.y + y)
                    .map(|c| c.content.as_char() != Some(' '))
                    .unwrap_or(false)
            })
        });
        assert!(has_content, "Quake should render visible content");
    }

    fn rgb_tuple(color: PackedRgba) -> (u8, u8, u8) {
        (color.r(), color.g(), color.b())
    }

    /// Quake jump should return to ground.
    #[test]
    fn quake_jump_returns_to_ground() {
        let mut quake = QuakeE1M1State::default();
        let start_z = quake.engine.player.pos[2];
        quake.jump();
        assert!(!quake.engine.player.on_ground);
        // Run physics for a few seconds to let player land
        for _ in 0..300 {
            quake.update();
        }
        assert!(quake.engine.player.on_ground);
        assert!(
            (quake.engine.player.pos[2] - start_z).abs() <= 2.0,
            "Player didn't land near start: {} vs {}",
            quake.engine.player.pos[2],
            start_z
        );
    }

    /// Quake collision should prevent stepping outside the map.
    #[test]
    fn quake_collision_blocks_wall_crossing() {
        let mut quake = QuakeE1M1State::default();
        let start_pos = quake.engine.player.pos;
        // Walk in one direction for many steps - should be blocked by walls
        for _ in 0..500 {
            quake.move_forward(3.0);
            quake.update();
        }
        let dx = quake.engine.player.pos[0] - start_pos[0];
        let dy = quake.engine.player.pos[1] - start_pos[1];
        let dist = (dx * dx + dy * dy).sqrt();
        // Bounded above: walls hold. Bounded below: the walls are not holding
        // the player in place. An upper bound alone also passes when nothing
        // moves at all, which is exactly how a frozen camera hides.
        assert!(
            dist < 2000.0,
            "Player escaped map: moved {dist} units from start"
        );
        assert!(
            dist > 50.0,
            "Player never left the spawn point: moved {dist} units in 500 steps"
        );
    }

    /// Palette swatches should stay aligned to Doom/Quake expectations.
    #[test]
    fn doom_quake_palette_swatches() {
        assert_eq!(rgb_tuple(palette_doom_wall(0)), (96, 66, 44));
        assert_eq!(rgb_tuple(palette_doom_wall(4)), (118, 118, 118));
        assert_eq!(rgb_tuple(palette_doom_wall(5)), (170, 170, 170));

        assert_eq!(rgb_tuple(palette_quake_floor(0.0)), (86, 72, 58));
        assert_eq!(rgb_tuple(palette_quake_floor(1.0)), (128, 108, 88));
        assert_eq!(rgb_tuple(palette_quake_ceiling(0.0)), (70, 76, 92));
        assert_eq!(rgb_tuple(palette_quake_ceiling(1.0)), (110, 118, 136));
        assert_eq!(rgb_tuple(palette_quake_stone(0.0)), (78, 70, 60));
        assert_eq!(rgb_tuple(palette_quake_stone(1.0)), (126, 116, 104));
    }

    /// Verify effect transitions work without panicking.
    #[test]
    fn effect_transitions_smoothly() {
        let mut screen = VisualEffectsScreen::default();
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(60, 20, &mut pool);
        let area = Rect::new(0, 0, 60, 20);

        // Cycle through all effects
        for _ in 0..EffectType::ALL.len() * 2 {
            screen.view(&mut frame, area);
            screen.effect = screen.effect.next();
        }

        // Cycle backwards
        for _ in 0..EffectType::ALL.len() {
            screen.view(&mut frame, area);
            screen.effect = screen.effect.prev();
        }
        // Should complete without panicking
    }

    /// Verify all effects handle resize gracefully (including edge cases).
    #[test]
    fn effects_handle_resize() {
        let mut screen = VisualEffectsScreen::default();
        let mut pool = GraphemePool::new();

        // Test each effect with various sizes
        for effect in EffectType::ALL {
            screen.effect = *effect;

            // Normal size
            let mut frame = Frame::new(80, 24, &mut pool);
            screen.view(&mut frame, Rect::new(0, 0, 80, 24));

            // Very small
            let mut frame = Frame::new(10, 5, &mut pool);
            screen.view(&mut frame, Rect::new(0, 0, 10, 5));

            // Minimum size (1x1)
            let mut frame = Frame::new(1, 1, &mut pool);
            screen.view(&mut frame, Rect::new(0, 0, 1, 1));

            // Large size
            let mut frame = Frame::new(200, 60, &mut pool);
            screen.view(&mut frame, Rect::new(0, 0, 200, 60));
        }
        // All effects should handle all sizes without panicking
    }

    /// Verify 3D shapes has the expected star count (300+ per bd-3vbf.27).
    #[test]
    fn shape3d_has_dense_starfield() {
        let state = Shape3DState::default();
        assert!(
            state.stars.len() >= 300,
            "3D shapes should have 300+ stars, got {}",
            state.stars.len()
        );
    }

    /// Verify particle trails are longer (12+ per bd-3vbf.27).
    #[test]
    fn particles_have_longer_trails() {
        let mut state = ParticleState::default();
        // Add a particle and update it many times to fill trail
        state.particles.push(Particle {
            x: 0.5,
            y: 0.5,
            vx: 0.01,
            vy: -0.01,
            life: 1.0,
            max_life: 1.0,
            hue: 0.5,
            is_rocket: false,
            trail: Vec::new(),
        });

        // Update many times to fill trail
        for _ in 0..20 {
            state.update_with_quality(FxQuality::Full);
        }

        // Check that some particle has a long trail
        let max_trail = state
            .particles
            .iter()
            .map(|p| p.trail.len())
            .max()
            .unwrap_or(0);
        assert!(
            max_trail >= 12,
            "Particles should have trails of 12+ points, got {}",
            max_trail
        );
    }

    #[test]
    fn shape3d_thick_line_handles_extreme_coordinates() {
        let mut painter = Painter::new(32, 16, Mode::Braille);
        let state = Shape3DState::default();

        state.draw_thick_line(
            &mut painter,
            i32::MAX,
            i32::MIN,
            i32::MIN,
            i32::MAX,
            -1.0,
            PackedRgba::rgb(255, 255, 255),
            FxQuality::Full,
        );
    }

    #[test]
    fn particles_glow_handles_extreme_projected_coordinates() {
        let mut painter = Painter::new(32, 16, Mode::Braille);
        let mut state = ParticleState::default();
        state.particles.push(Particle {
            x: 1.0e30,
            y: -1.0e30,
            vx: 0.0,
            vy: 0.0,
            life: 1.0,
            max_life: 1.0,
            hue: 0.3,
            is_rocket: false,
            trail: Vec::new(),
        });

        state.render(&mut painter, u16::MAX, u16::MAX);
    }

    #[test]
    fn consumes_key_does_not_swallow_a11y_toggle_in_text_effects_mode() {
        let mut screen = VisualEffectsScreen {
            effect: EffectType::DoomE1M1,
            demo_mode: DemoMode::Canvas,
            ..Default::default()
        };
        assert!(screen.consumes_key('a'));
        assert!(screen.consumes_key('A'));
        assert!(screen.consumes_key('1'));
        assert!(screen.consumes_key('H'));
        assert!(screen.consumes_key('L'));

        screen.effect = EffectType::Plasma;
        assert!(!screen.consumes_key('a'));
        assert!(!screen.consumes_key('1'));

        screen.demo_mode = DemoMode::TextEffects;
        assert!(!screen.consumes_key('A'));
        assert!(!screen.consumes_key('a'));
        assert!(screen.consumes_key('1'));
    }

    #[test]
    fn fps_controls_prevent_whip_turns_hover_hijack_and_unify_weapons() {
        for effect in [EffectType::DoomE1M1, EffectType::QuakeE1M1] {
            let mut screen = VisualEffectsScreen {
                effect,
                deterministic_mode: true,
                ..Default::default()
            };

            // Hovering the mouse (Moved) must NEVER turn the camera.
            let yaw_before = match effect {
                EffectType::DoomE1M1 => screen.with_doom_mut(|d| d.engine.player.angle),
                EffectType::QuakeE1M1 => screen.with_quake_mut(|q| q.engine.player.yaw),
                _ => 0.0,
            };
            let _ = screen.update(&Event::Mouse(ftui_core::event::MouseEvent::new(
                MouseEventKind::Moved,
                40,
                12,
            )));
            let _ = screen.update(&Event::Mouse(ftui_core::event::MouseEvent::new(
                MouseEventKind::Moved,
                80,
                12,
            )));
            let yaw_after_hover = match effect {
                EffectType::DoomE1M1 => screen.with_doom_mut(|d| d.engine.player.angle),
                EffectType::QuakeE1M1 => screen.with_quake_mut(|q| q.engine.player.yaw),
                _ => 0.0,
            };
            assert!(
                (yaw_after_hover - yaw_before).abs() < 1e-5,
                "{effect:?} hover Moved must not turn camera"
            );

            // Single tap Right must turn a crisp ~5.4° step (NOT a 55° whip-turn across 16 ticks!).
            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Right)));
            for t in 1..=20 {
                screen.tick(t);
            }
            let yaw_after_tap = match effect {
                EffectType::DoomE1M1 => screen.with_doom_mut(|d| d.engine.player.angle),
                EffectType::QuakeE1M1 => screen.with_quake_mut(|q| q.engine.player.yaw),
                _ => 0.0,
            };
            let mut delta = (yaw_after_tap - yaw_before).abs();
            if delta > std::f32::consts::PI {
                delta = std::f32::consts::TAU - delta;
            }
            assert!(
                delta > 0.05 && delta < 0.20,
                "{effect:?} single Right tap should turn ~0.095 rad, got {delta:.3} rad"
            );

            // Keys 1/2/3 switch weapons in BOTH Doom and Quake; 'b' cycles render mode; 't' stays in Canvas.
            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('3'))));
            let weapon = match effect {
                EffectType::DoomE1M1 => screen.with_doom_mut(|d| d.engine.weapon),
                EffectType::QuakeE1M1 => screen.with_quake_mut(|q| q.engine.weapon),
                _ => 0,
            };
            assert_eq!(weapon, 2, "{effect:?} key '3' should select weapon slot 2");

            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('b'))));
            assert_eq!(screen.fps_render_mode, Mode::Block);

            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('t'))));
            assert_eq!(
                screen.demo_mode,
                DemoMode::Canvas,
                "{effect:?} stray 't' must not kick player into TextEffects"
            );
        }

        // Proportional ultrawide viewport clamping preserves aspect ratio.
        let (w, h) = fps_scaled_resolution(FxQuality::Full, 480, 120).expect("valid");
        assert_eq!(w, 320);
        assert_eq!(h, 80);
    }

    #[test]
    fn doom_and_quake_render_colorful_halfblock_with_controls_and_auto_release() {
        for effect in [EffectType::DoomE1M1, EffectType::QuakeE1M1] {
            let mut screen = VisualEffectsScreen {
                effect,
                ..Default::default()
            };
            assert_eq!(screen.fps_render_mode, Mode::HalfBlock);

            let mut pool = GraphemePool::new();
            let mut frame = Frame::new(100, 32, &mut pool);
            let area = Rect::new(0, 0, 100, 32);
            screen.view(&mut frame, area);

            let mut distinct_colors = std::collections::HashSet::new();
            let mut filled_cells = 0usize;
            for y in 1..31u16 {
                for x in 0..100u16 {
                    if let Some(cell) = frame.buffer.get(x, y)
                        && (cell.content.as_char() != Some(' ') || cell.bg.a() > 0)
                    {
                        filled_cells += 1;
                        distinct_colors.insert((cell.fg.r(), cell.fg.g(), cell.fg.b()));
                        distinct_colors.insert((cell.bg.r(), cell.bg.g(), cell.bg.b()));
                    }
                }
            }
            assert!(
                filled_cells > 2000,
                "{effect:?} should fill the HalfBlock viewport solidly (got {filled_cells} cells)"
            );
            assert!(
                distinct_colors.len() >= 15,
                "{effect:?} should render richly textured multi-color geometry (got {} distinct colors)",
                distinct_colors.len()
            );

            // Pressing Left/Right turns in-game instead of switching away from the FPS effect.
            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Right)));
            screen.tick(1);
            assert_eq!(screen.effect, effect);

            // Non-Kitty hold TTL auto-releases latched movement instead of running forever.
            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('w'))));
            assert!(screen.fps_input.forward);
            for t in 2..=30 {
                screen.tick(t);
            }
            assert!(
                !screen.fps_input.forward,
                "{effect:?} movement must auto-release on terminals without KeyEventKind::Release"
            );

            // Bracket switches effects cleanly.
            let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char(']'))));
            assert_ne!(screen.effect, effect);
        }
    }

    #[test]
    fn fps_mouse_arming_focus_clear_and_non_kitty_reverse_guards() {
        use ftui_core::event::MouseEvent;

        let mut screen = VisualEffectsScreen::default();
        assert!(screen.set_effect_by_name("doom"));
        let mut pool = GraphemePool::new();
        let mut frame = Frame::new(100, 30, &mut pool);
        screen.view(&mut frame, Rect::new(0, 0, 100, 30));

        // 1. Unarmed Up(Left) must NOT fire Doom weapon.
        let ammo_before = screen.with_doom_mut(|d| d.engine.ammo);
        let _ = screen.update(&Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            50,
            15,
        )));
        assert_eq!(screen.with_doom_mut(|d| d.engine.ammo), ammo_before);

        // 2. Click on header row (y=0, outside canvas) must NOT fire.
        let _ = screen.update(&Event::Mouse(MouseEvent::new(
            MouseEventKind::Down(MouseButton::Left),
            50,
            0,
        )));
        let _ = screen.update(&Event::Mouse(MouseEvent::new(
            MouseEventKind::Up(MouseButton::Left),
            50,
            0,
        )));
        assert_eq!(screen.with_doom_mut(|d| d.engine.ammo), ammo_before);

        // 3. Non-Kitty W -> S clears W immediately (no opposite-key freeze).
        let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('w'))));
        let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('s'))));
        assert!(!screen.fps_input.forward && screen.fps_input.back);

        // 4. Switching effect or losing focus preserves seen_key_release and clears held keys.
        let _ = screen.update(&Event::Key(
            KeyEvent::new(KeyCode::Char('s')).with_kind(KeyEventKind::Release),
        ));
        assert!(screen.fps_input.seen_key_release);
        let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char('w'))));
        let _ = screen.update(&Event::Focus(false));
        assert!(!screen.fps_input.forward);
        assert!(screen.fps_input.seen_key_release);
        let _ = screen.update(&Event::Key(KeyEvent::new(KeyCode::Char(']'))));
        assert!(screen.fps_input.seen_key_release);
    }
}
