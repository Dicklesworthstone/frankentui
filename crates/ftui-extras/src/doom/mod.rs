//! Doom engine for FrankenTUI.
//!
//! A pure-Rust BSP renderer implementing the core Doom rendering algorithm,
//! designed to run as a terminal visual effect. Renders into a framebuffer
//! that is blitted to a Painter for terminal output.
//!
//! # Architecture
//! ```text
//! WAD file → DoomMap → BSP Traversal → Column Renderer → Framebuffer → Painter
//! ```
//!
//! # Phase 1: BSP Renderer + Movement
//! - WAD parsing and map loading
//! - BSP front-to-back wall rendering (solid colors)
//! - Perspective-correct wall projection
//! - Distance-based lighting (COLORMAP fog)
//! - Player movement with collision detection
//! - Sky/floor gradients

#![forbid(unsafe_code)]

pub mod bsp;
pub mod constants;
pub mod framebuffer;
pub mod geometry;
pub mod map;
pub mod palette;
pub mod player;
pub mod renderer;
pub mod tables;
pub mod wad;
pub mod wad_types;

use ftui_render::cell::PackedRgba;

use crate::canvas::Painter;

use self::constants::*;
use self::framebuffer::DoomFramebuffer;
use self::map::DoomMap;
use self::palette::DoomPalette;
use self::player::Player;
use self::renderer::{DoomRenderer, DynamicLight, RenderStats, SpriteKind, SpriteRenderItem};
use self::wad::WadFile;

/// Runtime interactive sprite entity (barrels, pickups, lamps, demon targets).
#[derive(Debug, Clone)]
struct DoomEntity {
    x: f32,
    y: f32,
    z: f32,
    kind: SpriteKind,
    hp: i32,
    alive: bool,
    hit_flash: f32,
    explosion: f32,
    light: u8,
    anim_phase: f32,
    attack_timer: f32,
    attack_cooldown: f32,
    alerted: bool,
    fuse_delay: f32,
}

/// Active flying monster projectile (e.g. Imp plasma fireball).
#[derive(Debug, Clone, Copy)]
struct DoomProjectile {
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
    life: f32,
    damage: i32,
}

/// Brief wall/impact hitscan spark puff.
#[derive(Debug, Clone, Copy)]
struct DoomPuff {
    x: f32,
    y: f32,
    z: f32,
    age: f32,
}

/// The main Doom engine, encapsulating all state.
#[derive(Debug)]
pub struct DoomEngine {
    /// Parsed map data.
    map: Option<DoomMap>,
    /// Player state.
    pub player: Player,
    /// Palette and colormaps.
    palette: DoomPalette,
    /// Renderer state.
    renderer: DoomRenderer,
    /// Framebuffer for intermediate rendering.
    framebuffer: DoomFramebuffer,
    /// Game clock accumulator for fixed-rate game ticks.
    tick_accumulator: f64,
    /// Frame counter.
    pub frame: u64,
    /// Total elapsed time.
    pub time: f64,
    /// Muzzle flash intensity (0.0-1.0).
    pub fire_flash: f32,
    /// Weapon recoil kick animation (0.0-1.0).
    pub weapon_recoil: f32,
    /// Weapon fire rate cooldown in seconds.
    fire_cooldown: f32,
    /// Weapon pump / rotary barrel spin animation phase.
    weapon_anim: f32,
    /// Active weapon slot (0 = Pistol, 1 = Shotgun, 2 = Chaingun).
    pub weapon: u8,
    /// Current ammo count.
    pub ammo: i32,
    /// Defeated targets / detonated barrels counter.
    pub kills: u32,
    /// Total enemy targets in current map.
    pub total_enemies: u32,
    /// Brief crosshair hit-confirmation flash (0.0-1.0).
    pub hit_marker: f32,
    /// Classic Doom red pain screen tint (0.0-1.0).
    pub pain_flash: f32,
    /// Classic Doom gold pickup screen tint (0.0-1.0).
    pub pickup_flash: f32,
    /// Toxic green nukage hazard tint (0.0-1.0).
    pub nukage_flash: f32,
    /// Timer for periodic nukage floor damage.
    nukage_tick: f32,
    /// Auto-respawn timer after death (0.0 when alive).
    dead_timer: f32,
    /// Whether the player has reached the E1M1 exit chamber.
    pub exit_reached: bool,
    /// Desired normalized forward/back input applied at fixed 35 Hz ticks.
    wish_fwd: f32,
    /// Desired normalized strafe input applied at fixed 35 Hz ticks.
    wish_strafe: f32,
    /// Whether attract-mode auto-pilot demo patrol is currently driving the camera.
    attract_mode: bool,
    /// Current waypoint index for attract-mode patrol.
    attract_wp: usize,
    /// Cooldown between attract-mode demo shots.
    attract_fire_cd: f32,
    /// Watchdog timer to advance attract waypoint if motion stalls.
    attract_stuck_timer: f32,
    /// Last sampled player position for attract stuck detection.
    attract_last_pos: (f32, f32),
    /// Live runtime entities spawned from map things.
    entities: Vec<DoomEntity>,
    /// Active flying projectiles.
    projectiles: Vec<DoomProjectile>,
    /// Brief bullet impact sparks.
    puffs: Vec<DoomPuff>,
    /// Reusable sprite submission buffer.
    sprite_buf: Vec<SpriteRenderItem>,
    /// Reusable dynamic point-light submission buffer.
    light_buf: Vec<DynamicLight>,
    /// Whether the E1M1 procedural map is loaded (for respawn/reset).
    loaded_e1m1: bool,
    /// Show minimap overlay.
    pub show_minimap: bool,
    /// Show performance overlay.
    pub show_perf: bool,
    /// Show crosshair.
    pub show_crosshair: bool,
    /// Use original palette colors.
    pub original_palette: bool,
    /// Frame cap enabled.
    pub vsync: bool,
    /// Show HUD info.
    pub show_hud: bool,
    /// Cached render stats from last frame.
    pub last_stats: RenderStats,
    /// Framebuffer resolution width.
    fb_width: u32,
    /// Framebuffer resolution height.
    fb_height: u32,
}

impl DoomEngine {
    /// Create a new Doom engine (no map loaded).
    pub fn new() -> Self {
        let fb_width = SCREENWIDTH;
        let fb_height = SCREENHEIGHT;

        Self {
            map: None,
            player: Player::default(),
            palette: DoomPalette::default(),
            renderer: DoomRenderer::new(fb_width, fb_height),
            framebuffer: DoomFramebuffer::new(fb_width, fb_height),
            tick_accumulator: 0.0,
            frame: 0,
            time: 0.0,
            fire_flash: 0.0,
            weapon_recoil: 0.0,
            fire_cooldown: 0.0,
            weapon_anim: 0.0,
            weapon: 1, // Iconic Doom Shotgun
            ammo: 50,
            kills: 0,
            total_enemies: 0,
            hit_marker: 0.0,
            pain_flash: 0.0,
            pickup_flash: 0.0,
            nukage_flash: 0.0,
            nukage_tick: 0.0,
            dead_timer: 0.0,
            exit_reached: false,
            wish_fwd: 0.0,
            wish_strafe: 0.0,
            attract_mode: false,
            attract_wp: 0,
            attract_fire_cd: 1.5,
            attract_stuck_timer: 0.0,
            attract_last_pos: (0.0, 0.0),
            entities: Vec::new(),
            projectiles: Vec::new(),
            puffs: Vec::new(),
            sprite_buf: Vec::new(),
            light_buf: Vec::new(),
            loaded_e1m1: false,
            show_minimap: false,
            show_perf: false,
            show_crosshair: true,
            original_palette: false,
            vsync: true,
            show_hud: true,
            last_stats: RenderStats::default(),
            fb_width,
            fb_height,
        }
    }

    /// Reset all transient run/combat/timer state to clean spawn defaults.
    fn reset_run_state(&mut self) {
        self.player.pitch = 0.0;
        self.player.health = 100;
        self.player.armor = 50;
        self.weapon = 1; // Iconic Doom Shotgun
        self.ammo = 50;
        self.kills = 0;
        self.tick_accumulator = 0.0;
        self.fire_flash = 0.0;
        self.weapon_recoil = 0.0;
        self.fire_cooldown = 0.0;
        self.weapon_anim = 0.0;
        self.hit_marker = 0.0;
        self.pain_flash = 0.0;
        self.pickup_flash = 0.0;
        self.nukage_flash = 0.0;
        self.nukage_tick = 0.0;
        self.dead_timer = 0.0;
        self.exit_reached = false;
        self.wish_fwd = 0.0;
        self.wish_strafe = 0.0;
        self.attract_wp = 0;
        self.attract_fire_cd = 1.5;
        self.attract_stuck_timer = 0.0;
        self.attract_last_pos = (self.player.x, self.player.y);
        self.projectiles.clear();
        self.puffs.clear();
    }

    /// Load a map from WAD data.
    pub fn load_wad(&mut self, wad_data: Vec<u8>, map_name: &str) -> Result<(), String> {
        let wad = WadFile::parse(wad_data).map_err(|e| e.to_string())?;

        // Load palette if available
        if let Ok(colors) = wad.parse_playpal() {
            let colormaps = wad.parse_colormap().unwrap_or_default();
            self.palette = DoomPalette::from_wad(colors, colormaps);
        }

        let map = DoomMap::load(&wad, map_name).map_err(|e| e.to_string())?;

        // Find player start
        if let Some((x, y, angle)) = map.player_start() {
            self.player.spawn(x, y, angle);
            if let Some(sec) = map.point_sector(x, y) {
                self.player.floor_z = sec.floor_height;
                self.player.view_z = sec.floor_height + PLAYER_VIEW_HEIGHT;
            }
        }

        self.reset_run_state();
        self.spawn_entities_from_map(&map);
        self.map = Some(map);
        self.loaded_e1m1 = false;
        Ok(())
    }

    /// Load the 4-sector procedural test map.
    pub fn load_test_map(&mut self) {
        let map = generate_test_map();
        self.player.spawn(0.0, 0.0, 0.0);
        self.player.floor_z = 0.0;
        self.player.view_z = PLAYER_VIEW_HEIGHT;
        self.reset_run_state();
        self.spawn_entities_from_map(&map);
        self.map = Some(map);
        self.loaded_e1m1 = false;
    }

    /// Load the rich 10-sector Doom E1M1 Hangar-inspired procedural BSP level.
    pub fn load_e1m1_map(&mut self) {
        let map = generate_e1m1_map();
        let (sx, sy, sa) = map.player_start().unwrap_or((0.0, 0.0, 0.0));
        self.player.spawn(sx, sy, sa);
        let floor_z = map.point_sector(sx, sy).map_or(0.0, |s| s.floor_height);
        self.player.floor_z = floor_z;
        self.player.view_z = floor_z + PLAYER_VIEW_HEIGHT;
        self.reset_run_state();
        self.spawn_entities_from_map(&map);
        self.map = Some(map);
        self.loaded_e1m1 = true;
    }

    /// Reset the current map, player position, ammo, and targets.
    ///
    /// Preserves an already-loaded WAD or procedural map by respawning the
    /// player and resetting entities on it; falls back to generating the
    /// default procedural map only if no map is currently loaded.
    pub fn reset(&mut self) {
        if let Some(map) = self.map.take() {
            let (sx, sy, sa) = map.player_start().unwrap_or((0.0, 0.0, 0.0));
            self.player.spawn(sx, sy, sa);
            let floor_z = map.point_sector(sx, sy).map_or(0.0, |s| s.floor_height);
            self.player.floor_z = floor_z;
            self.player.view_z = floor_z + PLAYER_VIEW_HEIGHT;
            self.reset_run_state();
            self.spawn_entities_from_map(&map);
            self.map = Some(map);
        } else if self.loaded_e1m1 {
            self.load_e1m1_map();
        } else {
            self.load_test_map();
        }
    }

    /// Enable or disable live attract-mode demo patrol.
    pub fn set_attract_mode(&mut self, enabled: bool) {
        self.attract_mode = enabled;
        if !enabled {
            self.wish_fwd = 0.0;
            self.wish_strafe = 0.0;
        }
    }

    /// Whether attract-mode demo patrol is currently active.
    pub const fn is_attract_mode(&self) -> bool {
        self.attract_mode
    }

    /// Hand control from attract mode directly to the player.
    pub fn engage_player_control(&mut self) {
        if self.attract_mode {
            self.attract_mode = false;
            self.wish_fwd = 0.0;
            self.wish_strafe = 0.0;
        }
    }

    /// Set continuous normalized desired movement `(-1.0..=1.0)` applied inside
    /// the fixed 35 Hz Doom physics tick so walk/run speed is framerate-independent.
    pub fn set_wish_move(&mut self, forward: f32, strafe: f32) {
        self.wish_fwd = forward.clamp(-1.0, 1.0);
        self.wish_strafe = strafe.clamp(-1.0, 1.0);
    }

    /// Populate interactive sprite entities from map `things`.
    fn spawn_entities_from_map(&mut self, map: &DoomMap) {
        self.entities.clear();
        self.projectiles.clear();
        self.puffs.clear();
        let mut enemies = 0u32;
        for (i, thing) in map.things.iter().enumerate() {
            let (kind, hp) = match thing.thing_type {
                2035 => (SpriteKind::Barrel, 20),
                3001 => {
                    enemies += 1;
                    (SpriteKind::Imp, 60)
                }
                3004 => {
                    enemies += 1;
                    (SpriteKind::Trooper, 40)
                }
                2018 => (SpriteKind::Armor, 1),
                2011 | 2012 => (SpriteKind::Medkit, 1),
                2028 => (SpriteKind::TechLamp, 999),
                _ => continue,
            };
            let (z, light) = map.point_sector(thing.x, thing.y).map_or((0.0, 180), |s| {
                (s.floor_height, s.light_level.min(255) as u8)
            });
            self.entities.push(DoomEntity {
                x: thing.x,
                y: thing.y,
                z,
                kind,
                hp,
                alive: true,
                hit_flash: 0.0,
                explosion: 0.0,
                light,
                anim_phase: i as f32 * 1.1,
                attack_timer: 0.0,
                attack_cooldown: 1.4 + (i % 4) as f32 * 0.45,
                alerted: false,
                fuse_delay: 0.0,
            });
        }
        self.total_enemies = enemies;
    }

    /// Set internal framebuffer resolution (clamped to safe bounds).
    pub fn set_resolution(&mut self, width: u32, height: u32) {
        self.fb_width = width.clamp(16, 640);
        self.fb_height = height.clamp(12, 400);
    }

    /// Set physical pixel aspect ratio for perspective vertical projection.
    pub fn set_pixel_aspect(&mut self, aspect: f32) {
        self.renderer.set_pixel_aspect(aspect);
    }

    /// Update the engine with the given delta time in seconds.
    pub fn update(&mut self, dt: f64) {
        let dt = dt.clamp(0.0, 0.25);
        self.time += dt;
        let dt_f = dt as f32;

        // Handle death countdown -> auto-respawn
        if self.dead_timer > 0.0 {
            self.dead_timer = (self.dead_timer - dt_f).max(0.0);
            self.pain_flash = (self.pain_flash + dt_f * 0.5).min(0.85);
            if self.dead_timer == 0.0 {
                let was_attract = self.attract_mode;
                self.reset();
                self.attract_mode = was_attract;
            }
            return;
        }

        // Optional live attract-mode demo patrol (drives camera + occasional combat)
        if self.attract_mode && self.loaded_e1m1 {
            self.step_attract_mode(dt_f);
        }

        // Accumulate time for fixed-rate game ticks (capped to prevent catchup spirals)
        self.tick_accumulator += dt;
        let mut ticks = 0u8;
        while self.tick_accumulator >= DOOM_TICK_SECS && ticks < 8 {
            self.tick_accumulator -= DOOM_TICK_SECS;
            self.game_tick();
            ticks += 1;
        }
        if ticks == 8 {
            self.tick_accumulator = self.tick_accumulator.min(DOOM_TICK_SECS);
        }

        if self.fire_flash > 0.0 {
            self.fire_flash = (self.fire_flash - dt_f * 8.5).max(0.0);
        }
        if self.weapon_recoil > 0.0 {
            self.weapon_recoil = (self.weapon_recoil - dt_f * 5.2).max(0.0);
        }
        if self.fire_cooldown > 0.0 {
            self.fire_cooldown = (self.fire_cooldown - dt_f).max(0.0);
        }
        if self.weapon_anim > 0.0 {
            self.weapon_anim = (self.weapon_anim - dt_f * 2.8).max(0.0);
        }
        if self.hit_marker > 0.0 {
            self.hit_marker = (self.hit_marker - dt_f * 4.5).max(0.0);
        }
        if self.pain_flash > 0.0 {
            self.pain_flash = (self.pain_flash - dt_f * 2.2).max(0.0);
        }
        if self.pickup_flash > 0.0 {
            self.pickup_flash = (self.pickup_flash - dt_f * 2.8).max(0.0);
        }
        if self.nukage_flash > 0.0 {
            self.nukage_flash = (self.nukage_flash - dt_f * 2.0).max(0.0);
        }

        // Sector specials: damaging nukage slime (special == 5) and exit chamber (special == 11)
        let sector_special = self
            .map
            .as_ref()
            .and_then(|map| map.point_sector(self.player.x, self.player.y))
            .map(|sec| sec.special);
        if let Some(special) = sector_special {
            if special == 5 && self.player.on_ground && !self.player.noclip {
                self.nukage_flash = self.nukage_flash.max(0.35);
                self.nukage_tick += dt_f;
                if self.nukage_tick >= 0.75 {
                    self.nukage_tick = 0.0;
                    self.apply_player_damage(5);
                }
            } else {
                self.nukage_tick = 0.0;
            }
            if special == 11 {
                self.exit_reached = true;
            }
        }

        // Decay bullet puffs
        for puff in &mut self.puffs {
            puff.age += dt_f * 4.2;
        }
        self.puffs.retain(|p| p.age < 1.0);

        // Step flying enemy projectiles (Imp fireballs)
        self.step_projectiles(dt_f);

        // Step entity AI, delayed barrel chain-detonations, flashes, explosions, and pickups
        self.step_entities(dt_f);
    }

    /// Apply damage to the player with classic 50% green-armor absorption and pain flash.
    fn apply_player_damage(&mut self, amount: i32) {
        if amount <= 0 || self.player.god_mode || self.attract_mode || self.dead_timer > 0.0 {
            return;
        }
        let absorbed = (amount / 2).min(self.player.armor);
        self.player.armor -= absorbed;
        let remaining = (amount - absorbed).max(1);
        self.player.health = (self.player.health - remaining).max(0);
        self.pain_flash = (self.pain_flash + 0.55).min(0.9);
        if self.player.health == 0 {
            self.dead_timer = 1.6;
        }
    }

    /// Drive a scenic live Doom demo loop until the player touches any control.
    fn step_attract_mode(&mut self, dt_f: f32) {
        // Waypoint circuit: Hangar -> East Stair -> Bridge -> West Hangar -> North Courtyard -> Hangar
        const WAYPOINTS: [(f32, f32); 6] = [
            (150.0, 0.0),
            (460.0, 0.0),
            (740.0, 0.0),
            (440.0, -30.0),
            (0.0, 40.0),
            (0.0, 290.0),
        ];

        // Watchdog: advance waypoint if position hasn't progressed significantly.
        let moved = ((self.player.x - self.attract_last_pos.0).powi(2)
            + (self.player.y - self.attract_last_pos.1).powi(2))
        .sqrt();
        if moved > 12.0 {
            self.attract_last_pos = (self.player.x, self.player.y);
            self.attract_stuck_timer = 0.0;
        } else {
            self.attract_stuck_timer += dt_f;
            if self.attract_stuck_timer > 4.0 {
                self.attract_wp = (self.attract_wp + 1) % WAYPOINTS.len();
                self.attract_stuck_timer = 0.0;
                self.attract_last_pos = (self.player.x, self.player.y);
            }
        }

        let (wx, wy) = WAYPOINTS[self.attract_wp % WAYPOINTS.len()];
        let dx = wx - self.player.x;
        let dy = wy - self.player.y;
        let dist = (dx * dx + dy * dy).sqrt();
        if dist < 44.0 {
            self.attract_wp = (self.attract_wp + 1) % WAYPOINTS.len();
            self.attract_stuck_timer = 0.0;
        }

        let cos_a = self.player.angle.cos();
        let sin_a = self.player.angle.sin();
        let eye_z = self.player.view_z;

        // Check for a live enemy or barrel directly blocking the path with clear LOS.
        let mut blocking_threat: Option<(f32, f32, f32)> = None;
        for e in &self.entities {
            if !e.alive
                || !matches!(
                    e.kind,
                    SpriteKind::Imp | SpriteKind::Trooper | SpriteKind::Barrel
                )
            {
                continue;
            }
            let edx = e.x - self.player.x;
            let edy = e.y - self.player.y;
            let fwd = edx * cos_a + edy * sin_a;
            let side = (-edx * sin_a + edy * cos_a).abs();
            // Only hold ground for threats genuinely in our path (enemies or near barrels).
            let max_side = if matches!(e.kind, SpriteKind::Barrel) {
                22.0
            } else {
                44.0
            };
            if fwd <= 10.0 || fwd >= 125.0 || side >= max_side {
                continue;
            }
            let horiz = (edx * edx + edy * edy).sqrt().max(1.0);
            let target_z = e.z + 24.0;
            let has_los = self.map.as_ref().is_none_or(|m| {
                raycast_wall_3d(
                    m,
                    self.player.x,
                    self.player.y,
                    eye_z,
                    edx / horiz,
                    edy / horiz,
                    (target_z - eye_z) / horiz,
                ) > horiz - 12.0
            });
            if has_los && blocking_threat.is_none_or(|(best_d, _, _)| horiz < best_d) {
                blocking_threat = Some((horiz, e.x, e.y));
            }
        }

        let (aim_dx, aim_dy) = if let Some((_, tx, ty)) = blocking_threat {
            (tx - self.player.x, ty - self.player.y)
        } else {
            (dx, dy)
        };
        let desired_angle = aim_dy.atan2(aim_dx).rem_euclid(std::f32::consts::TAU);
        let mut diff = desired_angle - self.player.angle;
        if diff > std::f32::consts::PI {
            diff -= std::f32::consts::TAU;
        } else if diff < -std::f32::consts::PI {
            diff += std::f32::consts::TAU;
        }
        let turn_rate = if blocking_threat.is_some() { 3.2 } else { 1.8 };
        let turn_step = diff.clamp(-turn_rate * dt_f, turn_rate * dt_f);
        self.player
            .look(turn_step, -self.player.pitch * (dt_f * 4.0).min(1.0));

        self.wish_fwd = if blocking_threat.is_some() {
            0.0
        } else if diff.abs() < 0.65 {
            0.55
        } else {
            0.18
        };
        self.wish_strafe = 0.0;

        // Recompute facing after turning and fire when a visible target is inside hit cone.
        let cos_a = self.player.angle.cos();
        let sin_a = self.player.angle.sin();
        self.attract_fire_cd = (self.attract_fire_cd - dt_f).max(0.0);
        if self.attract_fire_cd <= 0.0 {
            let has_target = self.entities.iter().any(|e| {
                if !e.alive
                    || !matches!(
                        e.kind,
                        SpriteKind::Imp | SpriteKind::Trooper | SpriteKind::Barrel
                    )
                {
                    return false;
                }
                let edx = e.x - self.player.x;
                let edy = e.y - self.player.y;
                let fwd = edx * cos_a + edy * sin_a;
                let side = (-edx * sin_a + edy * cos_a).abs();
                let hit_half_w = (fwd * 0.11).max(18.0);
                if fwd <= 10.0 || fwd >= 380.0 || side > hit_half_w {
                    return false;
                }
                let horiz = (edx * edx + edy * edy).sqrt().max(1.0);
                let target_z = e.z + 24.0;
                self.map.as_ref().is_none_or(|m| {
                    raycast_wall_3d(
                        m,
                        self.player.x,
                        self.player.y,
                        eye_z,
                        edx / horiz,
                        edy / horiz,
                        (target_z - eye_z) / horiz,
                    ) > horiz - 12.0
                })
            });
            if has_target {
                self.fire();
                self.attract_fire_cd = 1.25;
            }
        }
    }

    /// Advance flying enemy fireballs against walls and the player with swept occlusion.
    fn step_projectiles(&mut self, dt_f: f32) {
        let mut damage_to_player = 0i32;
        let px = self.player.x;
        let py = self.player.y;
        let pz_mid = self.player.view_z - 12.0;

        let mut i = 0;
        while i < self.projectiles.len() {
            let mut p = self.projectiles[i];
            p.life -= dt_f;
            let nx = p.x + p.vx * dt_f;
            let ny = p.y + p.vy * dt_f;
            let nz = p.z + p.vz * dt_f;
            let seg_dx = nx - p.x;
            let seg_dy = ny - p.y;
            let seg_len = (seg_dx * seg_dx + seg_dy * seg_dy).sqrt();

            let wall_d = if seg_len > 1e-4 {
                self.map.as_ref().map_or(f32::MAX, |m| {
                    raycast_wall_3d(
                        m,
                        p.x,
                        p.y,
                        p.z,
                        seg_dx / seg_len,
                        seg_dy / seg_len,
                        (nz - p.z) / seg_len,
                    )
                })
            } else {
                f32::MAX
            };
            let hit_wall = wall_d <= seg_len + 6.0;

            // Swept segment-vs-cylinder test bounded strictly before any intervening wall.
            let player_hit_pos = if seg_len > 1e-4 {
                let dir_x = seg_dx / seg_len;
                let dir_y = seg_dy / seg_len;
                let dir_z = (nz - p.z) / seg_len;
                let max_t = seg_len.min(wall_d.max(0.0));
                let proj = ((px - p.x) * dir_x + (py - p.y) * dir_y).clamp(0.0, max_t);
                let cx = p.x + dir_x * proj;
                let cy = p.y + dir_y * proj;
                let cz = p.z + dir_z * proj;
                (proj < wall_d
                    && (cx - px) * (cx - px) + (cy - py) * (cy - py) < 24.0 * 24.0
                    && (cz - pz_mid).abs() < 34.0)
                    .then_some((cx, cy, cz))
            } else {
                let pdx = nx - px;
                let pdy = ny - py;
                (pdx * pdx + pdy * pdy < 24.0 * 24.0 && (nz - pz_mid).abs() < 34.0)
                    .then_some((nx, ny, nz))
            };

            if let Some((hx, hy, hz)) = player_hit_pos {
                damage_to_player += p.damage;
                self.puffs.push(DoomPuff {
                    x: hx,
                    y: hy,
                    z: hz,
                    age: 0.0,
                });
                self.projectiles.swap_remove(i);
            } else if hit_wall || p.life <= 0.0 {
                let impact_t = if seg_len > 1e-4 {
                    (wall_d - 4.0).clamp(0.0, seg_len) / seg_len
                } else {
                    0.0
                };
                self.puffs.push(DoomPuff {
                    x: p.x + seg_dx * impact_t,
                    y: p.y + seg_dy * impact_t,
                    z: p.z + (nz - p.z) * impact_t,
                    age: 0.0,
                });
                self.projectiles.swap_remove(i);
            } else {
                p.x = nx;
                p.y = ny;
                p.z = nz;
                self.projectiles[i] = p;
                i += 1;
            }
        }
        if damage_to_player > 0 {
            self.apply_player_damage(damage_to_player);
        }
    }

    /// Advance entity AI, pickups, flashes, and barrel chain-detonations.
    fn step_entities(&mut self, dt_f: f32) {
        let px = self.player.x;
        let py = self.player.y;
        let pz = self.player.view_z;
        let mut pending_detonations: Vec<usize> = Vec::new();
        let mut trooper_damage = 0i32;

        for idx in 0..self.entities.len() {
            let ent = &mut self.entities[idx];
            if ent.hit_flash > 0.0 {
                ent.hit_flash = (ent.hit_flash - dt_f * 6.0).max(0.0);
            }
            if ent.attack_timer > 0.0 {
                ent.attack_timer = (ent.attack_timer - dt_f).max(0.0);
            }
            if ent.explosion > 0.0 {
                ent.explosion += dt_f * 2.8;
                if ent.explosion >= 1.0 {
                    ent.explosion = 0.0;
                }
            }
            // Staggered barrel chain-reaction fuse
            if ent.alive && ent.fuse_delay > 0.0 {
                ent.fuse_delay -= dt_f;
                if ent.fuse_delay <= 0.0 {
                    pending_detonations.push(idx);
                }
                continue;
            }
            if !ent.alive {
                continue;
            }

            // Pickups: only consume when player actually needs health/armor
            if matches!(ent.kind, SpriteKind::Armor | SpriteKind::Medkit) {
                let dx = ent.x - px;
                let dy = ent.y - py;
                if dx * dx + dy * dy < 32.0 * 32.0 {
                    let consumed = match ent.kind {
                        SpriteKind::Armor if self.player.armor < 200 => {
                            self.player.armor = (self.player.armor + 50).min(200);
                            true
                        }
                        SpriteKind::Medkit if self.player.health < 200 => {
                            self.player.health = (self.player.health + 25).min(200);
                            true
                        }
                        _ => false,
                    };
                    if consumed {
                        self.pickup_flash = 0.65;
                        ent.alive = false;
                    }
                }
                continue;
            }

            // Active Demon AI (Imp & Trooper)
            if matches!(ent.kind, SpriteKind::Imp | SpriteKind::Trooper) {
                let dx = px - ent.x;
                let dy = py - ent.y;
                let dist = (dx * dx + dy * dy).sqrt().max(1e-3);
                let has_los = dist < 560.0
                    && self.map.as_ref().is_some_and(|m| {
                        let wall_d = raycast_wall_3d(
                            m,
                            ent.x,
                            ent.y,
                            ent.z + 32.0,
                            dx / dist,
                            dy / dist,
                            ((pz - 6.0) - (ent.z + 32.0)) / dist,
                        );
                        wall_d + 8.0 >= dist
                    });

                if has_los {
                    ent.alerted = true;
                }
                if !ent.alerted {
                    // Subtle idle sway even before spotting player
                    ent.anim_phase += dt_f * 1.4;
                    continue;
                }

                // Walk toward comfortable combat range while respecting walls
                let desired_min = match ent.kind {
                    SpriteKind::Imp => 120.0,
                    _ => 150.0,
                };
                if dist > desired_min {
                    let move_speed = match ent.kind {
                        SpriteKind::Imp => 58.0,
                        _ => 48.0,
                    };
                    let step = move_speed * dt_f;
                    let nx = ent.x + (dx / dist) * step;
                    let ny = ent.y + (dy / dist) * step;
                    if let Some(map) = &self.map
                        && let Some(sec) = map.point_sector(nx, ny)
                        && (sec.floor_height - ent.z).abs() <= PLAYER_STEP_HEIGHT
                        && !entity_collides_wall(map, nx, ny, ent.z)
                    {
                        ent.x = nx;
                        ent.y = ny;
                        ent.z = sec.floor_height;
                        ent.light = sec.light_level.min(255) as u8;
                        ent.anim_phase += dt_f * 6.5;
                    }
                } else {
                    ent.anim_phase += dt_f * 2.5;
                }

                // Attack logic when in line of sight
                ent.attack_cooldown -= dt_f;
                if has_los && ent.attack_cooldown <= 0.0 && dist < 480.0 {
                    ent.attack_timer = 0.35;
                    match ent.kind {
                        SpriteKind::Imp => {
                            ent.attack_cooldown = 2.3;
                            let speed = 220.0;
                            let start_z = ent.z + 34.0;
                            let dz = (pz - 10.0) - start_z;
                            let inv = 1.0 / (dist * dist + dz * dz).sqrt().max(1.0);
                            self.projectiles.push(DoomProjectile {
                                x: ent.x + (dx / dist) * 18.0,
                                y: ent.y + (dy / dist) * 18.0,
                                z: start_z,
                                vx: dx * inv * speed,
                                vy: dy * inv * speed,
                                vz: dz * inv * speed,
                                life: 3.0,
                                damage: 12,
                            });
                        }
                        SpriteKind::Trooper => {
                            ent.attack_cooldown = 1.9;
                            // Deterministic hit chance falling off with distance
                            let phase_hash = ((self.time * 13.0) as u32 ^ idx as u32) & 3;
                            if dist < 240.0 || phase_hash == 0 {
                                trooper_damage += 6;
                            }
                        }
                        _ => {}
                    }
                }
            }
        }

        if trooper_damage > 0 {
            self.apply_player_damage(trooper_damage);
        }
        for idx in pending_detonations {
            self.detonate_barrel(idx);
        }
    }

    /// Detonate a barrel with wall-occluded splash damage and chain-reaction fuses.
    fn detonate_barrel(&mut self, idx: usize) {
        if idx >= self.entities.len() || !self.entities[idx].alive {
            return;
        }
        self.entities[idx].alive = false;
        self.entities[idx].fuse_delay = 0.0;
        self.entities[idx].explosion = 0.05;
        let (bx, by, bz) = (
            self.entities[idx].x,
            self.entities[idx].y,
            self.entities[idx].z + 20.0,
        );

        let has_clear_blast = |map: Option<&DoomMap>, tx: f32, ty: f32, tz: f32| -> bool {
            let dx = tx - bx;
            let dy = ty - by;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < 1e-2 {
                return true;
            }
            map.is_none_or(|m| {
                raycast_wall_3d(m, bx, by, bz, dx / dist, dy / dist, (tz - bz) / dist) + 8.0 >= dist
            })
        };

        // Splash damage to nearby enemies AND staggered fuse on nearby barrels
        for i in 0..self.entities.len() {
            if i == idx || !self.entities[i].alive {
                continue;
            }
            let (ox, oy, oz, okind) = (
                self.entities[i].x,
                self.entities[i].y,
                self.entities[i].z + 24.0,
                self.entities[i].kind,
            );
            let dist_sq = (ox - bx).powi(2) + (oy - by).powi(2);
            if dist_sq >= 150.0 * 150.0 || !has_clear_blast(self.map.as_ref(), ox, oy, oz) {
                continue;
            }
            match okind {
                SpriteKind::Imp | SpriteKind::Trooper => {
                    self.entities[i].hp -= 90;
                    self.entities[i].hit_flash = 1.0;
                    self.entities[i].alerted = true;
                    if self.entities[i].hp <= 0 {
                        self.entities[i].alive = false;
                        self.kills += 1;
                    }
                }
                SpriteKind::Barrel if self.entities[i].fuse_delay <= 0.0 => {
                    self.entities[i].fuse_delay = 0.14;
                    self.entities[i].hit_flash = 1.0;
                }
                _ => {}
            }
        }

        // Player blast damage + knockback
        let pdx = self.player.x - bx;
        let pdy = self.player.y - by;
        let pdist = (pdx * pdx + pdy * pdy).sqrt();
        if pdist < 130.0
            && has_clear_blast(
                self.map.as_ref(),
                self.player.x,
                self.player.y,
                self.player.view_z - 12.0,
            )
        {
            let falloff = (1.0 - pdist / 130.0).clamp(0.0, 1.0);
            self.apply_player_damage((28.0 * falloff) as i32);
            if pdist > 1.0 {
                let push = 6.0 * falloff;
                self.player.mom_x += (pdx / pdist) * push;
                self.player.mom_y += (pdy / pdist) * push;
            }
        }
    }

    /// Run one game tick (35 Hz).
    fn game_tick(&mut self) {
        // Apply continuous wish-movement cleanly at exact 35 Hz (walk ~290 u/s, run ~560 u/s)
        let has_fwd = self.wish_fwd.abs() > 1e-4;
        let has_strafe = self.wish_strafe.abs() > 1e-4;
        if has_fwd || has_strafe {
            let mag = (self.wish_fwd * self.wish_fwd + self.wish_strafe * self.wish_strafe)
                .sqrt()
                .max(1.0);
            let nf = self.wish_fwd / mag;
            let ns = self.wish_strafe / mag;
            if has_fwd {
                self.player.move_forward(nf * 0.27);
            }
            if has_strafe {
                self.player.strafe(ns * 0.29);
            }
        } else if self.player.on_ground {
            // Crisp stopping brake when no movement input is active (no ice-skating)
            self.player.mom_x *= 0.80;
            self.player.mom_y *= 0.80;
        }

        // Split borrow: take map out temporarily to avoid &self + &mut self.player conflict
        if let Some(map) = self.map.take() {
            self.player.tick(&map);
            self.map = Some(map);
        }
    }

    /// Render the current frame to a Painter.
    pub fn render(&mut self, painter: &mut Painter, pw: u16, ph: u16, stride: usize) {
        self.render_inner(painter, pw, ph, stride, true, true);
    }

    /// Render the current frame respecting the active [`ftui_render::budget::DegradationLevel`].
    ///
    /// - `Full`: full resolution with dynamic lighting and screen tints.
    /// - `SimpleBorders`: halves raster density (`stride * 2`) while preserving shading.
    /// - `NoStyling`: halves raster density and skips dynamic lighting and screen tints.
    /// - `EssentialOnly` / `Skeleton` / `SkipFrame`: skips 3D rasterization completely.
    pub fn render_with_degradation(
        &mut self,
        painter: &mut Painter,
        pw: u16,
        ph: u16,
        stride: usize,
        degradation: ftui_render::budget::DegradationLevel,
    ) {
        if !degradation.render_decorative() {
            return;
        }
        let effective_stride = if degradation.use_unicode_borders() {
            stride.max(1)
        } else {
            stride.max(1).saturating_mul(2)
        };
        let allow_styling = degradation.apply_styling();
        self.render_inner(
            painter,
            pw,
            ph,
            effective_stride,
            allow_styling,
            allow_styling,
        );
    }

    fn render_inner(
        &mut self,
        painter: &mut Painter,
        _pw: u16,
        _ph: u16,
        stride: usize,
        allow_lights: bool,
        allow_tints: bool,
    ) {
        // Ensure framebuffer matches desired resolution (scaled down by stride
        // under degraded modes so coarse rasterization also reduces raycast work).
        let stride_u32 = (stride.max(1) as u32).min(4);
        let target_w = (self.fb_width / stride_u32)
            .max(32)
            .min(self.fb_width.max(1));
        let target_h = (self.fb_height / stride_u32)
            .max(24)
            .min(self.fb_height.max(1));
        if self.framebuffer.width != target_w || self.framebuffer.height != target_h {
            self.framebuffer.resize(target_w, target_h);
            self.renderer.resize(target_w, target_h);
        }

        // Render the scene
        if let Some(map) = self.map.take() {
            self.sprite_buf.clear();
            self.light_buf.clear();

            for ent in &self.entities {
                // Submit dynamic point lights for lamps and active barrel explosions
                if allow_lights && ent.alive && matches!(ent.kind, SpriteKind::TechLamp) {
                    self.light_buf.push(DynamicLight {
                        x: ent.x,
                        y: ent.y,
                        r: 0.22,
                        g: 0.34,
                        b: 0.42,
                        radius: 220.0,
                    });
                }
                if allow_lights && ent.explosion > 0.0 {
                    let s = (1.0 - ent.explosion) * 1.1;
                    self.light_buf.push(DynamicLight {
                        x: ent.x,
                        y: ent.y,
                        r: 0.95 * s,
                        g: 0.48 * s,
                        b: 0.12 * s,
                        radius: 280.0,
                    });
                }

                if !ent.alive
                    && ent.explosion <= 0.0
                    && matches!(
                        ent.kind,
                        SpriteKind::Barrel | SpriteKind::Armor | SpriteKind::Medkit
                    )
                {
                    continue;
                }
                self.sprite_buf.push(SpriteRenderItem {
                    x: ent.x,
                    y: ent.y,
                    z: ent.z,
                    kind: ent.kind,
                    alive: ent.alive,
                    hit_flash: ent.hit_flash,
                    explosion: ent.explosion,
                    light: ent.light,
                    anim_phase: ent.anim_phase,
                    attacking: ent.attack_timer > 0.0,
                });
            }

            // Submit flying fireballs + dynamic orange fireball lights
            for p in &self.projectiles {
                self.sprite_buf.push(SpriteRenderItem {
                    x: p.x,
                    y: p.y,
                    z: p.z - 9.0,
                    kind: SpriteKind::Fireball,
                    alive: true,
                    hit_flash: 0.0,
                    explosion: 0.0,
                    light: 255,
                    anim_phase: 0.0,
                    attacking: false,
                });
                if allow_lights {
                    self.light_buf.push(DynamicLight {
                        x: p.x,
                        y: p.y,
                        r: 0.80,
                        g: 0.36,
                        b: 0.08,
                        radius: 190.0,
                    });
                }
            }

            // Submit brief bullet impact sparks
            for puff in &self.puffs {
                self.sprite_buf.push(SpriteRenderItem {
                    x: puff.x,
                    y: puff.y,
                    z: puff.z - 7.0,
                    kind: SpriteKind::BulletPuff,
                    alive: true,
                    hit_flash: 0.0,
                    explosion: puff.age,
                    light: 255,
                    anim_phase: 0.0,
                    attacking: false,
                });
            }

            self.renderer.render_scene(
                &mut self.framebuffer,
                &map,
                &self.player,
                &self.palette,
                self.time as f32,
                if allow_lights { self.fire_flash } else { 0.0 },
                &self.sprite_buf,
                &self.light_buf,
            );
            self.last_stats = self.renderer.stats.clone();
            self.map = Some(map);
        } else {
            // No map loaded: show test pattern
            self.render_no_map();
        }

        // Draw weapon first, then spiky muzzle flash IN FRONT of barrel tip
        let muzzle_anchor = self.draw_weapon();
        if self.fire_flash > 0.0
            && let Some((mx, my)) = muzzle_anchor
        {
            self.draw_muzzle_flash(mx, my);
        }

        // Classic Doom full-screen feedback tints (pain red, pickup gold, nukage green)
        if allow_tints {
            self.apply_screen_tints();
        }

        if self.show_crosshair {
            self.draw_crosshair();
        }
        if self.show_minimap {
            self.draw_minimap();
        }

        // Blit framebuffer to painter
        self.framebuffer.blit_to_painter(painter, stride);
        self.frame += 1;
    }

    /// Player movement controls.
    pub fn move_forward(&mut self, amount: f32) {
        self.player.move_forward(amount);
    }

    pub fn strafe(&mut self, amount: f32) {
        self.player.strafe(amount);
    }

    pub fn look(&mut self, yaw: f32, pitch: f32) {
        self.player.look(yaw, pitch);
    }

    pub fn jump(&mut self) {
        self.player.jump();
    }

    /// Select weapon slot (0 = Pistol, 1 = Shotgun, 2 = Chaingun).
    pub fn set_weapon(&mut self, slot: u8) {
        self.weapon = slot.min(2);
    }

    /// Human-readable active weapon name.
    pub fn weapon_name(&self) -> &'static str {
        match self.weapon {
            0 => "Pistol",
            1 => "Shotgun",
            _ => "Chaingun",
        }
    }

    /// Fire the active weapon with per-weapon cooldown and 3D wall-occluded hitscan.
    pub fn fire(&mut self) {
        if self.fire_cooldown > 0.0 || self.dead_timer > 0.0 {
            return;
        }
        self.fire_cooldown = match self.weapon {
            0 => 0.24,  // Pistol
            1 => 0.56,  // Pump Shotgun
            _ => 0.095, // Rapid Chaingun
        };
        self.fire_flash = 1.0;
        self.weapon_recoil = 1.0;
        self.weapon_anim = 1.0;
        if self.ammo <= 1 {
            self.ammo = 50;
        } else {
            self.ammo -= 1;
        }

        // 3D wall-occluded hitscan matching DoomRenderer's linear pitch shear
        // (`horizon_y = half_height + player_pitch * v_proj`).
        let cos_a = self.player.angle.cos();
        let sin_a = self.player.angle.sin();
        let pitch_slope = self.player.pitch;
        let eye_z = self.player.view_z;
        let wall_dist = self.map.as_ref().map_or(1000.0, |m| {
            raycast_wall_3d(
                m,
                self.player.x,
                self.player.y,
                eye_z,
                cos_a,
                sin_a,
                pitch_slope,
            )
        });

        let base_damage = match self.weapon {
            0 => 20,
            1 => 48,
            _ => 18,
        };
        let cone = match self.weapon {
            1 => 0.11, // Shotgun spread
            _ => 0.06,
        };

        let mut best_target: Option<(usize, f32)> = None;
        for (i, ent) in self.entities.iter().enumerate() {
            if !ent.alive
                || !matches!(
                    ent.kind,
                    SpriteKind::Barrel | SpriteKind::Imp | SpriteKind::Trooper
                )
            {
                continue;
            }
            let dx = ent.x - self.player.x;
            let dy = ent.y - self.player.y;
            let fwd = dx * cos_a + dy * sin_a;
            if fwd <= 8.0 || fwd >= wall_dist {
                continue;
            }
            let side = (-dx * sin_a + dy * cos_a).abs();
            // Vertical check with generous Doom auto-aim tolerance
            let ray_z = eye_z + fwd * pitch_slope;
            let ent_h = match ent.kind {
                SpriteKind::Barrel => 38.0,
                _ => 56.0,
            };
            let z_ok = ray_z >= ent.z - 28.0 && ray_z <= ent.z + ent_h + 28.0;
            if z_ok
                && side <= (fwd * cone).max(18.0)
                && best_target.is_none_or(|(_, best_d)| fwd < best_d)
            {
                best_target = Some((i, fwd));
            }
        }

        if let Some((idx, hit_dist)) = best_target {
            self.hit_marker = 1.0;
            // Shotgun distance falloff past 280u
            let damage = if self.weapon == 1 && hit_dist > 280.0 {
                let scale = (1.0 - (hit_dist - 280.0) / 700.0).clamp(0.45, 1.0);
                (base_damage as f32 * scale) as i32
            } else {
                base_damage
            };

            let (tx, ty, tz) = (
                self.entities[idx].x,
                self.entities[idx].y,
                self.entities[idx].z + 28.0,
            );
            self.puffs.push(DoomPuff {
                x: tx - cos_a * 8.0,
                y: ty - sin_a * 8.0,
                z: tz,
                age: 0.0,
            });

            self.entities[idx].hit_flash = 1.0;
            self.entities[idx].alerted = true;
            self.entities[idx].hp -= damage;
            if self.entities[idx].hp <= 0 {
                if matches!(self.entities[idx].kind, SpriteKind::Barrel) {
                    self.detonate_barrel(idx);
                } else {
                    self.entities[idx].alive = false;
                    self.kills += 1;
                }
            }
        } else if wall_dist < 980.0 {
            // Spawn visible spark puff on the wall we hit
            let hit_d = (wall_dist - 4.0).max(8.0);
            self.puffs.push(DoomPuff {
                x: self.player.x + cos_a * hit_d,
                y: self.player.y + sin_a * hit_d,
                z: eye_z + hit_d * pitch_slope,
                age: 0.0,
            });
        }
    }

    pub fn toggle_noclip(&mut self) {
        self.player.noclip = !self.player.noclip;
    }

    pub fn toggle_god_mode(&mut self) {
        self.player.god_mode = !self.player.god_mode;
    }

    pub fn toggle_run(&mut self) {
        self.player.running = !self.player.running;
    }

    /// Render a "no map loaded" test pattern.
    fn render_no_map(&mut self) {
        self.framebuffer.clear();
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;

        // Draw a simple raycaster-like test scene
        let cos_a = self.player.angle.cos();
        let sin_a = self.player.angle.sin();

        for x in 0..w {
            // Cast a ray for this column
            let screen_x = (x as f32 / w as f32) * 2.0 - 1.0;
            let ray_cos = cos_a - screen_x * sin_a * 0.5;
            let ray_sin = sin_a + screen_x * cos_a * 0.5;

            // Simple grid-based raycasting
            let mut dist = 0.0f32;
            let mut hit = false;
            let step = 2.0;

            for _ in 0..100 {
                dist += step;
                let mx = self.player.x + ray_cos * dist;
                let my = self.player.y + ray_sin * dist;

                // Check against a simple room
                let gx = (mx / 128.0).floor() as i32;
                let gy = (my / 128.0).floor() as i32;
                if !(-2..=2).contains(&gx) || !(-2..=2).contains(&gy) {
                    hit = true;
                    break;
                }
            }

            if hit {
                let corrected = dist * (screen_x * 0.5).cos();
                let wall_h = (128.0 / corrected * (h as f32 / 2.0)).min(h as f32);
                let top = ((h as f32 - wall_h) / 2.0) as u32;
                let bottom = ((h as f32 + wall_h) / 2.0) as u32;

                let light = (1.0 / (1.0 + dist / 300.0)).clamp(0.0, 1.0);
                let r = (160.0 * light) as u8;
                let g = (120.0 * light) as u8;
                let b = (80.0 * light) as u8;

                self.framebuffer
                    .draw_column(x, top, bottom, PackedRgba::rgb(r, g, b));

                // Sky
                for y in 0..top {
                    let sky_t = y as f32 / (h as f32 / 2.0);
                    let sr = (80.0 + 80.0 * sky_t) as u8;
                    let sg = (120.0 + 80.0 * sky_t) as u8;
                    let sb = (200.0 + 40.0 * sky_t.min(1.0)) as u8;
                    self.framebuffer
                        .set_pixel(x, y, PackedRgba::rgb(sr, sg, sb));
                }

                // Floor
                for y in bottom..h {
                    let floor_t = (y - bottom) as f32 / (h - bottom).max(1) as f32;
                    let fr = (70.0 + 50.0 * floor_t) as u8;
                    let fg = (60.0 + 40.0 * floor_t) as u8;
                    let fb_c = (50.0 + 30.0 * floor_t) as u8;
                    self.framebuffer
                        .set_pixel(x, y, PackedRgba::rgb(fr, fg, fb_c));
                }
            }
        }
    }

    /// Draw crosshair at screen center.
    fn draw_crosshair(&mut self) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 4 || h < 4 {
            return;
        }
        let cx = w / 2;
        let cy = h / 2;
        let color = if self.hit_marker > 0.05 {
            PackedRgba::rgb(255, 70, 50)
        } else {
            PackedRgba::rgb(255, 255, 255)
        };
        let size = 3u32.min(cx).min(cy);

        for i in 1..=size {
            self.framebuffer.set_pixel(cx.saturating_add(i), cy, color);
            self.framebuffer.set_pixel(cx.saturating_sub(i), cy, color);
            self.framebuffer.set_pixel(cx, cy.saturating_add(i), color);
            self.framebuffer.set_pixel(cx, cy.saturating_sub(i), color);
        }
    }

    /// Draw first-person Doom weapon viewmodel (Pistol / Shotgun / Chaingun) with
    /// idle sway, walk bob, recoil kick, shotgun pump-rack, and chaingun spin.
    /// Returns the barrel muzzle tip pixel coordinate `(mx, my)` for flash anchoring.
    fn draw_weapon(&mut self) -> Option<(u32, u32)> {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 24 || h < 18 {
            return None;
        }

        let gun_w = ((w as f32 * 0.24) as i32).clamp(10, 68);
        let gun_h = ((h as f32 * 0.30) as i32).clamp(8, 56);

        // Scale idle breathing, walk bob, and recoil relative to gun dimensions so
        // tall viewports never push the weapon or muzzle flash off-screen.
        let idle_x = ((self.time as f32 * 1.9).sin() * (gun_w as f32 * 0.025)) as i32;
        let idle_y = ((self.time as f32 * 3.1).cos() * (gun_h as f32 * 0.025)) as i32;
        let bob_x =
            (self.player.bob_phase.sin() * self.player.bob_amount * (gun_w as f32 * 0.11)) as i32;
        let bob_y = (self.player.bob_phase.cos().abs()
            * self.player.bob_amount
            * (gun_h as f32 * 0.10)) as i32;
        let recoil_y = (self.weapon_recoil * (gun_h as f32 * 0.32)) as i32;
        // Shotgun pump-rack tilts barrel slightly up/right mid-cycle
        let pump_wave = if self.weapon == 1 && self.weapon_anim > 0.0 && self.weapon_anim < 0.78 {
            ((self.weapon_anim / 0.78) * std::f32::consts::PI).sin()
        } else {
            0.0
        };
        let pump_x = (pump_wave * (gun_w as f32 * 0.13)) as i32;
        let pump_y = -(pump_wave * (gun_h as f32 * 0.13)) as i32;

        let cx = (w as i32 / 2) + bob_x + idle_x + pump_x;
        let base_y = h as i32 + bob_y + idle_y + recoil_y + pump_y;
        let top_y = base_y - gun_h;

        let light = (0.82 + self.fire_flash * 0.38).min(1.25);
        let shade = |r: u8, g: u8, b: u8| {
            PackedRgba::rgb(
                (r as f32 * light).min(255.0) as u8,
                (g as f32 * light).min(255.0) as u8,
                (b as f32 * light).min(255.0) as u8,
            )
        };

        let steel_hi = shade(168, 174, 188);
        let steel_mid = shade(106, 112, 126);
        let steel_dark = shade(46, 50, 58);
        let wood_hi = shade(162, 102, 56);
        let wood_dark = shade(98, 58, 32);
        let glove = shade(128, 94, 70);
        let spin_phase = if self.weapon == 2 {
            self.weapon_anim * 6.0 + self.fire_flash * 2.0
        } else {
            0.0
        };

        for dy in 0..gun_h {
            let py = top_y + dy;
            if py < 0 || py >= h as i32 {
                continue;
            }
            let v = dy as f32 / gun_h.max(1) as f32;
            let half_span = match self.weapon {
                0 => {
                    if v < 0.45 {
                        (gun_w as f32 * 0.22) as i32
                    } else {
                        (gun_w as f32 * (0.26 + (v - 0.45) * 0.45)) as i32
                    }
                }
                1 => {
                    if v < 0.38 {
                        (gun_w as f32 * (0.16 + v * 0.14)) as i32
                    } else if v < 0.72 {
                        (gun_w as f32 * (0.28 + (v - 0.38) * 0.35)) as i32
                    } else {
                        (gun_w as f32 * (0.40 + (v - 0.72) * 0.45)) as i32
                    }
                }
                _ => {
                    if v < 0.55 {
                        (gun_w as f32 * 0.46) as i32
                    } else {
                        (gun_w as f32 * 0.56) as i32
                    }
                }
            }
            .max(2);

            for dx in -half_span..=half_span {
                let px = cx + dx;
                if px < 0 || px >= w as i32 {
                    continue;
                }
                let u = dx as f32 / half_span.max(1) as f32;
                let color = match self.weapon {
                    0 => {
                        if v < 0.10 && u.abs() < 0.25 {
                            steel_hi
                        } else if v < 0.55 {
                            if u.abs() > 0.75 {
                                steel_dark
                            } else if u < 0.1 {
                                steel_hi
                            } else {
                                steel_mid
                            }
                        } else if u.abs() > 0.65 {
                            glove
                        } else {
                            wood_dark
                        }
                    }
                    1 => {
                        if v < 0.08 && u.abs() < 0.18 {
                            PackedRgba::rgb(245, 210, 96)
                        } else if v < 0.42 {
                            if u.abs() < 0.16 || u.abs() > 0.78 {
                                steel_dark
                            } else if u < 0.0 {
                                steel_hi
                            } else {
                                steel_mid
                            }
                        } else if v < 0.74 {
                            let rib = ((v * 20.0 + pump_wave * 4.0) as i32) & 1 == 0;
                            if u.abs() > 0.80 {
                                wood_dark
                            } else if rib {
                                wood_hi
                            } else {
                                wood_dark
                            }
                        } else if u.abs() < 0.45 {
                            steel_mid
                        } else {
                            glove
                        }
                    }
                    _ => {
                        // Chaingun rotary barrels visibly rotate during fire
                        let barrel_gap = ((u * 3.0 + spin_phase).rem_euclid(1.0)) < 0.24;
                        if v < 0.55 {
                            if barrel_gap {
                                steel_dark
                            } else if (v > 0.20 && v < 0.28) || (v > 0.44 && v < 0.52) {
                                steel_hi
                            } else {
                                steel_mid
                            }
                        } else if u.abs() > 0.75 {
                            steel_dark
                        } else {
                            steel_mid
                        }
                    }
                };
                self.framebuffer.set_pixel(px as u32, py as u32, color);
            }
        }

        Some((
            cx.clamp(0, w as i32 - 1) as u32,
            (top_y - 1).clamp(0, h as i32 - 1) as u32,
        ))
    }

    /// Draw spiky star-shaped muzzle flash anchored directly at the weapon barrel tip.
    fn draw_muzzle_flash(&mut self, mx: u32, my: u32) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 8 || h < 8 {
            return;
        }
        let intensity = self.fire_flash;
        let radius = ((w.min(h) as f32) * 0.20 * intensity).max(2.5);
        let rad_u = ((radius * 1.05).ceil() as u32).max(2);

        for y in my.saturating_sub(rad_u)..h.min(my.saturating_add(rad_u)) {
            for x in mx.saturating_sub(rad_u)..w.min(mx.saturating_add(rad_u)) {
                let dx = x as f32 - mx as f32;
                let dy = y as f32 - my as f32;
                let dist = (dx * dx + dy * dy).sqrt();
                let ang = dy.atan2(dx);
                // 6-pointed star burst silhouette like classic Doom muzzle sprites
                let star_r =
                    radius * (0.68 + 0.36 * (ang * 6.0 + self.time as f32 * 20.0).cos().abs());
                if dist < star_r {
                    let falloff = (1.0 - dist / star_r).powf(0.85);
                    let flash = falloff * intensity;
                    let existing = self.framebuffer.get_pixel(x, y);
                    let r = (existing.r() as f32 + 255.0 * flash).min(255.0) as u8;
                    let g = (existing.g() as f32 + 220.0 * flash).min(255.0) as u8;
                    let b = (existing.b() as f32 + 100.0 * flash).min(255.0) as u8;
                    self.framebuffer.set_pixel(x, y, PackedRgba::rgb(r, g, b));
                }
            }
        }
    }

    /// Apply classic Doom full-screen feedback tints (pain crimson, pickup gold, nukage green).
    fn apply_screen_tints(&mut self) {
        let pain = (self.pain_flash * 0.55).clamp(0.0, 0.65);
        let pickup = (self.pickup_flash * 0.35).clamp(0.0, 0.35);
        let rad = (self.nukage_flash * 0.28).clamp(0.0, 0.28);
        if pain < 0.01 && pickup < 0.01 && rad < 0.01 {
            return;
        }
        for px in &mut self.framebuffer.pixels {
            let mut r = px.r() as f32;
            let mut g = px.g() as f32;
            let mut b = px.b() as f32;
            if pain >= 0.01 {
                r += (235.0 - r) * pain;
                g *= 1.0 - pain * 0.65;
                b *= 1.0 - pain * 0.70;
            }
            if pickup >= 0.01 {
                r += (250.0 - r) * pickup;
                g += (220.0 - g) * pickup * 0.85;
                b += (90.0 - b) * pickup * 0.35;
            }
            if rad >= 0.01 {
                r *= 1.0 - rad * 0.35;
                g += (210.0 - g) * rad;
                b *= 1.0 - rad * 0.35;
            }
            *px = PackedRgba::rgb(
                r.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                b.clamp(0.0, 255.0) as u8,
            );
        }
    }

    /// Draw a translucent follow-mode automap radar in the top-right corner.
    fn draw_minimap(&mut self) {
        let map = match &self.map {
            Some(m) => m,
            None => return,
        };

        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 24 || h < 16 {
            return;
        }

        let margin = 2u32;
        let map_w = (w / 3).clamp(22, 54).min(w.saturating_sub(margin * 2));
        let map_h = (h / 3).clamp(16, 38).min(h.saturating_sub(margin * 2));
        if map_w < 14 || map_h < 12 {
            return;
        }
        let ox = w.saturating_sub(map_w + margin);
        let oy = margin;

        // Alpha-blend translucent dark green-black backing + crisp border
        for y in oy..oy.saturating_add(map_h).min(h) {
            for x in ox..ox.saturating_add(map_w).min(w) {
                let is_border = x == ox || y == oy || x + 1 == ox + map_w || y + 1 == oy + map_h;
                let col = if is_border {
                    PackedRgba::rgb(96, 152, 96)
                } else {
                    let bg = self.framebuffer.get_pixel(x, y);
                    PackedRgba::rgb(
                        (bg.r() as u16 * 30 / 100 + 6) as u8,
                        (bg.g() as u16 * 30 / 100 + 14) as u8,
                        (bg.b() as u16 * 30 / 100 + 8) as u8,
                    )
                };
                self.framebuffer.set_pixel(x, y, col);
            }
        }

        if map.vertices.is_empty() {
            return;
        }

        // Follow-mode radar centered on the player so corridors stay large and readable
        let view_radius = 460.0f32;
        let half_mw = (map_w as f32 - 4.0) * 0.5;
        let half_mh = (map_h as f32 - 4.0) * 0.5;
        let cx_f = ox as f32 + map_w as f32 * 0.5;
        let cy_f = oy as f32 + map_h as f32 * 0.5;
        let scale = half_mw.min(half_mh) / view_radius;
        let px_w = self.player.x;
        let py_w = self.player.y;

        let clip_x0 = ox + 1;
        let clip_y0 = oy + 1;
        let clip_x1 = (ox + map_w).saturating_sub(2);
        let clip_y1 = (oy + map_h).saturating_sub(2);

        let map_to_screen = |mx: f32, my: f32| -> (i32, i32) {
            let sx = (cx_f + (mx - px_w) * scale).round() as i32;
            let sy = (cy_f - (my - py_w) * scale).round() as i32;
            (sx, sy)
        };

        // Draw linedefs clipped cleanly inside radar interior
        for linedef in &map.linedefs {
            if linedef.v1 >= map.vertices.len() || linedef.v2 >= map.vertices.len() {
                continue;
            }
            let v1 = &map.vertices[linedef.v1];
            let v2 = &map.vertices[linedef.v2];
            let (sx1, sy1) = map_to_screen(v1.x, v1.y);
            let (sx2, sy2) = map_to_screen(v2.x, v2.y);
            let line_color = if linedef.is_two_sided() {
                PackedRgba::rgb(98, 134, 68)
            } else {
                PackedRgba::rgb(52, 225, 92)
            };
            draw_line_fb_clipped(
                &mut self.framebuffer,
                sx1,
                sy1,
                sx2,
                sy2,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                line_color,
            );
        }

        // Draw live enemies (red) and active fireballs (orange) inside radar bounds
        for ent in &self.entities {
            if ent.alive && matches!(ent.kind, SpriteKind::Imp | SpriteKind::Trooper) {
                let (ex, ey) = map_to_screen(ent.x, ent.y);
                if ex >= clip_x0 as i32
                    && ex <= clip_x1 as i32
                    && ey >= clip_y0 as i32
                    && ey <= clip_y1 as i32
                {
                    self.framebuffer
                        .set_pixel(ex as u32, ey as u32, PackedRgba::rgb(255, 64, 64));
                }
            }
        }
        for p in &self.projectiles {
            let (ex, ey) = map_to_screen(p.x, p.y);
            if ex >= clip_x0 as i32
                && ex <= clip_x1 as i32
                && ey >= clip_y0 as i32
                && ey <= clip_y1 as i32
            {
                self.framebuffer
                    .set_pixel(ex as u32, ey as u32, PackedRgba::rgb(255, 165, 40));
            }
        }

        // Draw player center marker + crisp facing arrow
        let pcx = cx_f.round() as i32;
        let pcy = cy_f.round() as i32;
        let player_color = PackedRgba::rgb(255, 245, 72);
        let dir_len = (map_w.min(map_h) as f32 * 0.22).clamp(3.0, 6.0);
        let dir_x = (pcx as f32 + self.player.angle.cos() * dir_len).round() as i32;
        let dir_y = (pcy as f32 - self.player.angle.sin() * dir_len).round() as i32;
        draw_line_fb_clipped(
            &mut self.framebuffer,
            pcx,
            pcy,
            dir_x,
            dir_y,
            clip_x0,
            clip_y0,
            clip_x1,
            clip_y1,
            player_color,
        );
        self.framebuffer.set_pixel(
            pcx.clamp(clip_x0 as i32, clip_x1 as i32) as u32,
            pcy.clamp(clip_y0 as i32, clip_y1 as i32) as u32,
            PackedRgba::rgb(255, 255, 255),
        );
    }
}

impl Default for DoomEngine {
    fn default() -> Self {
        let mut engine = Self::new();
        engine.load_test_map();
        engine
    }
}

/// 3D raycast against solid walls, two-sided upper/lower wall steps, and sector
/// floor/ceiling planes at ray Z.
fn raycast_wall_3d(
    map: &DoomMap,
    ox: f32,
    oy: f32,
    oz: f32,
    dx: f32,
    dy: f32,
    dz_per_xy: f32,
) -> f32 {
    let mut best = 1000.0f32;
    // Collect two-sided portal crossings along the ray to test intermediate
    // sector floor/ceiling planes without heap allocation.
    let mut crossings = [0.0f32; 32];
    let mut cross_count = 0usize;

    for ld in &map.linedefs {
        if ld.v1 >= map.vertices.len() || ld.v2 >= map.vertices.len() {
            continue;
        }
        let v1 = map.vertices[ld.v1];
        let v2 = map.vertices[ld.v2];
        let sx = v2.x - v1.x;
        let sy = v2.y - v1.y;
        let denom = dx * sy - dy * sx;
        if denom.abs() < 1e-6 {
            continue;
        }
        let qpx = v1.x - ox;
        let qpy = v1.y - oy;
        let t = (qpx * sy - qpy * sx) / denom;
        let u = (qpx * dy - qpy * dx) / denom;
        if t <= 0.1 || t >= best || !(0.0..=1.0).contains(&u) {
            continue;
        }
        // Two-sided lines with ML_BLOCKING still allow sight & shots through
        // open windows/grates; only one-sided lines are unconditionally solid.
        let blocks = if !ld.is_two_sided() {
            true
        } else if let (Some(f), Some(b)) = (
            ld.front_sector(&map.sidedefs),
            ld.back_sector(&map.sidedefs),
        ) && let (Some(fs), Some(bs)) = (map.sectors.get(f), map.sectors.get(b))
        {
            let rz = oz + t * dz_per_xy;
            let open_floor = fs.floor_height.max(bs.floor_height);
            let open_ceil = fs.ceiling_height.min(bs.ceiling_height);
            rz < open_floor || rz > open_ceil
        } else {
            false
        };
        if blocks {
            best = t;
        } else if dz_per_xy.abs() > 1e-4 {
            if cross_count < crossings.len() {
                crossings[cross_count] = t;
                cross_count += 1;
            } else {
                // Keep the 32 closest portal crossings so nearer portals are
                // never evicted by distant portals seen earlier in map order.
                let mut farthest_idx = 0usize;
                for idx in 1..crossings.len() {
                    if crossings[idx] > crossings[farthest_idx] {
                        farthest_idx = idx;
                    }
                }
                if t < crossings[farthest_idx] {
                    crossings[farthest_idx] = t;
                }
            }
        }
    }

    // Intersect sector floor/ceiling planes along each span `[t0, t1]` for pitched rays.
    if dz_per_xy.abs() > 1e-4 {
        let mut valid_n = 0usize;
        for i in 0..cross_count {
            if crossings[i] < best {
                crossings[valid_n] = crossings[i];
                valid_n += 1;
            }
        }
        crossings[..valid_n].sort_unstable_by(f32::total_cmp);

        let mut span_start = 0.0f32;
        for i in 0..=valid_n {
            let span_end = if i < valid_n { crossings[i] } else { best };
            if span_end <= span_start + 0.05 {
                span_start = span_end;
                continue;
            }
            let mid_t = 0.5 * (span_start + span_end);
            if let Some(sec) = map.point_sector(ox + dx * mid_t, oy + dy * mid_t) {
                let plane_z = if dz_per_xy < 0.0 {
                    sec.floor_height
                } else {
                    sec.ceiling_height
                };
                let t_plane = (plane_z - oz) / dz_per_xy;
                if t_plane <= span_start {
                    best = span_start.max(0.1).min(best);
                    break;
                } else if t_plane <= span_end {
                    let hit_t = t_plane.max(0.1);
                    if hit_t < best {
                        best = hit_t;
                    }
                    break;
                }
            }
            span_start = span_end;
        }
    }

    best
}

/// Lightweight wall collision check for walking enemies.
fn entity_collides_wall(map: &DoomMap, cx: f32, cy: f32, foot_z: f32) -> bool {
    const RADIUS: f32 = 18.0;
    for ld in &map.linedefs {
        if ld.v1 >= map.vertices.len() || ld.v2 >= map.vertices.len() {
            continue;
        }
        let blocking = if !ld.is_two_sided() || ld.is_blocking() {
            true
        } else if let (Some(f), Some(b)) = (
            ld.front_sector(&map.sidedefs),
            ld.back_sector(&map.sidedefs),
        ) && let (Some(fs), Some(bs)) = (map.sectors.get(f), map.sectors.get(b))
        {
            let hi = fs.floor_height.max(bs.floor_height);
            let lo = fs.ceiling_height.min(bs.ceiling_height);
            hi > foot_z + PLAYER_STEP_HEIGHT || (lo - hi) < PLAYER_HEIGHT
        } else {
            false
        };
        if !blocking {
            continue;
        }
        let v1 = map.vertices[ld.v1];
        let v2 = map.vertices[ld.v2];
        if geometry::circle_intersects_segment(cx, cy, RADIUS, v1.x, v1.y, v2.x, v2.y) {
            return true;
        }
    }
    false
}

/// Draw a Cohen-Sutherland clipped Bresenham line inside `[clip_x0..=clip_x1] × [clip_y0..=clip_y1]`.
#[allow(clippy::too_many_arguments)]
fn draw_line_fb_clipped(
    fb: &mut DoomFramebuffer,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
    clip_x0: u32,
    clip_y0: u32,
    clip_x1: u32,
    clip_y1: u32,
    color: PackedRgba,
) {
    let min_x = clip_x0 as f32;
    let min_y = clip_y0 as f32;
    let max_x = clip_x1 as f32;
    let max_y = clip_y1 as f32;
    let outcode = |x: f32, y: f32| -> u8 {
        let mut c = 0u8;
        if x < min_x {
            c |= 1;
        } else if x > max_x {
            c |= 2;
        }
        if y < min_y {
            c |= 4;
        } else if y > max_y {
            c |= 8;
        }
        c
    };

    let mut fx0 = x0 as f32;
    let mut fy0 = y0 as f32;
    let mut fx1 = x1 as f32;
    let mut fy1 = y1 as f32;
    let mut c0 = outcode(fx0, fy0);
    let mut c1 = outcode(fx1, fy1);

    for _ in 0..8 {
        if (c0 | c1) == 0 {
            break;
        }
        if (c0 & c1) != 0 {
            return;
        }
        let out = if c0 != 0 { c0 } else { c1 };
        let dx = fx1 - fx0;
        let dy = fy1 - fy0;
        let (nx, ny) = if (out & 8) != 0 {
            (
                if dy.abs() > 1e-6 {
                    fx0 + dx * (max_y - fy0) / dy
                } else {
                    fx0
                },
                max_y,
            )
        } else if (out & 4) != 0 {
            (
                if dy.abs() > 1e-6 {
                    fx0 + dx * (min_y - fy0) / dy
                } else {
                    fx0
                },
                min_y,
            )
        } else if (out & 2) != 0 {
            (
                max_x,
                if dx.abs() > 1e-6 {
                    fy0 + dy * (max_x - fx0) / dx
                } else {
                    fy0
                },
            )
        } else {
            (
                min_x,
                if dx.abs() > 1e-6 {
                    fy0 + dy * (min_x - fx0) / dx
                } else {
                    fy0
                },
            )
        };
        if out == c0 {
            fx0 = nx;
            fy0 = ny;
            c0 = outcode(fx0, fy0);
        } else {
            fx1 = nx;
            fy1 = ny;
            c1 = outcode(fx1, fy1);
        }
    }
    if (c0 | c1) != 0 {
        return;
    }

    let cx0 = clip_x0 as i32;
    let cy0 = clip_y0 as i32;
    let cx1 = clip_x1 as i32;
    let cy1 = clip_y1 as i32;
    let mut ix0 = (fx0.round() as i32).clamp(cx0, cx1);
    let mut iy0 = (fy0.round() as i32).clamp(cy0, cy1);
    let ix1 = (fx1.round() as i32).clamp(cx0, cx1);
    let iy1 = (fy1.round() as i32).clamp(cy0, cy1);

    let dx = (ix1 - ix0).abs();
    let dy = -(iy1 - iy0).abs();
    let sx = if ix0 < ix1 { 1 } else { -1 };
    let sy = if iy0 < iy1 { 1 } else { -1 };
    let mut err = dx + dy;
    let max_steps = dx.max(-dy) + 1;
    for _ in 0..max_steps {
        fb.set_pixel(ix0 as u32, iy0 as u32, color);
        if ix0 == ix1 && iy0 == iy1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            ix0 += sx;
        }
        if e2 <= dx {
            err += dx;
            iy0 += sy;
        }
    }
}

/// Draw a line on the framebuffer using Bresenham's algorithm.
#[cfg(test)]
fn draw_line_fb(fb: &mut DoomFramebuffer, x0: u32, y0: u32, x1: u32, y1: u32, color: PackedRgba) {
    let mut x0 = x0 as i32;
    let mut y0 = y0 as i32;
    let x1 = x1 as i32;
    let y1 = y1 as i32;

    let dx = (x1 - x0).abs();
    let dy = -(y1 - y0).abs();
    let sx = if x0 < x1 { 1 } else { -1 };
    let sy = if y0 < y1 { 1 } else { -1 };
    let mut err = dx + dy;

    loop {
        fb.set_pixel(x0 as u32, y0 as u32, color);
        if x0 == x1 && y0 == y1 {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            x0 += sx;
        }
        if e2 <= dx {
            err += dx;
            y0 += sy;
        }
    }
}

/// Definition of an axis-aligned rectangular room for exact BSP map generation.
struct RectRoomDef {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    floor_height: f32,
    ceiling_height: f32,
    floor_texture: &'static str,
    ceiling_texture: &'static str,
    wall_texture: &'static str,
    upper_texture: &'static str,
    lower_texture: &'static str,
    light_level: u16,
    special: u16,
}

/// Build a mathematically valid, root-last BSP `DoomMap` from non-overlapping
/// axis-aligned rectangular rooms. Automatically carves shared two-sided
/// doorways between touching rooms (emitting both `direction=0` and
/// `direction=1` portal segs) so every subsector is reachable and renders
/// cleanly from every direction.
fn build_rect_bsp_map(name: &str, rooms: &[RectRoomDef], things: Vec<map::Thing>) -> DoomMap {
    use self::map::*;

    let mut vertices: Vec<Vertex> = Vec::new();
    let mut linedefs: Vec<LineDef> = Vec::new();
    let mut sidedefs: Vec<SideDef> = Vec::new();
    let mut sectors: Vec<Sector> = Vec::new();

    let add_vertex = |verts: &mut Vec<Vertex>, x: f32, y: f32| -> usize {
        for (i, v) in verts.iter().enumerate() {
            if (v.x - x).abs() < 1e-3 && (v.y - y).abs() < 1e-3 {
                return i;
            }
        }
        let idx = verts.len();
        verts.push(Vertex { x, y });
        idx
    };

    // Create one sector and one primary sidedef per room
    let mut room_sidedefs = Vec::with_capacity(rooms.len());
    for (i, r) in rooms.iter().enumerate() {
        sectors.push(Sector {
            floor_height: r.floor_height,
            ceiling_height: r.ceiling_height,
            floor_texture: r.floor_texture.into(),
            ceiling_texture: r.ceiling_texture.into(),
            light_level: r.light_level,
            special: r.special,
            tag: 0,
        });
        let sd_idx = sidedefs.len();
        sidedefs.push(SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: r.upper_texture.into(),
            lower_texture: r.lower_texture.into(),
            middle_texture: r.wall_texture.into(),
            sector: i,
        });
        room_sidedefs.push(sd_idx);
    }

    // Per-room list of segs (collected per room so each subsector's segs are contiguous)
    let mut room_segs: Vec<Vec<Seg>> = vec![Vec::new(); rooms.len()];

    // Helper: subtract portal intervals from [a, b] and return sorted solid sub-intervals
    let subtract_intervals = |a: f32, b: f32, mut cuts: Vec<(f32, f32)>| -> Vec<(f32, f32)> {
        cuts.sort_by(|p, q| p.0.total_cmp(&q.0));
        let mut solid = Vec::new();
        let mut cursor = a;
        for (c0, c1) in cuts {
            let s0 = c0.max(a);
            let s1 = c1.min(b);
            if s0 > cursor + 1e-2 {
                solid.push((cursor, s0));
            }
            if s1 > cursor {
                cursor = s1;
            }
        }
        if b > cursor + 1e-2 {
            solid.push((cursor, b));
        }
        solid
    };

    // Track portal cuts per room edge: [south(y0), north(y1), west(x0), east(x1)]
    let mut cuts_south: Vec<Vec<(f32, f32)>> = vec![Vec::new(); rooms.len()];
    let mut cuts_north: Vec<Vec<(f32, f32)>> = vec![Vec::new(); rooms.len()];
    let mut cuts_west: Vec<Vec<(f32, f32)>> = vec![Vec::new(); rooms.len()];
    let mut cuts_east: Vec<Vec<(f32, f32)>> = vec![Vec::new(); rooms.len()];

    // Discover all touching edges between room pairs (i < j) and create two-sided portals
    for i in 0..rooms.len() {
        for j in (i + 1)..rooms.len() {
            let a = &rooms[i];
            let b = &rooms[j];

            // Shared vertical edge: A.east == B.west or B.east == A.west
            let (west_r, east_r, shared_x) = if (a.x1 - b.x0).abs() < 1e-2 {
                (Some(i), Some(j), a.x1)
            } else if (b.x1 - a.x0).abs() < 1e-2 {
                (Some(j), Some(i), b.x1)
            } else {
                (None, None, 0.0)
            };
            if let (Some(wi), Some(ei)) = (west_r, east_r) {
                let oy0 = rooms[wi].y0.max(rooms[ei].y0);
                let oy1 = rooms[wi].y1.min(rooms[ei].y1);
                if oy1 - oy0 > 1.0 {
                    cuts_east[wi].push((oy0, oy1));
                    cuts_west[ei].push((oy0, oy1));
                    let v_bot = add_vertex(&mut vertices, shared_x, oy0);
                    let v_top = add_vertex(&mut vertices, shared_x, oy1);
                    let ld_idx = linedefs.len();
                    linedefs.push(LineDef {
                        v1: v_bot,
                        v2: v_top,
                        flags: wad_types::ML_TWOSIDED,
                        special: 0,
                        tag: 0,
                        front_sidedef: Some(room_sidedefs[wi]),
                        back_sidedef: Some(room_sidedefs[ei]),
                    });
                    room_segs[wi].push(Seg {
                        v1: v_bot,
                        v2: v_top,
                        angle: geometry::point_to_angle(shared_x, oy0, shared_x, oy1),
                        linedef: ld_idx,
                        direction: 0,
                        offset: 0.0,
                    });
                    room_segs[ei].push(Seg {
                        v1: v_top,
                        v2: v_bot,
                        angle: geometry::point_to_angle(shared_x, oy1, shared_x, oy0),
                        linedef: ld_idx,
                        direction: 1,
                        offset: 0.0,
                    });
                }
            }

            // Shared horizontal edge: A.north == B.south or B.north == A.south
            let (south_r, north_r, shared_y) = if (a.y1 - b.y0).abs() < 1e-2 {
                (Some(i), Some(j), a.y1)
            } else if (b.y1 - a.y0).abs() < 1e-2 {
                (Some(j), Some(i), b.y1)
            } else {
                (None, None, 0.0)
            };
            if let (Some(si), Some(ni)) = (south_r, north_r) {
                let ox0 = rooms[si].x0.max(rooms[ni].x0);
                let ox1 = rooms[si].x1.min(rooms[ni].x1);
                if ox1 - ox0 > 1.0 {
                    cuts_north[si].push((ox0, ox1));
                    cuts_south[ni].push((ox0, ox1));
                    let v_left = add_vertex(&mut vertices, ox0, shared_y);
                    let v_right = add_vertex(&mut vertices, ox1, shared_y);
                    let ld_idx = linedefs.len();
                    linedefs.push(LineDef {
                        v1: v_right,
                        v2: v_left,
                        flags: wad_types::ML_TWOSIDED,
                        special: 0,
                        tag: 0,
                        front_sidedef: Some(room_sidedefs[si]),
                        back_sidedef: Some(room_sidedefs[ni]),
                    });
                    room_segs[si].push(Seg {
                        v1: v_right,
                        v2: v_left,
                        angle: geometry::point_to_angle(ox1, shared_y, ox0, shared_y),
                        linedef: ld_idx,
                        direction: 0,
                        offset: 0.0,
                    });
                    room_segs[ni].push(Seg {
                        v1: v_left,
                        v2: v_right,
                        angle: geometry::point_to_angle(ox0, shared_y, ox1, shared_y),
                        linedef: ld_idx,
                        direction: 1,
                        offset: 0.0,
                    });
                }
            }
        }
    }

    // Emit solid wall segments for each room's 4 boundaries minus portal openings
    for (i, r) in rooms.iter().enumerate() {
        let mut push_solid = |x1: f32, y1: f32, x2: f32, y2: f32| {
            let v1 = add_vertex(&mut vertices, x1, y1);
            let v2 = add_vertex(&mut vertices, x2, y2);
            let ld_idx = linedefs.len();
            linedefs.push(LineDef {
                v1,
                v2,
                flags: wad_types::ML_BLOCKING,
                special: 0,
                tag: 0,
                front_sidedef: Some(room_sidedefs[i]),
                back_sidedef: None,
            });
            room_segs[i].push(Seg {
                v1,
                v2,
                angle: geometry::point_to_angle(x1, y1, x2, y2),
                linedef: ld_idx,
                direction: 0,
                offset: 0.0,
            });
        };

        for (sx0, sx1) in subtract_intervals(r.x0, r.x1, cuts_south[i].clone()) {
            push_solid(sx0, r.y0, sx1, r.y0);
        }
        for (sy0, sy1) in subtract_intervals(r.y0, r.y1, cuts_east[i].clone()) {
            push_solid(r.x1, sy0, r.x1, sy1);
        }
        for (nx0, nx1) in subtract_intervals(r.x0, r.x1, cuts_north[i].clone()) {
            push_solid(nx1, r.y1, nx0, r.y1);
        }
        for (wy0, wy1) in subtract_intervals(r.y0, r.y1, cuts_west[i].clone()) {
            push_solid(r.x0, wy1, r.x0, wy0);
        }
    }

    // Flatten per-room segs into contiguous subsectors
    let mut segs: Vec<Seg> = Vec::new();
    let mut subsectors: Vec<SubSector> = Vec::with_capacity(rooms.len());
    for rs in room_segs {
        let first_seg = segs.len();
        let num_segs = rs.len() as u16;
        segs.extend(rs);
        subsectors.push(SubSector {
            num_segs,
            first_seg,
        });
    }

    // Recursively build an exact root-last BSP tree over the room rectangles
    let mut nodes: Vec<Node> = Vec::new();
    fn bbox_of(rooms: &[RectRoomDef], ids: &[usize]) -> [f32; 4] {
        let mut top = f32::MIN;
        let mut bottom = f32::MAX;
        let mut left = f32::MAX;
        let mut right = f32::MIN;
        for &id in ids {
            let r = &rooms[id];
            top = top.max(r.y1);
            bottom = bottom.min(r.y0);
            left = left.min(r.x0);
            right = right.max(r.x1);
        }
        [top, bottom, left, right]
    }

    fn build_node(rooms: &[RectRoomDef], ids: &[usize], nodes: &mut Vec<Node>) -> NodeChild {
        if ids.len() == 1 {
            return NodeChild::SubSector(ids[0]);
        }

        // Find the most balanced exact axis-aligned separating line
        let mut best_split: Option<(bool, f32, Vec<usize>, Vec<usize>, usize)> = None;

        // Candidate vertical cuts (x = cut, dx = 0, dy = 1 => x <= cut -> right, x >= cut -> left)
        for &id in ids {
            for cut in [rooms[id].x0, rooms[id].x1] {
                let mut right = Vec::new();
                let mut left = Vec::new();
                let mut valid = true;
                for &oid in ids {
                    let r = &rooms[oid];
                    if r.x1 <= cut + 1e-3 {
                        right.push(oid);
                    } else if r.x0 >= cut - 1e-3 {
                        left.push(oid);
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid && !right.is_empty() && !left.is_empty() {
                    let imbalance = right.len().abs_diff(left.len());
                    if best_split.as_ref().is_none_or(|b| imbalance < b.4) {
                        best_split = Some((true, cut, right, left, imbalance));
                    }
                }
            }
        }

        // Candidate horizontal cuts (y = cut, dx = 1, dy = 0 => y >= cut -> right, y <= cut -> left)
        for &id in ids {
            for cut in [rooms[id].y0, rooms[id].y1] {
                let mut right = Vec::new();
                let mut left = Vec::new();
                let mut valid = true;
                for &oid in ids {
                    let r = &rooms[oid];
                    if r.y0 >= cut - 1e-3 {
                        right.push(oid);
                    } else if r.y1 <= cut + 1e-3 {
                        left.push(oid);
                    } else {
                        valid = false;
                        break;
                    }
                }
                if valid && !right.is_empty() && !left.is_empty() {
                    let imbalance = right.len().abs_diff(left.len());
                    if best_split.as_ref().is_none_or(|b| imbalance < b.4) {
                        best_split = Some((false, cut, right, left, imbalance));
                    }
                }
            }
        }

        let (is_vertical, cut, right_ids, left_ids, _) = best_split.unwrap_or_else(|| {
            let mid = ids.len() / 2;
            (
                true,
                rooms[ids[mid]].x0,
                ids[..mid].to_vec(),
                ids[mid..].to_vec(),
                0,
            )
        });

        let right_bbox = bbox_of(rooms, &right_ids);
        let left_bbox = bbox_of(rooms, &left_ids);
        let right_child = build_node(rooms, &right_ids, nodes);
        let left_child = build_node(rooms, &left_ids, nodes);

        let (nx, ny, dx, dy) = if is_vertical {
            (cut, 0.0, 0.0, 1.0)
        } else {
            (0.0, cut, 1.0, 0.0)
        };
        let idx = nodes.len();
        nodes.push(Node {
            x: nx,
            y: ny,
            dx,
            dy,
            bbox_right: right_bbox,
            bbox_left: left_bbox,
            right_child,
            left_child,
        });
        NodeChild::Node(idx)
    }

    if rooms.len() > 1 {
        let all_ids: Vec<usize> = (0..rooms.len()).collect();
        let _root = build_node(rooms, &all_ids, &mut nodes);
    }

    DoomMap {
        name: name.into(),
        vertices,
        linedefs,
        sidedefs,
        sectors,
        segs,
        subsectors,
        nodes,
        things,
    }
}

/// Generate a valid 4-sector test map (preserving test invariants with a fixed root-last BSP).
fn generate_test_map() -> DoomMap {
    let room_size = 256.0f32;
    let corridor_width = 64.0f32;
    let wall_height = 128.0f32;

    let rooms = [
        // Sector 0: Main room
        RectRoomDef {
            x0: -room_size,
            y0: -room_size,
            x1: room_size,
            y1: room_size,
            floor_height: 0.0,
            ceiling_height: wall_height,
            floor_texture: "FLAT14",
            ceiling_texture: "CEIL3_5",
            wall_texture: "STARTAN3",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 200,
            special: 0,
        },
        // Sector 1: East corridor
        RectRoomDef {
            x0: room_size,
            y0: -corridor_width,
            x1: room_size * 2.0,
            y1: corridor_width,
            floor_height: 0.0,
            ceiling_height: wall_height - 16.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "CEIL3_5",
            wall_texture: "STARG3",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 160,
            special: 0,
        },
        // Sector 2: North courtyard (elevated, sky ceiling)
        RectRoomDef {
            x0: -corridor_width,
            y0: room_size,
            x1: corridor_width,
            y1: room_size * 2.0,
            floor_height: 16.0,
            ceiling_height: wall_height + 32.0,
            floor_texture: "FLOOR7_1",
            ceiling_texture: "F_SKY1",
            wall_texture: "STARTAN3",
            upper_texture: "STARTAN3",
            lower_texture: "STEP1",
            light_level: 220,
            special: 0,
        },
        // Sector 3: South alcove (dark)
        RectRoomDef {
            x0: -corridor_width,
            y0: -room_size - 128.0,
            x1: corridor_width,
            y1: -room_size,
            floor_height: -16.0,
            ceiling_height: wall_height - 32.0,
            floor_texture: "NUKAGE1",
            ceiling_texture: "CEIL3_5",
            wall_texture: "BROWN1",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 100,
            special: 0,
        },
    ];

    let things = vec![
        map::Thing {
            x: 0.0,
            y: 0.0,
            angle: 0.0,
            thing_type: wad_types::THING_PLAYER1,
            flags: wad_types::MTF_EASY | wad_types::MTF_NORMAL | wad_types::MTF_HARD,
        },
        map::Thing {
            x: 160.0,
            y: -48.0,
            angle: 0.0,
            thing_type: 2035, // Barrel
            flags: wad_types::MTF_NORMAL,
        },
        map::Thing {
            x: 380.0,
            y: 0.0,
            angle: std::f32::consts::PI,
            thing_type: 3001, // Imp
            flags: wad_types::MTF_NORMAL,
        },
    ];

    build_rect_bsp_map("TEST", &rooms, things)
}

/// Generate a rich 10-sector Doom E1M1 "Hangar"-inspired procedural BSP level
/// Generate a rich 12-sector Doom E1M1 ("Hangar") inspired procedural BSP map
/// featuring blue hangar carpet, computer consoles, an open Phobos sky courtyard,
/// glowing damaging nukage slime pits with walkable escape stairs, stepped walkways,
/// a flickering fluorescent corridor, explosive chain barrels, pickups, and active demons.
pub fn generate_e1m1_map() -> DoomMap {
    let rooms = [
        // Sector 0: Hangar Starting Chamber (blue carpet, tan tech panels)
        RectRoomDef {
            x0: -192.0,
            y0: -192.0,
            x1: 192.0,
            y1: 192.0,
            floor_height: 0.0,
            ceiling_height: 144.0,
            floor_texture: "FLAT14",
            ceiling_texture: "CEIL3_5",
            wall_texture: "STARTAN3",
            upper_texture: "STARTAN3",
            lower_texture: "STEP1",
            light_level: 215,
            special: 0,
        },
        // Sector 1: West Computer Console Alcove
        RectRoomDef {
            x0: -320.0,
            y0: -96.0,
            x1: -192.0,
            y1: 96.0,
            floor_height: 16.0,
            ceiling_height: 112.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "FLAT19",
            wall_texture: "COMPBLUE",
            upper_texture: "STARTAN3",
            lower_texture: "STEP1",
            light_level: 195,
            special: 0,
        },
        // Sector 2: North Phobos Open-Sky Courtyard
        RectRoomDef {
            x0: -128.0,
            y0: 192.0,
            x1: 128.0,
            y1: 448.0,
            floor_height: 16.0,
            ceiling_height: 224.0,
            floor_texture: "FLOOR7_1",
            ceiling_texture: "F_SKY1",
            wall_texture: "STARG3",
            upper_texture: "STARG3",
            lower_texture: "STEP1",
            light_level: 235,
            special: 0,
        },
        // Sector 3: South Dark Tech Storage
        RectRoomDef {
            x0: -96.0,
            y0: -352.0,
            x1: 96.0,
            y1: -192.0,
            floor_height: -16.0,
            ceiling_height: 104.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "CEIL5_1",
            wall_texture: "BROWN1",
            upper_texture: "BROWN1",
            lower_texture: "STEP1",
            light_level: 135,
            special: 0,
        },
        // Sector 4: East Entry Stairway
        RectRoomDef {
            x0: 192.0,
            y0: -96.0,
            x1: 320.0,
            y1: 96.0,
            floor_height: 16.0,
            ceiling_height: 128.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "FLAT19",
            wall_texture: "STARTAN3",
            upper_texture: "STARTAN3",
            lower_texture: "STEP1",
            light_level: 190,
            special: 0,
        },
        // Sector 5: Central Tech-Base Bridge Hall (flanked by nukage pools)
        RectRoomDef {
            x0: 320.0,
            y0: -160.0,
            x1: 640.0,
            y1: 160.0,
            floor_height: 32.0,
            ceiling_height: 176.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "CEIL3_5",
            wall_texture: "STARG3",
            upper_texture: "STARG3",
            lower_texture: "STEP1",
            light_level: 210,
            special: 0,
        },
        // Sector 6: North Nukage Pit (open Phobos sky + damaging glowing slime)
        RectRoomDef {
            x0: 416.0,
            y0: 160.0,
            x1: 608.0,
            y1: 320.0,
            floor_height: -16.0,
            ceiling_height: 192.0,
            floor_texture: "NUKAGE1",
            ceiling_texture: "F_SKY1",
            wall_texture: "BROWN1",
            upper_texture: "BROWN1",
            lower_texture: "BROWN1",
            light_level: 225,
            special: 5, // Damaging nukage
        },
        // Sector 7: South Nukage Pit (damaging glowing slime)
        RectRoomDef {
            x0: 416.0,
            y0: -320.0,
            x1: 608.0,
            y1: -160.0,
            floor_height: -16.0,
            ceiling_height: 144.0,
            floor_texture: "NUKAGE1",
            ceiling_texture: "CEIL5_1",
            wall_texture: "TEKWALL1",
            upper_texture: "TEKWALL1",
            lower_texture: "BROWN1",
            light_level: 195,
            special: 5, // Damaging nukage
        },
        // Sector 8: Flickering Fluorescent Security Corridor
        RectRoomDef {
            x0: 640.0,
            y0: -64.0,
            x1: 864.0,
            y1: 64.0,
            floor_height: 32.0,
            ceiling_height: 112.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "CEIL5_1",
            wall_texture: "LITE5",
            upper_texture: "TEKWALL1",
            lower_texture: "STEP1",
            light_level: 165,
            special: 1, // Flickering fluorescent light
        },
        // Sector 9: E1M1 Exit Chamber
        RectRoomDef {
            x0: 864.0,
            y0: -128.0,
            x1: 1088.0,
            y1: 128.0,
            floor_height: 48.0,
            ceiling_height: 160.0,
            floor_texture: "FLAT14",
            ceiling_texture: "FLAT19",
            wall_texture: "EXITDOOR",
            upper_texture: "BIGDOOR2",
            lower_texture: "STEP1",
            light_level: 225,
            special: 11, // E1M1 Exit chamber
        },
        // Sector 10: North Nukage Pit Walkable Escape Step (-16 -> +8 -> +32)
        RectRoomDef {
            x0: 352.0,
            y0: 160.0,
            x1: 416.0,
            y1: 256.0,
            floor_height: 8.0,
            ceiling_height: 192.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "F_SKY1",
            wall_texture: "STARG3",
            upper_texture: "STARG3",
            lower_texture: "STEP1",
            light_level: 215,
            special: 0,
        },
        // Sector 11: South Nukage Pit Walkable Escape Step (-16 -> +8 -> +32)
        RectRoomDef {
            x0: 352.0,
            y0: -256.0,
            x1: 416.0,
            y1: -160.0,
            floor_height: 8.0,
            ceiling_height: 144.0,
            floor_texture: "FLOOR4_8",
            ceiling_texture: "CEIL5_1",
            wall_texture: "TEKWALL1",
            upper_texture: "TEKWALL1",
            lower_texture: "STEP1",
            light_level: 190,
            special: 0,
        },
    ];

    let f_all = wad_types::MTF_EASY | wad_types::MTF_NORMAL | wad_types::MTF_HARD;
    let things = vec![
        // Player 1 start in Hangar facing East toward the bridge & barrels
        map::Thing {
            x: 0.0,
            y: 0.0,
            angle: 0.0,
            thing_type: wad_types::THING_PLAYER1,
            flags: f_all,
        },
        // Starting room explosive chain-reaction barrels, tech lamp, medkit
        map::Thing {
            x: 144.0,
            y: -64.0,
            angle: 0.0,
            thing_type: 2035,
            flags: f_all,
        },
        map::Thing {
            x: 158.0,
            y: -26.0,
            angle: 0.0,
            thing_type: 2035,
            flags: f_all,
        },
        map::Thing {
            x: 144.0,
            y: 68.0,
            angle: 0.0,
            thing_type: 2035,
            flags: f_all,
        },
        map::Thing {
            x: -120.0,
            y: 128.0,
            angle: 0.0,
            thing_type: 2028,
            flags: f_all,
        },
        map::Thing {
            x: -120.0,
            y: -128.0,
            angle: 0.0,
            thing_type: 2012,
            flags: f_all,
        },
        // West computer alcove: green security armor
        map::Thing {
            x: -256.0,
            y: 0.0,
            angle: 0.0,
            thing_type: 2018,
            flags: f_all,
        },
        // North Phobos courtyard: Imp + barrel
        map::Thing {
            x: 0.0,
            y: 340.0,
            angle: -std::f32::consts::FRAC_PI_2,
            thing_type: 3001,
            flags: f_all,
        },
        map::Thing {
            x: 64.0,
            y: 310.0,
            angle: 0.0,
            thing_type: 2035,
            flags: f_all,
        },
        // South storage: Trooper + medkit
        map::Thing {
            x: 0.0,
            y: -272.0,
            angle: std::f32::consts::FRAC_PI_2,
            thing_type: 3004,
            flags: f_all,
        },
        // East stairway / central bridge hall: Trooper + Imp + barrels + lamps
        map::Thing {
            x: 268.0,
            y: 0.0,
            angle: std::f32::consts::PI,
            thing_type: 3004,
            flags: f_all,
        },
        map::Thing {
            x: 460.0,
            y: 64.0,
            angle: std::f32::consts::PI,
            thing_type: 3001,
            flags: f_all,
        },
        map::Thing {
            x: 520.0,
            y: -64.0,
            angle: std::f32::consts::PI,
            thing_type: 2035,
            flags: f_all,
        },
        map::Thing {
            x: 380.0,
            y: 112.0,
            angle: 0.0,
            thing_type: 2028,
            flags: f_all,
        },
        map::Thing {
            x: 380.0,
            y: -112.0,
            angle: 0.0,
            thing_type: 2028,
            flags: f_all,
        },
        // Exit chamber guardian Imp + barrels
        map::Thing {
            x: 980.0,
            y: 0.0,
            angle: std::f32::consts::PI,
            thing_type: 3001,
            flags: f_all,
        },
        map::Thing {
            x: 940.0,
            y: 52.0,
            angle: 0.0,
            thing_type: 2035,
            flags: f_all,
        },
    ];

    build_rect_bsp_map("E1M1", &rooms, things)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_default_creates_test_map() {
        let engine = DoomEngine::default();
        assert!(engine.map.is_some());
        assert_eq!(engine.player.health, 100);
    }

    #[test]
    fn engine_update_advances_time() {
        let mut engine = DoomEngine::default();
        engine.update(0.1);
        assert!(engine.time > 0.0);
    }

    #[test]
    fn engine_fire_sets_flash() {
        let mut engine = DoomEngine::default();
        engine.fire();
        assert!((engine.fire_flash - 1.0).abs() < 0.01);
    }

    #[test]
    fn engine_toggles() {
        let mut engine = DoomEngine::default();
        assert!(!engine.player.noclip);
        engine.toggle_noclip();
        assert!(engine.player.noclip);
        engine.toggle_noclip();
        assert!(!engine.player.noclip);
    }

    #[test]
    fn test_map_has_player_start() {
        let map = generate_test_map();
        assert!(map.player_start().is_some());
    }

    #[test]
    fn test_map_has_bsp_structure() {
        let map = generate_test_map();
        assert!(!map.nodes.is_empty());
        assert!(!map.subsectors.is_empty());
        assert!(!map.segs.is_empty());
    }

    #[test]
    fn render_to_framebuffer() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        // Should not panic
        assert!(engine.frame > 0);
    }

    // ---- DoomEngine::new() state ----

    #[test]
    fn new_engine_has_no_map() {
        let engine = DoomEngine::new();
        assert!(engine.map.is_none());
        assert_eq!(engine.frame, 0);
        assert_eq!(engine.time, 0.0);
        assert_eq!(engine.fire_flash, 0.0);
    }

    #[test]
    fn new_engine_default_flags() {
        let engine = DoomEngine::new();
        assert!(!engine.show_minimap);
        assert!(!engine.show_perf);
        assert!(engine.show_crosshair);
        assert!(!engine.original_palette);
        assert!(engine.vsync);
        assert!(engine.show_hud);
    }

    // ---- load_test_map ----

    #[test]
    fn load_test_map_sets_map() {
        let mut engine = DoomEngine::new();
        assert!(engine.map.is_none());
        engine.load_test_map();
        assert!(engine.map.is_some());
    }

    #[test]
    fn load_test_map_spawns_player_at_origin() {
        let mut engine = DoomEngine::new();
        engine.load_test_map();
        // spawn(0.0, 0.0, 0.0) sets x=0, y=0
        assert!((engine.player.x).abs() < 0.01);
        assert!((engine.player.y).abs() < 0.01);
    }

    // ---- move_forward / strafe / look ----

    #[test]
    fn move_forward_changes_player_velocity() {
        let mut engine = DoomEngine::default();
        let old_x = engine.player.x;
        engine.move_forward(1.0);
        // After move_forward, player velocity should change (not position directly)
        // We need a tick to apply velocity → position, but velocity should be set
        let speed_sq =
            engine.player.mom_x * engine.player.mom_x + engine.player.mom_y * engine.player.mom_y;
        assert!(
            speed_sq > 0.0 || engine.player.x != old_x,
            "move_forward should affect player"
        );
    }

    #[test]
    fn strafe_changes_player_velocity() {
        let mut engine = DoomEngine::default();
        engine.strafe(1.0);
        let speed_sq =
            engine.player.mom_x * engine.player.mom_x + engine.player.mom_y * engine.player.mom_y;
        assert!(speed_sq > 0.0, "strafe should add velocity");
    }

    #[test]
    fn look_changes_player_angle() {
        let mut engine = DoomEngine::default();
        let original_angle = engine.player.angle;
        engine.look(0.5, 0.0);
        assert!(
            (engine.player.angle - original_angle).abs() > 0.01,
            "look should change angle"
        );
    }

    // ---- toggle_god_mode / toggle_run ----

    #[test]
    fn toggle_god_mode_flips() {
        let mut engine = DoomEngine::default();
        assert!(!engine.player.god_mode);
        engine.toggle_god_mode();
        assert!(engine.player.god_mode);
        engine.toggle_god_mode();
        assert!(!engine.player.god_mode);
    }

    #[test]
    fn toggle_run_flips() {
        let mut engine = DoomEngine::default();
        assert!(!engine.player.running);
        engine.toggle_run();
        assert!(engine.player.running);
        engine.toggle_run();
        assert!(!engine.player.running);
    }

    // ---- update / game tick ----

    #[test]
    fn update_accumulates_time() {
        let mut engine = DoomEngine::default();
        engine.update(0.01);
        engine.update(0.02);
        assert!((engine.time - 0.03).abs() < 1e-6);
    }

    #[test]
    fn update_fires_game_tick_when_enough_time() {
        let mut engine = DoomEngine::default();
        engine.player.mom_x = 100.0;
        // Update with enough time for at least one game tick (DOOM_TICK_SECS)
        engine.update(DOOM_TICK_SECS + 0.001);
        // After a tick, player movement should have been processed
        // (velocity + friction + position update via the map)
    }

    #[test]
    fn fire_flash_decays_over_time() {
        let mut engine = DoomEngine::default();
        engine.fire();
        assert!((engine.fire_flash - 1.0).abs() < 0.01);
        engine.update(0.5);
        assert!(
            engine.fire_flash < 1.0,
            "flash should decay: {}",
            engine.fire_flash
        );
    }

    #[test]
    fn fire_flash_reaches_zero_eventually() {
        let mut engine = DoomEngine::default();
        engine.fire();
        for _ in 0..100 {
            engine.update(0.05);
        }
        assert!(
            engine.fire_flash.abs() < 0.01,
            "flash should reach ~0 after 5s: {}",
            engine.fire_flash
        );
    }

    // ---- render with no map ----

    #[test]
    fn render_without_map_does_not_panic() {
        let mut engine = DoomEngine::new();
        // No map loaded — should call render_no_map
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 1);
    }

    // ---- render increments frame ----

    #[test]
    fn render_increments_frame_counter() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 1);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 2);
    }

    // ---- render with crosshair disabled ----

    #[test]
    fn render_with_crosshair_disabled() {
        let mut engine = DoomEngine {
            show_crosshair: false,
            ..DoomEngine::default()
        };
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 1);
    }

    // ---- render with minimap enabled ----

    #[test]
    fn render_with_minimap_enabled() {
        let mut engine = DoomEngine {
            show_minimap: true,
            ..DoomEngine::default()
        };
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
    }

    // ---- render with muzzle flash ----

    #[test]
    fn render_with_muzzle_flash() {
        let mut engine = DoomEngine::default();
        engine.fire();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
    }

    // ---- draw_line_fb (Bresenham) ----

    #[test]
    fn draw_line_horizontal() {
        let mut fb = DoomFramebuffer::new(20, 10);
        let color = PackedRgba::rgb(255, 0, 0);
        draw_line_fb(&mut fb, 2, 5, 8, 5, color);
        // All pixels on the line should be set
        for x in 2..=8 {
            assert_eq!(fb.get_pixel(x, 5), color, "pixel at ({x}, 5) should be set");
        }
    }

    #[test]
    fn draw_line_vertical() {
        let mut fb = DoomFramebuffer::new(10, 20);
        let color = PackedRgba::rgb(0, 255, 0);
        draw_line_fb(&mut fb, 5, 2, 5, 8, color);
        for y in 2..=8 {
            assert_eq!(fb.get_pixel(5, y), color, "pixel at (5, {y}) should be set");
        }
    }

    #[test]
    fn draw_line_single_point() {
        let mut fb = DoomFramebuffer::new(10, 10);
        let color = PackedRgba::rgb(0, 0, 255);
        draw_line_fb(&mut fb, 5, 5, 5, 5, color);
        assert_eq!(fb.get_pixel(5, 5), color);
    }

    #[test]
    fn draw_line_diagonal() {
        let mut fb = DoomFramebuffer::new(10, 10);
        let color = PackedRgba::rgb(255, 255, 0);
        draw_line_fb(&mut fb, 0, 0, 5, 5, color);
        // Start and end should be set
        assert_eq!(fb.get_pixel(0, 0), color);
        assert_eq!(fb.get_pixel(5, 5), color);
    }

    // ---- generate_test_map structure ----

    #[test]
    fn test_map_has_sectors() {
        let map = generate_test_map();
        assert!(!map.sectors.is_empty());
    }

    #[test]
    fn test_map_has_linedefs_and_sidedefs() {
        let map = generate_test_map();
        assert!(!map.linedefs.is_empty());
        assert!(!map.sidedefs.is_empty());
    }

    #[test]
    fn test_map_has_vertices() {
        let map = generate_test_map();
        assert!(!map.vertices.is_empty());
    }

    // ---- Default impl ----

    #[test]
    fn default_engine_has_test_map_loaded() {
        let engine = DoomEngine::default();
        assert!(engine.map.is_some());
        let map = engine.map.as_ref().unwrap();
        assert_eq!(map.name, "TEST");
    }

    // ---- multiple operations sequence ----

    #[test]
    fn full_gameplay_sequence() {
        let mut engine = DoomEngine::default();
        engine.move_forward(1.0);
        engine.strafe(0.5);
        engine.look(0.1, 0.0);
        engine.update(DOOM_TICK_SECS * 3.0);
        engine.fire();
        engine.toggle_run();
        engine.toggle_noclip();
        engine.toggle_god_mode();
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 1);
        assert!(engine.time > 0.0);
        assert!(engine.player.running);
        assert!(engine.player.noclip);
        assert!(engine.player.god_mode);
    }

    // ---- draw_line_fb: additional Bresenham edge cases ----

    #[test]
    fn draw_line_reverse_horizontal() {
        let mut fb = DoomFramebuffer::new(20, 10);
        let color = PackedRgba::rgb(255, 0, 0);
        draw_line_fb(&mut fb, 8, 5, 2, 5, color);
        for x in 2..=8 {
            assert_eq!(fb.get_pixel(x, 5), color, "pixel at ({x}, 5)");
        }
    }

    #[test]
    fn draw_line_reverse_vertical() {
        let mut fb = DoomFramebuffer::new(10, 20);
        let color = PackedRgba::rgb(0, 255, 0);
        draw_line_fb(&mut fb, 5, 8, 5, 2, color);
        for y in 2..=8 {
            assert_eq!(fb.get_pixel(5, y), color, "pixel at (5, {y})");
        }
    }

    #[test]
    fn draw_line_steep_slope() {
        let mut fb = DoomFramebuffer::new(10, 20);
        let color = PackedRgba::rgb(128, 128, 0);
        draw_line_fb(&mut fb, 2, 1, 4, 10, color);
        // Start and end must be set
        assert_eq!(fb.get_pixel(2, 1), color);
        assert_eq!(fb.get_pixel(4, 10), color);
    }

    #[test]
    fn draw_line_gentle_slope() {
        let mut fb = DoomFramebuffer::new(20, 10);
        let color = PackedRgba::rgb(0, 128, 128);
        draw_line_fb(&mut fb, 1, 2, 10, 4, color);
        assert_eq!(fb.get_pixel(1, 2), color);
        assert_eq!(fb.get_pixel(10, 4), color);
    }

    #[test]
    fn draw_line_at_origin() {
        let mut fb = DoomFramebuffer::new(10, 10);
        let color = PackedRgba::rgb(200, 200, 200);
        draw_line_fb(&mut fb, 0, 0, 0, 0, color);
        assert_eq!(fb.get_pixel(0, 0), color);
    }

    #[test]
    fn draw_line_reverse_diagonal() {
        let mut fb = DoomFramebuffer::new(10, 10);
        let color = PackedRgba::rgb(100, 50, 200);
        draw_line_fb(&mut fb, 7, 7, 2, 2, color);
        assert_eq!(fb.get_pixel(7, 7), color);
        assert_eq!(fb.get_pixel(2, 2), color);
        // All diagonal pixels should be set
        for i in 2..=7 {
            assert_eq!(fb.get_pixel(i, i), color, "pixel at ({i}, {i})");
        }
    }

    // ---- Lifecycle: additional edge cases ----

    #[test]
    fn lifecycle_zero_dt_update() {
        let mut engine = DoomEngine::default();
        engine.update(0.0);
        assert_eq!(engine.time, 0.0);
        assert_eq!(engine.frame, 0);
    }

    #[test]
    fn lifecycle_very_small_dt_no_tick() {
        let mut engine = DoomEngine::default();
        // dt much smaller than DOOM_TICK_SECS (~0.0286s) should not trigger a tick
        let tiny_dt = DOOM_TICK_SECS * 0.01;
        engine.player.mom_x = 100.0;
        let old_x = engine.player.x;
        engine.update(tiny_dt);
        assert!(engine.time > 0.0);
        // No tick fired, so player position unchanged by tick logic
        // (move_forward sets momentum, tick applies it)
        assert!(
            (engine.player.x - old_x).abs() < 0.01,
            "no tick should have fired"
        );
    }

    #[test]
    fn lifecycle_update_without_render() {
        let mut engine = DoomEngine::default();
        for _ in 0..10 {
            engine.update(DOOM_TICK_SECS);
        }
        assert!(engine.time > 0.0);
        assert_eq!(engine.frame, 0, "frame should not advance without render");
    }

    #[test]
    fn lifecycle_render_without_update() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 1);
        assert_eq!(engine.time, 0.0, "time should not advance without update");
    }

    #[test]
    fn lifecycle_fire_flash_fully_decays() {
        let mut engine = DoomEngine::default();
        engine.fire();
        assert!((engine.fire_flash - 1.0).abs() < f32::EPSILON);
        // Decay rate is 8.0/s, so 1.0/8.0 = 0.125s to fully decay
        engine.update(0.2);
        assert_eq!(engine.fire_flash, 0.0, "flash should be clamped to 0.0");
    }

    #[test]
    fn lifecycle_all_controls_in_sequence() {
        let mut engine = DoomEngine::default();
        engine.move_forward(1.0);
        engine.strafe(-1.0);
        engine.look(0.3, 0.1);
        engine.fire();
        engine.toggle_noclip();
        engine.toggle_god_mode();
        engine.toggle_run();
        engine.update(DOOM_TICK_SECS * 5.0);
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        engine.render(&mut painter, 60, 20, 1);
        assert_eq!(engine.frame, 2);
        assert!(engine.player.noclip);
        assert!(engine.player.god_mode);
        assert!(engine.player.running);
    }

    #[test]
    fn lifecycle_render_various_strides() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        for stride in [1, 2, 3, 4] {
            engine.render(&mut painter, 120, 40, stride);
        }
        assert_eq!(engine.frame, 4);
    }

    // ---- Overlay edge cases ----

    #[test]
    fn render_minimap_without_map_is_noop() {
        let mut engine = DoomEngine::new(); // No map loaded
        engine.show_minimap = true;
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
    }

    #[test]
    fn draw_crosshair_sets_arm_pixels() {
        let mut engine = DoomEngine {
            show_crosshair: true,
            show_minimap: false,
            ..DoomEngine::default()
        };
        let mut painter = Painter::new(
            engine.fb_width as u16 * 2,
            engine.fb_height as u16 * 2,
            crate::canvas::Mode::Braille,
        );
        engine.render(
            &mut painter,
            engine.fb_width as u16,
            engine.fb_height as u16,
            1,
        );

        let cx = engine.framebuffer.width / 2;
        let cy = engine.framebuffer.height / 2;
        let white = PackedRgba::rgb(255, 255, 255);
        // Crosshair arms extend 1..=3 pixels from center
        for i in 1..=3u32 {
            assert_eq!(engine.framebuffer.get_pixel(cx + i, cy), white);
            assert_eq!(engine.framebuffer.get_pixel(cx - i, cy), white);
            assert_eq!(engine.framebuffer.get_pixel(cx, cy + i), white);
            assert_eq!(engine.framebuffer.get_pixel(cx, cy - i), white);
        }
    }

    #[test]
    fn draw_muzzle_flash_zero_intensity_skipped() {
        let mut engine = DoomEngine {
            fire_flash: 0.0,
            show_crosshair: false,
            ..DoomEngine::default()
        };
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        // fire_flash == 0.0 means draw_muzzle_flash is never called
        assert_eq!(engine.frame, 1);
    }

    // ---- Framebuffer resize on render ----

    #[test]
    fn render_resizes_framebuffer_on_dimension_change() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(480, 320, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 240, 80, 1);
        let old_w = engine.framebuffer.width;
        let old_h = engine.framebuffer.height;

        // Change desired resolution
        engine.fb_width = 160;
        engine.fb_height = 100;
        engine.render(&mut painter, 80, 25, 1);
        assert_eq!(engine.framebuffer.width, 160);
        assert_eq!(engine.framebuffer.height, 100);
        assert!(
            engine.framebuffer.width != old_w || engine.framebuffer.height != old_h,
            "framebuffer should have been resized"
        );
        assert_eq!(engine.frame, 2);
    }

    // ---- Test map structure details ----

    #[test]
    fn test_map_has_four_sectors() {
        let map = generate_test_map();
        assert_eq!(map.sectors.len(), 4);
    }

    #[test]
    fn test_map_has_things_with_player_start() {
        let map = generate_test_map();
        assert!(!map.things.is_empty());
        let start = map.player_start();
        assert!(start.is_some());
        let (x, y, _angle) = start.unwrap();
        assert!((x).abs() < 0.01);
        assert!((y).abs() < 0.01);
    }

    // --- Additional coverage: game_tick, minimap edge cases, multi-tick ---

    #[test]
    fn game_tick_with_no_map_is_noop() {
        let mut engine = DoomEngine::new(); // no map
        engine.player.mom_x = 10.0;
        let old_x = engine.player.x;
        // Trigger enough updates for multiple game ticks
        engine.update(DOOM_TICK_SECS * 3.0);
        // Without map, game_tick does nothing → player doesn't move
        assert_eq!(engine.player.x, old_x, "no map means no tick processing");
    }

    #[test]
    fn multiple_game_ticks_in_single_update() {
        let mut engine = DoomEngine::default();
        engine.player.mom_x = 10.0;
        let old_x = engine.player.x;
        // Pass enough time for ~3 ticks
        engine.update(DOOM_TICK_SECS * 3.5);
        // Player should have moved due to multiple ticks
        assert!(
            (engine.player.x - old_x).abs() > 1.0,
            "multiple ticks should move player, dx={}",
            engine.player.x - old_x
        );
    }

    #[test]
    fn render_all_overlays_simultaneously() {
        let mut engine = DoomEngine {
            show_crosshair: true,
            show_minimap: true,
            ..Default::default()
        };
        engine.fire();
        let mut painter = Painter::new(480, 320, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 240, 80, 1);
        assert_eq!(engine.frame, 1);
    }

    #[test]
    fn test_map_sky_ceiling_sector() {
        let map = generate_test_map();
        // Sector 2 (north room) has F_SKY1 ceiling
        assert!(
            map.sectors[2].is_sky_ceiling(),
            "sector 2 should have sky ceiling"
        );
        assert!(
            !map.sectors[0].is_sky_ceiling(),
            "sector 0 should not have sky ceiling"
        );
    }

    #[test]
    fn test_map_two_sided_linedefs_present() {
        let map = generate_test_map();
        let two_sided_count = map.linedefs.iter().filter(|l| l.is_two_sided()).count();
        assert!(
            two_sided_count >= 3,
            "test map should have at least 3 two-sided linedefs, got {two_sided_count}"
        );
    }

    #[test]
    fn test_map_subsector_seg_ranges_valid() {
        let map = generate_test_map();
        for ss in &map.subsectors {
            let end = ss.first_seg + ss.num_segs as usize;
            assert!(
                end <= map.segs.len(),
                "subsector seg range {}-{} exceeds segs len {}",
                ss.first_seg,
                end,
                map.segs.len()
            );
        }
    }

    #[test]
    fn test_map_node_children_valid() {
        let map = generate_test_map();
        for (i, node) in map.nodes.iter().enumerate() {
            match node.right_child {
                map::NodeChild::Node(n) => assert!(
                    n < map.nodes.len(),
                    "node {i} right child node index {n} out of bounds"
                ),
                map::NodeChild::SubSector(s) => assert!(
                    s < map.subsectors.len(),
                    "node {i} right child subsector index {s} out of bounds"
                ),
            }
            match node.left_child {
                map::NodeChild::Node(n) => assert!(
                    n < map.nodes.len(),
                    "node {i} left child node index {n} out of bounds"
                ),
                map::NodeChild::SubSector(s) => assert!(
                    s < map.subsectors.len(),
                    "node {i} left child subsector index {s} out of bounds"
                ),
            }
        }
    }

    #[test]
    fn render_player_rotation_no_crash() {
        let mut engine = DoomEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        // Render at various player angles
        for angle in [0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0] {
            engine.player.angle = angle;
            engine.render(&mut painter, 120, 40, 1);
        }
        assert_eq!(engine.frame, 7);
    }

    #[test]
    fn engine_debug_impl() {
        let engine = DoomEngine::default();
        let debug_str = format!("{:?}", engine);
        assert!(!debug_str.is_empty());
        assert!(debug_str.contains("DoomEngine"));
    }

    #[test]
    fn test_and_e1m1_maps_visit_all_subsectors_and_support_jump_and_combat() {
        // 1. Both test map (4 sectors) and E1M1 Hangar (12 sectors including nukage escape steps)
        //    must visit EVERY subsector via bsp_traverse.
        for (map, expected_ss) in [
            (generate_test_map(), 4usize),
            (generate_e1m1_map(), 12usize),
        ] {
            assert_eq!(map.subsectors.len(), expected_ss);
            let mut visited = std::collections::HashSet::new();
            bsp::bsp_traverse(&map, 0.0, 0.0, &mut |ss| {
                visited.insert(ss);
                true
            });
            assert_eq!(
                visited.len(),
                expected_ss,
                "map {} left unreachable subsectors: visited {:?}",
                map.name,
                visited
            );
        }

        // 2. Verify E1M1 room traversal, jumping, weapon hitscan, and tiny-FB safety.
        let mut engine = DoomEngine::new();
        engine.load_e1m1_map();
        assert_eq!(engine.player.floor_z, 0.0);
        engine.jump();
        assert!(!engine.player.on_ground);
        for _ in 0..30 {
            engine.update(DOOM_TICK_SECS);
        }
        assert!(engine.player.on_ground);

        // Aim at the Trooper straight ahead in the East stairway (268, 0) and fire until defeated.
        engine.player.angle = 0.0;
        let initial_kills = engine.kills;
        for _ in 0..4 {
            engine.fire();
            engine.update(0.6);
        }
        assert!(
            engine.kills > initial_kills,
            "firing straight east at E1M1 spawn should hit and defeat target"
        );

        // Tiny framebuffer with all overlays enabled must never panic.
        engine.set_resolution(20, 12);
        engine.show_minimap = true;
        engine.show_crosshair = true;
        engine.fire();
        let mut tiny_painter = Painter::new(20, 12, crate::canvas::Mode::HalfBlock);
        engine.render(&mut tiny_painter, 20, 12, 1);
        assert!(engine.last_stats.subsectors_rendered > 0);
    }

    #[test]
    fn e1m1_nukage_pit_has_walkable_escape_stairs_and_cliff_occludes_shots() {
        let mut engine = DoomEngine::new();
        engine.load_e1m1_map();

        // Place player in North Nukage Pit (floor = -16), facing west toward escape step (floor = +8)
        engine.player.spawn(480.0, 210.0, std::f32::consts::PI);
        engine.player.floor_z = -16.0;
        engine.player.view_z = -16.0 + PLAYER_VIEW_HEIGHT;
        engine.set_wish_move(1.0, 0.0);
        for _ in 0..40 {
            engine.update(DOOM_TICK_SECS);
        }
        assert!(
            engine.player.floor_z >= 8.0,
            "player should walk onto escape step out of North Nukage Pit, got floor_z={}",
            engine.player.floor_z
        );

        // Now turn south toward the Central Bridge Hall (floor = +32) and walk up without jumping
        engine.player.angle = -std::f32::consts::FRAC_PI_2;
        for _ in 0..40 {
            engine.update(DOOM_TICK_SECS);
        }
        assert!(
            engine.player.floor_z >= 32.0,
            "player should walk from escape step up onto bridge hall, got floor_z={}",
            engine.player.floor_z
        );

        // Verify 3D raycast blocks shots from the pit floor (-16 + 20 = +4) through the +32 bridge cliff
        let map = engine.map.as_ref().unwrap();
        let wall_d = raycast_wall_3d(map, 500.0, 220.0, 4.0, 0.0, -1.0, 0.0);
        assert!(
            (wall_d - 60.0).abs() < 2.0,
            "3D ray from pit below ledge should hit the +32 cliff at y=160 (dist ~60), got {wall_d}"
        );
    }

    #[test]
    fn doom_attract_mode_moves_camera_and_yields_to_player() {
        let mut engine = DoomEngine::new();
        engine.load_e1m1_map();
        engine.set_attract_mode(true);
        let start_x = engine.player.x;
        for _ in 0..30 {
            engine.update(1.0 / 60.0);
        }
        assert!(
            (engine.player.x - start_x).abs() > 10.0,
            "attract mode should advance through E1M1"
        );
        engine.engage_player_control();
        assert!(!engine.is_attract_mode());
    }

    #[test]
    fn doom_attract_mode_progresses_past_entry_barrel_and_reset_clears_state() {
        let mut engine = DoomEngine::new();
        engine.load_e1m1_map();
        engine.set_attract_mode(true);
        let mut max_x = engine.player.x;
        // 6 seconds of attract mode must clear the initial barrel/trooper and advance down the hall
        for _ in 0..360 {
            engine.update(1.0 / 60.0);
            max_x = max_x.max(engine.player.x);
        }
        assert!(
            max_x > 140.0,
            "attract mode should not softlock at entry barrel, max_x={max_x}"
        );

        // Mutate transient run state and verify load_e1m1_map resets everything cleanly
        engine.dead_timer = 1.5;
        engine.exit_reached = true;
        engine.weapon = 2;
        engine.player.health = 0;
        engine.load_e1m1_map();
        assert_eq!(engine.dead_timer, 0.0);
        assert!(!engine.exit_reached);
        assert_eq!(engine.weapon, 1);
        assert_eq!(engine.player.health, 100);
    }

    #[test]
    fn doom_raycast_3d_stops_on_floor_and_ceiling_planes() {
        let mut engine = DoomEngine::new();
        engine.load_e1m1_map();
        let map = engine.map.as_ref().unwrap();
        // Steep downward ray from (0, 0, 41) with slope -1.0 must hit floor z=0 at t ~= 41
        let d_floor = raycast_wall_3d(map, 0.0, 0.0, 41.0, 1.0, 0.0, -1.0);
        assert!(
            (d_floor - 41.0).abs() < 2.0,
            "pitched downward ray should hit floor at dist ~41, got {d_floor}"
        );
    }
}
