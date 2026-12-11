//! Quake engine for FrankenTUI.
//!
//! A pure-Rust 3D renderer implementing Quake 1's core rendering and physics,
//! designed to run as a terminal visual effect. Renders into a framebuffer
//! that is blitted to a Painter for terminal output.
//!
//! # Architecture
//! ```text
//! Procedural Map → Face Sorting → Triangle Rasterizer → Framebuffer → Painter
//! ```
//!
//! Ported from Quake 1 source (id Software GPL):
//! - Physics: sv_move.c, sv_phys.c
//! - BSP types: bspfile.h
//! - Constants: quakedef.h, sv_phys.c
//! - Rendering: r_main.c, r_edge.c (adapted for face-based rasterization)

#![forbid(unsafe_code)]

pub mod bsp_types;
pub mod constants;
pub mod framebuffer;
pub mod map;
pub mod player;
pub mod renderer;

use ftui_render::cell::PackedRgba;

use crate::canvas::Painter;

use self::constants::*;
use self::framebuffer::QuakeFramebuffer;
use self::map::QuakeMap;
use self::player::Player;
use self::renderer::{QuakeLight, QuakeRenderer, QuakeSprite, QuakeSpriteKind, RenderStats};

/// Interactive world entity in the Quake engine (torches, slipgate, monsters, pickups).
#[derive(Debug, Clone)]
struct QuakeEntity {
    x: f32,
    y: f32,
    z: f32,
    kind: QuakeSpriteKind,
    hp: i32,
    alive: bool,
    hit_flash: f32,
    anim_phase: f32,
    attack_timer: f32,
    attack_cooldown: f32,
    alerted: bool,
}

/// Active flying Quake projectile (player rockets, nails, monster energy bolts).
#[derive(Debug, Clone, Copy)]
struct QuakeProjectile {
    x: f32,
    y: f32,
    z: f32,
    vx: f32,
    vy: f32,
    vz: f32,
    kind: QuakeSpriteKind,
    from_player: bool,
    damage: i32,
    splash_radius: f32,
    life: f32,
}

/// Transient visual effect (rocket explosion or wall impact spark).
#[derive(Debug, Clone, Copy)]
struct QuakeEffect {
    x: f32,
    y: f32,
    z: f32,
    kind: QuakeSpriteKind,
    progress: f32,
    speed: f32,
}

/// The main Quake engine, encapsulating all state.
#[derive(Debug)]
pub struct QuakeEngine {
    /// Parsed map data.
    map: Option<QuakeMap>,
    /// Player state.
    pub player: Player,
    /// Renderer state.
    renderer: QuakeRenderer,
    /// Framebuffer for intermediate rendering.
    framebuffer: QuakeFramebuffer,
    /// Game clock accumulator for fixed-rate game ticks.
    tick_accumulator: f64,
    /// Frame counter.
    pub frame: u64,
    /// Total elapsed time.
    pub time: f64,
    /// Muzzle flash intensity (0.0-1.0).
    pub fire_flash: f32,
    /// Weapon recoil kick (0.0-1.0).
    pub weapon_recoil: f32,
    /// Weapon fire cooldown in seconds.
    fire_cooldown: f32,
    /// Active weapon slot (0 = Super Shotgun, 1 = Nailgun, 2 = Rocket Launcher).
    pub weapon: u8,
    /// Alternating barrel phase for Nailgun.
    nail_side: f32,
    /// Shell/nail/rocket ammunition count.
    pub ammo: i32,
    /// Monsters fragged on this map.
    pub kills: u32,
    /// Total monsters spawned on this map.
    pub total_enemies: u32,
    /// Crosshair hit-confirmation flash (0.0-1.0).
    pub hit_marker: f32,
    /// Crimson pain flash (0.0-1.0).
    pub pain_flash: f32,
    /// Gold pickup flash (0.0-1.0).
    pub pickup_flash: f32,
    /// Molten lava burn tint (0.0-1.0).
    pub lava_flash: f32,
    /// Periodic lava burn tick timer.
    lava_tick: f32,
    /// Death respawn countdown.
    dead_timer: f32,
    /// Normalized desired movement applied inside 72 Hz `game_tick`.
    wish_fwd: f32,
    wish_strafe: f32,
    /// Live attract-mode demo patrol toggle.
    attract_mode: bool,
    attract_wp: usize,
    attract_fire_cd: f32,
    attract_stuck_timer: f32,
    attract_last_pos: [f32; 2],
    /// World entities (torches, slipgate, monsters, pickups).
    entities: Vec<QuakeEntity>,
    /// Active flying rockets, nails, and monster bolts.
    projectiles: Vec<QuakeProjectile>,
    /// Active transient explosions & impact sparks.
    effects: Vec<QuakeEffect>,
    /// Reusable sprite submission buffer.
    sprite_buf: Vec<QuakeSprite>,
    /// Reusable dynamic point-light submission buffer.
    light_buf: Vec<QuakeLight>,
    /// Show minimap overlay.
    pub show_minimap: bool,
    /// Show crosshair.
    pub show_crosshair: bool,
    /// Cached render stats from last frame.
    pub last_stats: RenderStats,
    /// Framebuffer resolution width.
    fb_width: u32,
    /// Framebuffer resolution height.
    fb_height: u32,
}

impl QuakeEngine {
    /// Create a new Quake engine (no map loaded).
    pub fn new() -> Self {
        let fb_width = SCREENWIDTH;
        let fb_height = SCREENHEIGHT;

        Self {
            map: None,
            player: Player::default(),
            renderer: QuakeRenderer::new(fb_width, fb_height),
            framebuffer: QuakeFramebuffer::new(fb_width, fb_height),
            tick_accumulator: 0.0,
            frame: 0,
            time: 0.0,
            fire_flash: 0.0,
            weapon_recoil: 0.0,
            fire_cooldown: 0.0,
            weapon: 0, // Classic Super Shotgun
            nail_side: 1.0,
            ammo: 50,
            kills: 0,
            total_enemies: 0,
            hit_marker: 0.0,
            pain_flash: 0.0,
            pickup_flash: 0.0,
            lava_flash: 0.0,
            lava_tick: 0.0,
            dead_timer: 0.0,
            wish_fwd: 0.0,
            wish_strafe: 0.0,
            attract_mode: false,
            attract_wp: 0,
            attract_fire_cd: 1.4,
            attract_stuck_timer: 0.0,
            attract_last_pos: [0.0, 0.0],
            entities: Vec::new(),
            projectiles: Vec::new(),
            effects: Vec::new(),
            sprite_buf: Vec::new(),
            light_buf: Vec::new(),
            show_minimap: false,
            show_crosshair: true,
            last_stats: RenderStats::default(),
            fb_width,
            fb_height,
        }
    }

    /// Reset all transient combat, weapon, timer, and attract-mode state.
    fn reset_run_state(&mut self) {
        self.player.health = 100;
        self.player.armor = 50;
        self.weapon = 0; // Classic Super Shotgun
        self.nail_side = 1.0;
        self.ammo = 50;
        self.kills = 0;
        self.tick_accumulator = 0.0;
        self.fire_flash = 0.0;
        self.weapon_recoil = 0.0;
        self.fire_cooldown = 0.0;
        self.hit_marker = 0.0;
        self.pain_flash = 0.0;
        self.pickup_flash = 0.0;
        self.lava_flash = 0.0;
        self.lava_tick = 0.0;
        self.dead_timer = 0.0;
        self.wish_fwd = 0.0;
        self.wish_strafe = 0.0;
        self.attract_wp = 0;
        self.attract_fire_cd = 1.4;
        self.attract_stuck_timer = 0.0;
        self.attract_last_pos = [self.player.pos[0], self.player.pos[1]];
    }

    /// Load the procedural E1M1-style Slipgate Complex map with torches, Slipgate, and monsters.
    pub fn load_test_map(&mut self) {
        let map = map::generate_e1m1();
        let (px, py, pz, pyaw) = map.player_start();
        self.player.spawn(px, py, pz, pyaw);
        self.reset_run_state();
        self.spawn_e1m1_entities();
        self.map = Some(map);
    }

    /// Populate iconic Slipgate Complex torches, dimensional portal, monsters, and crates.
    fn spawn_e1m1_entities(&mut self) {
        self.entities.clear();
        self.projectiles.clear();
        self.effects.clear();

        let mut push = |x: f32, y: f32, z: f32, kind: QuakeSpriteKind, hp: i32, idx: usize| {
            self.entities.push(QuakeEntity {
                x,
                y,
                z,
                kind,
                hp,
                alive: true,
                hit_flash: 0.0,
                anim_phase: idx as f32 * 0.9,
                attack_timer: 0.0,
                attack_cooldown: 1.5 + (idx % 4) as f32 * 0.4,
                alerted: false,
            });
        };

        // Glowing Slipgate portal behind/beside spawn + flanking wall torches along the entry hall
        push(42.0, 128.0, 0.0, QuakeSpriteKind::Slipgate, 999, 0);
        push(236.0, 48.0, 44.0, QuakeSpriteKind::Torch, 999, 1);
        push(236.0, 208.0, 44.0, QuakeSpriteKind::Torch, 999, 2);
        push(352.0, 78.0, 44.0, QuakeSpriteKind::Torch, 999, 3);
        push(352.0, 178.0, 44.0, QuakeSpriteKind::Torch, 999, 4);
        // Central Hub courtyard torches mounted cleanly outside the 4 pillar faces
        push(552.0, -48.0, 20.0, QuakeSpriteKind::Torch, 999, 5);
        push(744.0, -48.0, 20.0, QuakeSpriteKind::Torch, 999, 6);
        push(552.0, 144.0, 20.0, QuakeSpriteKind::Torch, 999, 7);
        push(744.0, 144.0, 20.0, QuakeSpriteKind::Torch, 999, 8);
        // North & South chamber torches
        push(608.0, 560.0, 32.0, QuakeSpriteKind::Torch, 999, 9);
        push(608.0, -448.0, 92.0, QuakeSpriteKind::Torch, 999, 10);

        // Monsters guarding the Slipgate Complex
        push(360.0, 128.0, 0.0, QuakeSpriteKind::Grunt, 40, 11); // Entry corridor guard (immediately visible!)
        push(640.0, 64.0, 32.0, QuakeSpriteKind::Ogre, 110, 12); // Central hub shrine Ogre
        push(680.0, -40.0, -32.0, QuakeSpriteKind::Grunt, 40, 13); // South hub patrol
        push(608.0, 520.0, -16.0, QuakeSpriteKind::Fiend, 85, 14); // North gothic chamber Fiend
        push(1180.0, 32.0, 32.0, QuakeSpriteKind::Ogre, 110, 15); // Lava bridge guardian Ogre
        push(608.0, -460.0, 48.0, QuakeSpriteKind::Fiend, 85, 16); // South shrine Fiend

        // Health & Ammo crates
        push(180.0, 48.0, 0.0, QuakeSpriteKind::AmmoBox, 1, 17);
        push(180.0, 208.0, 0.0, QuakeSpriteKind::HealthPack, 1, 18);
        push(640.0, 180.0, -32.0, QuakeSpriteKind::HealthPack, 1, 19);
        push(920.0, 32.0, 32.0, QuakeSpriteKind::AmmoBox, 1, 20);

        self.total_enemies = self
            .entities
            .iter()
            .filter(|e| {
                matches!(
                    e.kind,
                    QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                )
            })
            .count() as u32;
    }

    /// Respawn the player at the map start and reset entities.
    pub fn reset(&mut self) {
        if let Some(ref map) = self.map {
            let (px, py, pz, pyaw) = map.player_start();
            self.player.spawn(px, py, pz, pyaw);
        } else {
            self.load_test_map();
            return;
        }
        self.reset_run_state();
        self.spawn_e1m1_entities();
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

    /// Set continuous normalized movement `(-1.0..=1.0)` applied via `SV_Accelerate`
    /// inside the fixed 72 Hz physics tick.
    pub fn set_wish_move(&mut self, forward: f32, strafe: f32) {
        self.wish_fwd = forward.clamp(-1.0, 1.0);
        self.wish_strafe = strafe.clamp(-1.0, 1.0);
    }

    /// Select Quake weapon slot (`0 = Shotgun`, `1 = Nailgun`, `2 = Rocket`).
    pub fn set_weapon(&mut self, slot: u8) {
        self.weapon = slot.min(2);
    }

    /// Human-readable active weapon name.
    pub fn weapon_name(&self) -> &'static str {
        match self.weapon {
            0 => "Shotgun",
            1 => "Nailgun",
            _ => "Rocket",
        }
    }

    /// Set internal framebuffer resolution (clamped to sane bounds).
    pub fn set_resolution(&mut self, width: u32, height: u32) {
        self.fb_width = width.clamp(16, 640);
        self.fb_height = height.clamp(12, 400);
    }

    /// Set vertical pixel aspect multiplier for terminal character cells.
    pub fn set_pixel_aspect(&mut self, aspect: f32) {
        self.renderer.set_pixel_aspect(aspect);
    }

    /// Update the engine with the given delta time in seconds.
    pub fn update(&mut self, dt: f64) {
        let dt = dt.clamp(0.0, 0.25);
        self.time += dt;
        let dt_f = dt as f32;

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

        if self.attract_mode && self.map.is_some() {
            self.step_attract_mode(dt_f);
        }

        // Accumulate time for fixed-rate game ticks (Quake runs at 72 Hz).
        self.tick_accumulator += dt;
        let mut ticks = 0u32;
        while self.tick_accumulator >= TICK_SECS && ticks < 10 {
            self.tick_accumulator -= TICK_SECS;
            self.game_tick();
            ticks += 1;
        }
        if ticks >= 10 {
            self.tick_accumulator = 0.0;
        }

        if self.fire_flash > 0.0 {
            self.fire_flash = (self.fire_flash - dt_f * 8.0).max(0.0);
        }
        if self.weapon_recoil > 0.0 {
            self.weapon_recoil = (self.weapon_recoil - dt_f * 5.0).max(0.0);
        }
        if self.fire_cooldown > 0.0 {
            self.fire_cooldown = (self.fire_cooldown - dt_f).max(0.0);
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
        if self.lava_flash > 0.0 {
            self.lava_flash = (self.lava_flash - dt_f * 2.0).max(0.0);
        }

        // Lava hazard check
        if let Some(map) = &self.map
            && !self.player.noclip
            && self.player.on_ground
            && map.is_lava_at(self.player.pos[0], self.player.pos[1], self.player.pos[2])
        {
            self.lava_flash = self.lava_flash.max(0.45);
            self.lava_tick += dt_f;
            if self.lava_tick >= 0.65 {
                self.lava_tick = 0.0;
                self.apply_player_damage(10);
            }
        } else {
            self.lava_tick = 0.0;
        }

        // Advance visual explosions & sparks
        for fx in &mut self.effects {
            fx.progress += dt_f * fx.speed;
        }
        self.effects.retain(|fx| fx.progress < 1.0);

        // Advance flying rockets, nails, and monster shots
        self.step_projectiles(dt_f);

        // Advance monster AI & pickups
        self.step_entities(dt_f);
    }

    fn apply_player_damage(&mut self, amount: i32) {
        if amount <= 0 || self.attract_mode || self.dead_timer > 0.0 {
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

    /// Drive a scenic live Quake Slipgate Complex demo patrol until player input.
    fn step_attract_mode(&mut self, dt_f: f32) {
        const WAYPOINTS: [(f32, f32); 7] = [
            (240.0, 128.0),
            (490.0, 128.0),
            (510.0, 64.0),
            (720.0, 32.0),
            (960.0, 32.0),
            (740.0, 180.0), // Clear north route past Hub Shrine and pillars
            (510.0, 128.0),
        ];

        let moved = ((self.player.pos[0] - self.attract_last_pos[0]).powi(2)
            + (self.player.pos[1] - self.attract_last_pos[1]).powi(2))
        .sqrt();
        if moved > 14.0 {
            self.attract_last_pos = [self.player.pos[0], self.player.pos[1]];
            self.attract_stuck_timer = 0.0;
        } else {
            self.attract_stuck_timer += dt_f;
            if self.attract_stuck_timer > 4.0 {
                self.attract_wp = (self.attract_wp + 1) % WAYPOINTS.len();
                self.attract_stuck_timer = 0.0;
                self.attract_last_pos = [self.player.pos[0], self.player.pos[1]];
            }
        }

        let (wx, wy) = WAYPOINTS[self.attract_wp % WAYPOINTS.len()];
        let dx = wx - self.player.pos[0];
        let dy = wy - self.player.pos[1];
        if (dx * dx + dy * dy).sqrt() < 48.0 {
            self.attract_wp = (self.attract_wp + 1) % WAYPOINTS.len();
            self.attract_stuck_timer = 0.0;
        }

        let eye = self.player.eye_pos();
        let cy = self.player.yaw.cos();
        let sy = self.player.yaw.sin();

        // Check for a live monster directly blocking our path with clear 3D LOS.
        let mut blocking_monster: Option<(f32, [f32; 3])> = None;
        for e in &self.entities {
            if !e.alive
                || !matches!(
                    e.kind,
                    QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                )
            {
                continue;
            }
            let edx = e.x - eye[0];
            let edy = e.y - eye[1];
            let edz = (e.z + 28.0) - eye[2];
            let d_fwd = edx * cy + edy * sy;
            let d_side = (-edx * sy + edy * cy).abs();
            if d_fwd <= 8.0 || d_fwd >= 145.0 || d_side >= 58.0 || edz.abs() > 110.0 {
                continue;
            }
            let dist = (edx * edx + edy * edy + edz * edz).sqrt().max(1.0);
            let has_los = self.map.as_ref().is_none_or(|m| {
                m.raycast(eye, [edx / dist, edy / dist, edz / dist], dist) > dist - 14.0
            });
            if has_los && blocking_monster.is_none_or(|(best_d, _)| dist < best_d) {
                blocking_monster = Some((dist, [e.x, e.y, e.z + 28.0]));
            }
        }

        let (desired_yaw, desired_pitch) = if let Some((_, target)) = blocking_monster {
            let tdx = target[0] - eye[0];
            let tdy = target[1] - eye[1];
            let tdz = target[2] - eye[2];
            let horiz = (tdx * tdx + tdy * tdy).sqrt().max(1.0);
            // Positive pitch looks DOWN in quake/player.rs (`forward.z = -sin(pitch)`).
            (
                tdy.atan2(tdx).rem_euclid(std::f32::consts::TAU),
                (-tdz).atan2(horiz).clamp(-0.65, 0.65),
            )
        } else {
            (dy.atan2(dx).rem_euclid(std::f32::consts::TAU), 0.0)
        };

        let mut diff = desired_yaw - self.player.yaw;
        if diff > std::f32::consts::PI {
            diff -= std::f32::consts::TAU;
        } else if diff < -std::f32::consts::PI {
            diff += std::f32::consts::TAU;
        }
        let turn_rate = if blocking_monster.is_some() { 3.0 } else { 1.7 };
        let pitch_step = (desired_pitch - self.player.pitch) * (dt_f * 5.0).min(1.0);
        self.player
            .look(diff.clamp(-turn_rate * dt_f, turn_rate * dt_f), pitch_step);

        self.wish_fwd = if blocking_monster.is_some() {
            0.0
        } else if diff.abs() < 0.65 {
            0.55
        } else {
            0.18
        };
        self.wish_strafe = 0.0;

        self.attract_fire_cd = (self.attract_fire_cd - dt_f).max(0.0);
        if self.attract_fire_cd <= 0.0 {
            let fwd = self.player.forward();
            let mut best_target_dist: Option<f32> = None;
            for e in &self.entities {
                if !e.alive
                    || !matches!(
                        e.kind,
                        QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                    )
                {
                    continue;
                }
                let edx = e.x - eye[0];
                let edy = e.y - eye[1];
                let edz = (e.z + 28.0) - eye[2];
                let along = edx * fwd[0] + edy * fwd[1] + edz * fwd[2];
                if along <= 8.0 || along >= 420.0 {
                    continue;
                }
                let sx = edx - fwd[0] * along;
                let sy_off = edy - fwd[1] * along;
                let sz = edz - fwd[2] * along;
                let perp = (sx * sx + sy_off * sy_off).sqrt();
                if perp > (along * 0.11).max(20.0) || sz.abs() > (along * 0.12).max(34.0) {
                    continue;
                }
                let dist = (edx * edx + edy * edy + edz * edz).sqrt().max(1.0);
                let has_los = self.map.as_ref().is_none_or(|m| {
                    m.raycast(eye, [edx / dist, edy / dist, edz / dist], dist) > dist - 14.0
                });
                if has_los && best_target_dist.is_none_or(|bd| along < bd) {
                    best_target_dist = Some(along);
                }
            }
            if let Some(target_dist) = best_target_dist {
                // Avoid point-blank rocket self-damage when a monster is close.
                self.weapon = if target_dist >= 120.0 && (self.frame / 90).is_multiple_of(2) {
                    2
                } else {
                    0
                };
                self.fire();
                self.attract_fire_cd = 1.4;
            }
        }
    }

    fn step_projectiles(&mut self, dt_f: f32) {
        let mut explosions: Vec<(f32, f32, f32, i32, f32)> = Vec::new();
        let mut player_dmg = 0i32;

        let mut i = 0;
        while i < self.projectiles.len() {
            let mut p = self.projectiles[i];
            p.life -= dt_f;
            let nx = p.x + p.vx * dt_f;
            let ny = p.y + p.vy * dt_f;
            let nz = p.z + p.vz * dt_f;

            let seg_dx = nx - p.x;
            let seg_dy = ny - p.y;
            let seg_dz = nz - p.z;
            let seg_len = (seg_dx * seg_dx + seg_dy * seg_dy + seg_dz * seg_dz).sqrt();
            let dir = if seg_len > 1e-4 {
                [seg_dx / seg_len, seg_dy / seg_len, seg_dz / seg_len]
            } else {
                [0.0, 0.0, 0.0]
            };

            let wall_d = if seg_len > 1e-4 {
                self.map
                    .as_ref()
                    .map_or(f32::MAX, |m| m.raycast([p.x, p.y, p.z], dir, seg_len + 6.0))
            } else {
                f32::MAX
            };
            let hit_wall = wall_d <= seg_len + 4.0;
            let max_hit_t = seg_len.min(wall_d.max(0.0));

            let mut hit_entity: Option<(usize, f32)> = None;
            if p.from_player {
                for (ei, ent) in self.entities.iter().enumerate() {
                    if !ent.alive
                        || !matches!(
                            ent.kind,
                            QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                        )
                    {
                        continue;
                    }
                    let proj = if seg_len > 1e-4 {
                        ((ent.x - p.x) * dir[0]
                            + (ent.y - p.y) * dir[1]
                            + ((ent.z + 28.0) - p.z) * dir[2])
                            .clamp(0.0, max_hit_t)
                    } else {
                        0.0
                    };
                    let cx = p.x + dir[0] * proj;
                    let cy = p.y + dir[1] * proj;
                    let cz = p.z + dir[2] * proj;
                    let dx = cx - ent.x;
                    let dy = cy - ent.y;
                    let dz = cz - (ent.z + 28.0);
                    if proj < wall_d
                        && dx * dx + dy * dy < 28.0 * 28.0
                        && dz.abs() < 34.0
                        && hit_entity.is_none_or(|(_, bt)| proj < bt)
                    {
                        hit_entity = Some((ei, proj));
                    }
                }
            }

            let hit_player_t = if !p.from_player {
                let proj = if seg_len > 1e-4 {
                    ((self.player.pos[0] - p.x) * dir[0]
                        + (self.player.pos[1] - p.y) * dir[1]
                        + ((self.player.pos[2] + 30.0) - p.z) * dir[2])
                        .clamp(0.0, max_hit_t)
                } else {
                    0.0
                };
                let cx = p.x + dir[0] * proj;
                let cy = p.y + dir[1] * proj;
                let cz = p.z + dir[2] * proj;
                let dx = cx - self.player.pos[0];
                let dy = cy - self.player.pos[1];
                let dz = cz - (self.player.pos[2] + 30.0);
                if proj < wall_d && dx * dx + dy * dy < 24.0 * 24.0 && dz.abs() < 34.0 {
                    Some(proj)
                } else {
                    None
                }
            } else {
                None
            };

            if hit_entity.is_some() || hit_player_t.is_some() || hit_wall || p.life <= 0.0 {
                let impact_t = if let Some((_, t)) = hit_entity {
                    t
                } else if let Some(t) = hit_player_t {
                    t
                } else if hit_wall {
                    (wall_d - 3.0).clamp(0.0, seg_len)
                } else {
                    seg_len
                };
                let ix = p.x + dir[0] * impact_t;
                let iy = p.y + dir[1] * impact_t;
                let iz = p.z + dir[2] * impact_t;
                if p.splash_radius > 0.0 {
                    explosions.push((ix, iy, iz, p.damage, p.splash_radius));
                } else {
                    if let Some((ei, _)) = hit_entity {
                        self.hit_marker = 1.0;
                        self.entities[ei].hit_flash = 1.0;
                        self.entities[ei].alerted = true;
                        self.entities[ei].hp -= p.damage;
                        if self.entities[ei].hp <= 0 {
                            self.entities[ei].alive = false;
                            self.kills += 1;
                        }
                    } else if hit_player_t.is_some() {
                        player_dmg += p.damage;
                    }
                    self.effects.push(QuakeEffect {
                        x: ix,
                        y: iy,
                        z: iz,
                        kind: QuakeSpriteKind::Spark,
                        progress: 0.0,
                        speed: 4.5,
                    });
                }
                self.projectiles.swap_remove(i);
            } else {
                p.x = nx;
                p.y = ny;
                p.z = nz;
                self.projectiles[i] = p;
                i += 1;
            }
        }

        if player_dmg > 0 {
            self.apply_player_damage(player_dmg);
        }

        for (ex, ey, ez, dmg, radius) in explosions {
            self.effects.push(QuakeEffect {
                x: ex,
                y: ey,
                z: ez,
                kind: QuakeSpriteKind::Explosion,
                progress: 0.0,
                speed: 2.6,
            });
            // Rocket splash damage to monsters (occluded by solid walls/pillars)
            for ent in &mut self.entities {
                if !ent.alive
                    || !matches!(
                        ent.kind,
                        QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                    )
                {
                    continue;
                }
                let dx = ent.x - ex;
                let dy = ent.y - ey;
                let dz = (ent.z + 28.0) - ez;
                let dist = (dx * dx + dy * dy + dz * dz).sqrt();
                if dist < radius {
                    let clear = dist < 24.0
                        || self.map.as_ref().is_none_or(|m| {
                            m.raycast([ex, ey, ez], [dx / dist, dy / dist, dz / dist], dist)
                                > dist - 14.0
                        });
                    if clear {
                        let falloff = (1.0 - dist / radius).clamp(0.2, 1.0);
                        self.hit_marker = 1.0;
                        ent.hit_flash = 1.0;
                        ent.alerted = true;
                        ent.hp -= (dmg as f32 * falloff) as i32;
                        if ent.hp <= 0 {
                            ent.alive = false;
                            self.kills += 1;
                        }
                    }
                }
            }
            // Classic Quake rocket-jump impulse + self-splash damage (occluded by walls)
            let pdx = self.player.pos[0] - ex;
            let pdy = self.player.pos[1] - ey;
            let pdz = (self.player.pos[2] + 24.0) - ez;
            let pdist = (pdx * pdx + pdy * pdy + pdz * pdz).sqrt();
            if pdist < radius {
                let clear = pdist < 24.0
                    || self.map.as_ref().is_none_or(|m| {
                        m.raycast([ex, ey, ez], [pdx / pdist, pdy / pdist, pdz / pdist], pdist)
                            > pdist - 14.0
                    });
                if clear {
                    let falloff = (1.0 - pdist / radius).clamp(0.0, 1.0);
                    let inv = 1.0 / pdist.max(1.0);
                    let push = 380.0 * falloff;
                    self.player.vel[0] += pdx * inv * push;
                    self.player.vel[1] += pdy * inv * push;
                    self.player.vel[2] += (pdz * inv * push + 220.0 * falloff).max(0.0);
                    if self.player.vel[2] > 60.0 {
                        self.player.on_ground = false;
                    }
                    self.apply_player_damage((24.0 * falloff) as i32);
                }
            }
        }
    }

    fn step_entities(&mut self, dt_f: f32) {
        let px = self.player.pos[0];
        let py = self.player.pos[1];
        let pz = self.player.pos[2] + 32.0;

        for idx in 0..self.entities.len() {
            let ent = &mut self.entities[idx];
            if ent.hit_flash > 0.0 {
                ent.hit_flash = (ent.hit_flash - dt_f * 6.0).max(0.0);
            }
            if ent.attack_timer > 0.0 {
                ent.attack_timer = (ent.attack_timer - dt_f).max(0.0);
            }
            if !ent.alive {
                continue;
            }

            // Pickups
            if matches!(
                ent.kind,
                QuakeSpriteKind::HealthPack | QuakeSpriteKind::AmmoBox
            ) {
                let dx = ent.x - px;
                let dy = ent.y - py;
                let dz = ent.z - self.player.pos[2];
                if dx * dx + dy * dy < 34.0 * 34.0 && dz.abs() < 44.0 {
                    let consumed = match ent.kind {
                        QuakeSpriteKind::HealthPack if self.player.health < 200 => {
                            self.player.health = (self.player.health + 25).min(200);
                            true
                        }
                        QuakeSpriteKind::AmmoBox if self.ammo < 100 => {
                            self.ammo = (self.ammo + 25).min(100);
                            true
                        }
                        _ => false,
                    };
                    if consumed {
                        self.pickup_flash = 0.6;
                        ent.alive = false;
                    }
                }
                continue;
            }

            if !matches!(
                ent.kind,
                QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
            ) {
                continue;
            }

            let dx = px - ent.x;
            let dy = py - ent.y;
            let dz = pz - (ent.z + 32.0);
            let dist = (dx * dx + dy * dy + dz * dz).sqrt().max(1e-3);
            let horiz = (dx * dx + dy * dy).sqrt().max(1e-3);
            let has_los = dist < 560.0
                && self.map.as_ref().is_some_and(|m| {
                    let dir = [dx / dist, dy / dist, dz / dist];
                    m.raycast([ent.x, ent.y, ent.z + 32.0], dir, dist) + 10.0 >= dist
                });
            if has_los {
                ent.alerted = true;
            }
            if !ent.alerted {
                ent.anim_phase += dt_f * 1.4;
                continue;
            }

            let min_range = match ent.kind {
                QuakeSpriteKind::Fiend => 72.0,
                QuakeSpriteKind::Ogre => 160.0,
                _ => 130.0,
            };
            if horiz > min_range {
                let speed = match ent.kind {
                    QuakeSpriteKind::Fiend => 78.0,
                    QuakeSpriteKind::Ogre => 46.0,
                    _ => 56.0,
                };
                let step = speed * dt_f;
                let nx = ent.x + (dx / horiz) * step;
                let ny = ent.y + (dy / horiz) * step;
                if let Some(map) = &self.map
                    && !map.point_in_solid(nx, ny, ent.z, 18.0)
                {
                    let nf = map.supportive_floor_at(nx, ny, ent.z);
                    if (nf - ent.z).abs() <= STEPSIZE && !map.is_lava_at(nx, ny, nf) {
                        ent.x = nx;
                        ent.y = ny;
                        ent.z = nf;
                        ent.anim_phase += dt_f * 6.5;
                    }
                }
            } else {
                ent.anim_phase += dt_f * 2.5;
            }

            ent.attack_cooldown -= dt_f;
            let in_attack_range = match ent.kind {
                QuakeSpriteKind::Fiend => horiz < 96.0 && dz.abs() < 56.0,
                _ => dist < 480.0,
            };
            if has_los && ent.attack_cooldown <= 0.0 && in_attack_range {
                ent.attack_timer = 0.35;
                match ent.kind {
                    QuakeSpriteKind::Ogre => {
                        ent.attack_cooldown = 2.6;
                        let spd = 250.0;
                        self.projectiles.push(QuakeProjectile {
                            x: ent.x + (dx / dist) * 20.0,
                            y: ent.y + (dy / dist) * 20.0,
                            z: ent.z + 34.0,
                            vx: (dx / dist) * spd,
                            vy: (dy / dist) * spd,
                            vz: (dz / dist) * spd,
                            kind: QuakeSpriteKind::Rocket,
                            from_player: false,
                            damage: 14,
                            splash_radius: 0.0,
                            life: 2.8,
                        });
                    }
                    QuakeSpriteKind::Grunt => {
                        ent.attack_cooldown = 2.1;
                        let spd = 340.0;
                        self.projectiles.push(QuakeProjectile {
                            x: ent.x + (dx / dist) * 18.0,
                            y: ent.y + (dy / dist) * 18.0,
                            z: ent.z + 34.0,
                            vx: (dx / dist) * spd,
                            vy: (dy / dist) * spd,
                            vz: (dz / dist) * spd,
                            kind: QuakeSpriteKind::Nail,
                            from_player: false,
                            damage: 7,
                            splash_radius: 0.0,
                            life: 2.0,
                        });
                    }
                    QuakeSpriteKind::Fiend => {
                        ent.attack_cooldown = 1.6;
                        self.apply_player_damage(10);
                    }
                    _ => {}
                }
            }
        }
    }

    /// Run one game tick (72 Hz).
    fn game_tick(&mut self) {
        let dt = TICK_SECS as f32;
        if self.wish_fwd.abs() > 1e-4 || self.wish_strafe.abs() > 1e-4 {
            self.player
                .accelerate_wish(self.wish_fwd, self.wish_strafe, dt);
        }
        // Split borrow: take map out to avoid &self + &mut self.player conflict
        if let Some(map) = self.map.take() {
            self.player.tick(&map, dt);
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
        let (painter_width, painter_height) = painter.size();
        let (target_width, target_height) =
            self.target_framebuffer_dims(painter_width, painter_height, stride);

        // Ensure framebuffer matches desired resolution
        if self.framebuffer.width != target_width || self.framebuffer.height != target_height {
            self.framebuffer.resize(target_width, target_height);
            self.renderer.resize(target_width, target_height);
        }

        // Render the scene
        let time = self.time as f32;
        let extra_light = if allow_lights { self.fire_flash } else { 0.0 };
        if let Some(map) = self.map.take() {
            self.sprite_buf.clear();
            self.light_buf.clear();

            // Prioritize dynamic explosions & flying rockets ahead of static ambient
            // torches/lava so bright combat flashes are never dropped by light caps.
            for fx in &self.effects {
                self.sprite_buf.push(QuakeSprite {
                    x: fx.x,
                    y: fx.y,
                    z: fx.z,
                    kind: fx.kind,
                    alive: true,
                    hit_flash: 0.0,
                    progress: fx.progress,
                    light: 1.0,
                    anim_phase: 0.0,
                    attacking: false,
                });
                if allow_lights && matches!(fx.kind, QuakeSpriteKind::Explosion) {
                    let s = (1.0 - fx.progress) * 1.25;
                    self.light_buf.push(QuakeLight {
                        x: fx.x,
                        y: fx.y,
                        z: fx.z,
                        r: 1.05 * s,
                        g: 0.52 * s,
                        b: 0.14 * s,
                        radius: 300.0,
                    });
                }
            }

            for p in &self.projectiles {
                self.sprite_buf.push(QuakeSprite {
                    x: p.x,
                    y: p.y,
                    z: p.z,
                    kind: p.kind,
                    alive: true,
                    hit_flash: 0.0,
                    progress: 0.0,
                    light: 1.0,
                    anim_phase: 0.0,
                    attacking: false,
                });
                if allow_lights && matches!(p.kind, QuakeSpriteKind::Rocket) {
                    self.light_buf.push(QuakeLight {
                        x: p.x,
                        y: p.y,
                        z: p.z,
                        r: 0.95,
                        g: 0.48,
                        b: 0.12,
                        radius: 210.0,
                    });
                }
            }

            // Lava chamber fiery molten under-glow lights
            if allow_lights {
                let lava_pulse = 0.88 + 0.14 * (time * 3.1).sin();
                self.light_buf.push(QuakeLight {
                    x: 1184.0,
                    y: -32.0,
                    z: -16.0,
                    r: 0.85 * lava_pulse,
                    g: 0.30 * lava_pulse,
                    b: 0.06,
                    radius: 340.0,
                });
            }

            for (i, ent) in self.entities.iter().enumerate() {
                if allow_lights && ent.alive {
                    match ent.kind {
                        QuakeSpriteKind::Torch => {
                            let flick = 0.86 + 0.18 * (time * 11.5 + i as f32 * 2.3).sin();
                            self.light_buf.push(QuakeLight {
                                x: ent.x,
                                y: ent.y,
                                z: ent.z + 24.0,
                                r: 0.72 * flick,
                                g: 0.40 * flick,
                                b: 0.12 * flick,
                                radius: 220.0,
                            });
                        }
                        QuakeSpriteKind::Slipgate => {
                            let pulse = 0.82 + 0.22 * (time * 4.2).sin();
                            self.light_buf.push(QuakeLight {
                                x: ent.x + 12.0,
                                y: ent.y,
                                z: ent.z + 48.0,
                                r: 0.36 * pulse,
                                g: 0.28 * pulse,
                                b: 0.85 * pulse,
                                radius: 240.0,
                            });
                        }
                        _ => {}
                    }
                }
                if !ent.alive
                    && matches!(
                        ent.kind,
                        QuakeSpriteKind::HealthPack | QuakeSpriteKind::AmmoBox
                    )
                {
                    continue;
                }
                self.sprite_buf.push(QuakeSprite {
                    x: ent.x,
                    y: ent.y,
                    z: ent.z,
                    kind: ent.kind,
                    alive: ent.alive,
                    hit_flash: ent.hit_flash,
                    progress: 0.0,
                    light: 0.92,
                    anim_phase: ent.anim_phase,
                    attacking: ent.attack_timer > 0.0,
                });
            }

            self.renderer.render_scene(
                &mut self.framebuffer,
                &map,
                &self.player,
                time,
                extra_light,
                &self.sprite_buf,
                &self.light_buf,
            );
            self.last_stats = self.renderer.stats.clone();
            self.map = Some(map);
        } else {
            self.framebuffer.clear();
        }

        // Draw first-person weapon viewmodel first, then anchor muzzle flash directly at barrel tip
        let muzzle_anchor = if self.map.is_some() {
            self.draw_weapon()
        } else {
            None
        };
        if self.fire_flash > 0.0 {
            if let Some((mx, my)) = muzzle_anchor {
                self.draw_muzzle_flash_at(mx, my);
            } else {
                self.draw_muzzle_flash();
            }
        }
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

    fn target_framebuffer_dims(
        &self,
        painter_width: u16,
        painter_height: u16,
        stride: usize,
    ) -> (u32, u32) {
        let stride = stride.max(1) as u32;
        if stride == 1 {
            return (self.fb_width, self.fb_height);
        }

        let sampled_width = u32::from(painter_width).div_ceil(stride).max(1);
        let sampled_height = u32::from(painter_height).div_ceil(stride).max(1);
        (
            sampled_width.min(self.fb_width).max(1),
            sampled_height.min(self.fb_height).max(1),
        )
    }

    // -------------------------------------------------------------------------
    // Player controls (matching Doom engine API)
    // -------------------------------------------------------------------------

    /// Move forward/backward (-1.0 to 1.0).
    pub fn move_forward(&mut self, amount: f32) {
        self.player.move_forward(amount);
    }

    /// Strafe left/right (-1.0 to 1.0).
    pub fn strafe(&mut self, amount: f32) {
        self.player.strafe(amount);
    }

    /// Look (yaw and pitch deltas).
    pub fn look(&mut self, yaw: f32, pitch: f32) {
        self.player.look(yaw, pitch);
    }

    /// Fire active weapon (Shotgun hitscan, Nailgun bolts, or Rocket Launcher splash rockets).
    pub fn fire(&mut self) {
        if self.fire_cooldown > 0.0 || self.dead_timer > 0.0 {
            return;
        }
        self.fire_cooldown = match self.weapon {
            0 => 0.52, // Super Shotgun
            1 => 0.11, // Rapid Nailgun
            _ => 0.72, // Rocket Launcher
        };
        self.fire_flash = 1.0;
        self.weapon_recoil = 1.0;
        if self.ammo <= 1 {
            self.ammo = 50;
        } else {
            self.ammo -= 1;
        }

        let eye = self.player.eye_pos();
        let fwd = self.player.forward();
        let right = self.player.right();

        match self.weapon {
            0 => {
                // Super Shotgun: wall-occluded hitscan burst + wall sparks
                let wall_dist = self
                    .map
                    .as_ref()
                    .map_or(1000.0, |m| m.raycast(eye, fwd, 1000.0));
                let mut best: Option<(usize, f32)> = None;
                for (i, ent) in self.entities.iter().enumerate() {
                    if !ent.alive
                        || !matches!(
                            ent.kind,
                            QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                        )
                    {
                        continue;
                    }
                    let dx = ent.x - eye[0];
                    let dy = ent.y - eye[1];
                    let dz = (ent.z + 28.0) - eye[2];
                    let along = dx * fwd[0] + dy * fwd[1] + dz * fwd[2];
                    if along <= 8.0 || along >= wall_dist {
                        continue;
                    }
                    let side_x = dx - fwd[0] * along;
                    let side_y = dy - fwd[1] * along;
                    let side_z = dz - fwd[2] * along;
                    let perp = (side_x * side_x + side_y * side_y).sqrt();
                    if perp <= (along * 0.11).max(20.0)
                        && side_z.abs() <= (along * 0.12).max(34.0)
                        && best.is_none_or(|(_, bd)| along < bd)
                    {
                        best = Some((i, along));
                    }
                }
                if let Some((idx, hit_d)) = best {
                    self.hit_marker = 1.0;
                    let scale = if hit_d > 260.0 {
                        (1.0 - (hit_d - 260.0) / 680.0).clamp(0.45, 1.0)
                    } else {
                        1.0
                    };
                    let dmg = (48.0 * scale) as i32;
                    let (ex, ey, ez) = (
                        self.entities[idx].x - fwd[0] * 10.0,
                        self.entities[idx].y - fwd[1] * 10.0,
                        self.entities[idx].z + 28.0,
                    );
                    self.effects.push(QuakeEffect {
                        x: ex,
                        y: ey,
                        z: ez,
                        kind: QuakeSpriteKind::Spark,
                        progress: 0.0,
                        speed: 4.5,
                    });
                    self.entities[idx].hit_flash = 1.0;
                    self.entities[idx].alerted = true;
                    self.entities[idx].hp -= dmg;
                    if self.entities[idx].hp <= 0 {
                        self.entities[idx].alive = false;
                        self.kills += 1;
                    }
                } else if wall_dist < 980.0 {
                    let d = (wall_dist - 4.0).max(8.0);
                    self.effects.push(QuakeEffect {
                        x: eye[0] + fwd[0] * d,
                        y: eye[1] + fwd[1] * d,
                        z: eye[2] + fwd[2] * d,
                        kind: QuakeSpriteKind::Spark,
                        progress: 0.0,
                        speed: 4.5,
                    });
                }
            }
            1 => {
                // Perforator Nailgun: fast alternating twin-barrel bolts, clamped
                // against nearby walls so shots never spawn past corner geometry.
                let side = self.nail_side * 4.0;
                self.nail_side = -self.nail_side;
                let speed = 560.0;
                let desired = [
                    fwd[0] * 12.0 + right[0] * side,
                    fwd[1] * 12.0 + right[1] * side,
                    fwd[2] * 12.0 - 4.0,
                ];
                let dlen =
                    (desired[0] * desired[0] + desired[1] * desired[1] + desired[2] * desired[2])
                        .sqrt()
                        .max(1e-4);
                let safe_d = self.map.as_ref().map_or(dlen, |m| {
                    (m.raycast(
                        eye,
                        [desired[0] / dlen, desired[1] / dlen, desired[2] / dlen],
                        dlen + 2.0,
                    ) - 2.0)
                        .clamp(0.0, dlen)
                });
                let scale = safe_d / dlen;
                self.projectiles.push(QuakeProjectile {
                    x: eye[0] + desired[0] * scale,
                    y: eye[1] + desired[1] * scale,
                    z: eye[2] + desired[2] * scale,
                    vx: fwd[0] * speed,
                    vy: fwd[1] * speed,
                    vz: fwd[2] * speed,
                    kind: QuakeSpriteKind::Nail,
                    from_player: true,
                    damage: 16,
                    splash_radius: 0.0,
                    life: 2.2,
                });
            }
            _ => {
                // Quake Rocket Launcher: dynamic-lit flying rocket with radial splash + rocket jump!
                let speed = 440.0;
                let safe_d = self
                    .map
                    .as_ref()
                    .map_or(12.0, |m| (m.raycast(eye, fwd, 14.0) - 2.0).clamp(0.0, 12.0));
                self.projectiles.push(QuakeProjectile {
                    x: eye[0] + fwd[0] * safe_d,
                    y: eye[1] + fwd[1] * safe_d,
                    z: eye[2] + fwd[2] * safe_d - 3.0,
                    vx: fwd[0] * speed,
                    vy: fwd[1] * speed,
                    vz: fwd[2] * speed,
                    kind: QuakeSpriteKind::Rocket,
                    from_player: true,
                    damage: 105,
                    splash_radius: 135.0,
                    life: 3.5,
                });
            }
        }
    }

    /// Jump.
    pub fn jump(&mut self) {
        self.player.jump();
    }

    /// Toggle noclip mode.
    pub fn toggle_noclip(&mut self) {
        self.player.noclip = !self.player.noclip;
    }

    /// Toggle run mode.
    pub fn toggle_run(&mut self) {
        self.player.running = !self.player.running;
    }

    // -------------------------------------------------------------------------
    // Overlay rendering
    // -------------------------------------------------------------------------

    /// Draw first-person Quake weapon viewmodel (Shotgun / Nailgun / Rocket Launcher).
    /// Returns barrel muzzle tip pixel coordinate `(mx, my)`.
    fn draw_weapon(&mut self) -> Option<(u32, u32)> {
        let w = self.framebuffer.width as i32;
        let h = self.framebuffer.height as i32;
        if w < 24 || h < 18 {
            return None;
        }

        let idle_x = ((self.time as f32 * 1.7).sin() * (w as f32 * 0.005)).round() as i32;
        let idle_y = ((self.time as f32 * 2.9).cos() * (h as f32 * 0.006)).round() as i32;
        let bob_x = (self.player.bob_phase.cos() * self.player.bob_amount * (w as f32 * 0.016))
            .round() as i32;
        let bob_y = ((self.player.bob_phase * 2.0).sin().abs()
            * self.player.bob_amount
            * (h as f32 * 0.024))
            .round() as i32;
        let recoil_y = (self.weapon_recoil * (h as f32 * 0.095)).round() as i32;

        let cx = w / 2 + bob_x + idle_x;
        let base_y = h + bob_y + idle_y + recoil_y;
        let gun_h = (h as f32 * 0.28).max(8.0) as i32;
        let gun_w = (w as f32 * 0.16).max(8.0) as i32;
        let top_y = (base_y - gun_h).max(h / 2);

        let dark_steel = PackedRgba::rgb(46, 44, 42);
        let mid_steel = PackedRgba::rgb(96, 92, 86);
        let highlight_steel = PackedRgba::rgb(154, 146, 134);
        let bronze_trim = PackedRgba::rgb(162, 114, 58);
        let wood_stock = PackedRgba::rgb(98, 62, 36);
        let wood_light = PackedRgba::rgb(134, 86, 48);
        let bore = PackedRgba::rgb(18, 16, 16);

        match self.weapon {
            0 => {
                // Double-Barrel Super Shotgun
                let barrel_w = (gun_w / 3).max(2);
                let barrel_gap = (gun_w / 10).max(1);
                for y in top_y..base_y.min(h) {
                    let t = (y - top_y) as f32 / gun_h.max(1) as f32;
                    let spread = (barrel_gap as f32 + t * 2.2) as i32;
                    let bw = (barrel_w as f32 * (0.78 + 0.35 * t)).max(2.0) as i32;
                    for side in [-1i32, 1i32] {
                        let b_cx = cx + side * (spread + bw / 2);
                        let x0 = b_cx - bw / 2;
                        let x1 = b_cx + bw / 2;
                        for x in x0..=x1 {
                            if x < 0 || x >= w {
                                continue;
                            }
                            let color = if y == top_y {
                                bore
                            } else if x == x0 || x == x1 {
                                dark_steel
                            } else if (x - x0) == (bw / 3).max(1) {
                                highlight_steel
                            } else {
                                mid_steel
                            };
                            self.framebuffer.set_pixel(x as u32, y as u32, color);
                        }
                    }
                    if t > 0.25 {
                        let rib_half = spread.max(1);
                        for x in (cx - rib_half)..=(cx + rib_half) {
                            if x >= 0 && x < w {
                                let color = if (t - 0.45).abs() < 0.08 {
                                    bronze_trim
                                } else {
                                    dark_steel
                                };
                                self.framebuffer.set_pixel(x as u32, y as u32, color);
                            }
                        }
                    }
                    if t > 0.62 {
                        let rec_half = (gun_w as f32 * (0.45 + 0.55 * (t - 0.62) / 0.38)) as i32;
                        for x in (cx - rec_half)..=(cx + rec_half) {
                            if x < 0 || x >= w {
                                continue;
                            }
                            let color = if x == cx - rec_half || x == cx + rec_half {
                                dark_steel
                            } else if t > 0.78 {
                                if (x - cx).abs() < rec_half / 3 {
                                    wood_light
                                } else {
                                    wood_stock
                                }
                            } else if (x - cx).abs() < 2 {
                                bronze_trim
                            } else {
                                mid_steel
                            };
                            self.framebuffer.set_pixel(x as u32, y as u32, color);
                        }
                    }
                }
            }
            1 => {
                // Perforator Twin-Barrel Nailgun
                let sep = (gun_w as f32 * 0.38).max(3.0) as i32;
                let bw = (gun_w / 5).max(2);
                for y in top_y..base_y.min(h) {
                    let t = (y - top_y) as f32 / gun_h.max(1) as f32;
                    for side in [-1i32, 1i32] {
                        let b_cx = cx + side * sep;
                        for x in (b_cx - bw / 2)..=(b_cx + bw / 2) {
                            if x < 0 || x >= w {
                                continue;
                            }
                            let col = if y == top_y {
                                bore
                            } else if (y - top_y) % 4 == 0 {
                                bronze_trim
                            } else if x == b_cx {
                                highlight_steel
                            } else {
                                mid_steel
                            };
                            self.framebuffer.set_pixel(x as u32, y as u32, col);
                        }
                    }
                    if t > 0.45 {
                        let body_half = (sep + bw).max(4);
                        for x in (cx - body_half)..=(cx + body_half) {
                            if x < 0 || x >= w {
                                continue;
                            }
                            let col = if x == cx - body_half || x == cx + body_half {
                                dark_steel
                            } else if (x - cx).abs() < 2 {
                                bronze_trim
                            } else {
                                mid_steel
                            };
                            self.framebuffer.set_pixel(x as u32, y as u32, col);
                        }
                    }
                }
            }
            _ => {
                // Iconic Quake Rocket Launcher (heavy central bronze/steel tube)
                for y in top_y..base_y.min(h) {
                    let t = (y - top_y) as f32 / gun_h.max(1) as f32;
                    let half = (gun_w as f32 * (0.34 + 0.36 * t)).max(3.0) as i32;
                    for x in (cx - half)..=(cx + half) {
                        if x < 0 || x >= w {
                            continue;
                        }
                        let u = (x - cx) as f32 / half.max(1) as f32;
                        let col = if y <= top_y + 1 && u.abs() < 0.62 {
                            bore
                        } else if (t > 0.14 && t < 0.24) || (t > 0.56 && t < 0.66) {
                            bronze_trim
                        } else if u.abs() > 0.78 {
                            dark_steel
                        } else if u < -0.15 {
                            highlight_steel
                        } else {
                            mid_steel
                        };
                        self.framebuffer.set_pixel(x as u32, y as u32, col);
                    }
                }
            }
        }

        Some((
            cx.clamp(0, w - 1) as u32,
            (top_y - 1).clamp(0, h - 1) as u32,
        ))
    }

    /// Draw crosshair at screen center (flashes orange-red on hit confirmation).
    fn draw_crosshair(&mut self) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 10 || h < 10 {
            return;
        }
        let cx = w / 2;
        let cy = h / 2;
        let color = if self.hit_marker > 0.05 {
            PackedRgba::rgb(255, 88, 42)
        } else {
            PackedRgba::rgb(255, 255, 255)
        };
        let size = 3;

        for i in 1..=size {
            self.framebuffer.set_pixel(cx.saturating_add(i), cy, color);
            self.framebuffer.set_pixel(cx.saturating_sub(i), cy, color);
            self.framebuffer.set_pixel(cx, cy.saturating_add(i), color);
            self.framebuffer.set_pixel(cx, cy.saturating_sub(i), color);
        }
    }

    /// Draw spiky Quake muzzle flash at default weapon muzzle tip.
    fn draw_muzzle_flash(&mut self) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 8 || h < 8 {
            return;
        }
        let mx = w / 2;
        let my = ((h as f32 * 0.72) as u32).min(h - 1);
        self.draw_muzzle_flash_at(mx, my);
    }

    /// Draw spiky star-burst muzzle flash directly at barrel tip `(mx, my)`.
    fn draw_muzzle_flash_at(&mut self, mx: u32, my: u32) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        let intensity = self.fire_flash;
        if w < 8 || h < 8 || intensity <= 0.0 {
            return;
        }

        let radius = ((w.min(h) as f32) * 0.18 * intensity).max(2.0);
        let rad_u = ((radius * 1.05).ceil() as u32).max(2);

        for y in my.saturating_sub(rad_u)..h.min(my.saturating_add(rad_u)) {
            for x in mx.saturating_sub(rad_u)..w.min(mx.saturating_add(rad_u)) {
                let dx = x as f32 - mx as f32;
                let dy = y as f32 - my as f32;
                let dist = (dx * dx + dy * dy).sqrt();
                let ang = dy.atan2(dx);
                let star_r =
                    radius * (0.68 + 0.34 * (ang * 5.0 + self.time as f32 * 18.0).cos().abs());
                if dist < star_r {
                    let falloff = 1.0 - dist / star_r;
                    let flash = falloff * intensity;
                    let existing = self.framebuffer.get_pixel(x, y);
                    let r = (existing.r() as f32 + 255.0 * flash).min(255.0) as u8;
                    let g = (existing.g() as f32 + 195.0 * flash).min(255.0) as u8;
                    let b = (existing.b() as f32 + 75.0 * flash).min(255.0) as u8;
                    self.framebuffer.set_pixel(x, y, PackedRgba::rgb(r, g, b));
                }
            }
        }
    }

    /// Apply Quake full-screen feedback tints (pain red, pickup gold, lava orange).
    fn apply_screen_tints(&mut self) {
        let pain = (self.pain_flash * 0.55).clamp(0.0, 0.65);
        let pickup = (self.pickup_flash * 0.32).clamp(0.0, 0.32);
        let burn = (self.lava_flash * 0.42).clamp(0.0, 0.42);
        if pain < 0.01 && pickup < 0.01 && burn < 0.01 {
            return;
        }
        for px in &mut self.framebuffer.pixels {
            let mut r = px.r() as f32;
            let mut g = px.g() as f32;
            let mut b = px.b() as f32;
            if pain >= 0.01 {
                r += (230.0 - r) * pain;
                g *= 1.0 - pain * 0.65;
                b *= 1.0 - pain * 0.70;
            }
            if pickup >= 0.01 {
                r += (250.0 - r) * pickup;
                g += (215.0 - g) * pickup * 0.85;
                b += (85.0 - b) * pickup * 0.35;
            }
            if burn >= 0.01 {
                r += (255.0 - r) * burn;
                g += (120.0 - g) * burn * 0.5;
                b *= 1.0 - burn * 0.7;
            }
            *px = PackedRgba::rgb(
                r.clamp(0.0, 255.0) as u8,
                g.clamp(0.0, 255.0) as u8,
                b.clamp(0.0, 255.0) as u8,
            );
        }
    }

    /// Draw a compact, translucent bronze-bordered follow-mode radar in the top-right corner
    /// (never covering the screen center crosshair).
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
        let map_w = (w / 3).clamp(22, 48).min(w.saturating_sub(margin * 2));
        let map_h = (h / 3).clamp(16, 34).min(h.saturating_sub(margin * 2));
        if map_w < 14 || map_h < 12 {
            return;
        }
        let ox = w.saturating_sub(map_w + margin);
        let oy = margin;

        // Alpha-blend warm dark charcoal interior + bronze Quake border
        for y in oy..oy.saturating_add(map_h).min(h) {
            for x in ox..ox.saturating_add(map_w).min(w) {
                let is_border = x == ox || y == oy || x + 1 == ox + map_w || y + 1 == oy + map_h;
                let col = if is_border {
                    PackedRgba::rgb(166, 122, 68)
                } else {
                    let bg = self.framebuffer.get_pixel(x, y);
                    PackedRgba::rgb(
                        (bg.r() as u16 * 30 / 100 + 12) as u8,
                        (bg.g() as u16 * 30 / 100 + 9) as u8,
                        (bg.b() as u16 * 30 / 100 + 7) as u8,
                    )
                };
                self.framebuffer.set_pixel(x, y, col);
            }
        }

        if map.rooms.is_empty() {
            return;
        }

        let view_radius = 520.0f32;
        let half_mw = (map_w as f32 - 4.0) * 0.5;
        let half_mh = (map_h as f32 - 4.0) * 0.5;
        let cx_f = ox as f32 + map_w as f32 * 0.5;
        let cy_f = oy as f32 + map_h as f32 * 0.5;
        let scale = half_mw.min(half_mh) / view_radius;
        let px_w = self.player.pos[0];
        let py_w = self.player.pos[1];

        let clip_x0 = ox + 1;
        let clip_y0 = oy + 1;
        let clip_x1 = (ox + map_w).saturating_sub(2);
        let clip_y1 = (oy + map_h).saturating_sub(2);

        let to_screen = |mx: f32, my: f32| -> (i32, i32) {
            let sx = (cx_f + (mx - px_w) * scale).round() as i32;
            let sy = (cy_f - (my - py_w) * scale).round() as i32;
            (sx, sy)
        };

        // Draw clipped room walls in warm Quake bronze-amber
        let room_color = PackedRgba::rgb(188, 146, 88);
        for room in &map.rooms {
            let (x0, y0) = to_screen(room.x, room.y);
            let (x1, y1) = to_screen(room.x + room.width, room.y + room.height);
            draw_line_fb_clipped(
                &mut self.framebuffer,
                x0,
                y0,
                x1,
                y0,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                room_color,
            );
            draw_line_fb_clipped(
                &mut self.framebuffer,
                x1,
                y0,
                x1,
                y1,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                room_color,
            );
            draw_line_fb_clipped(
                &mut self.framebuffer,
                x1,
                y1,
                x0,
                y1,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                room_color,
            );
            draw_line_fb_clipped(
                &mut self.framebuffer,
                x0,
                y1,
                x0,
                y0,
                clip_x0,
                clip_y0,
                clip_x1,
                clip_y1,
                room_color,
            );
        }

        // Draw live monsters (crimson) and active rockets (amber)
        for ent in &self.entities {
            if ent.alive
                && matches!(
                    ent.kind,
                    QuakeSpriteKind::Grunt | QuakeSpriteKind::Ogre | QuakeSpriteKind::Fiend
                )
            {
                let (ex, ey) = to_screen(ent.x, ent.y);
                if ex >= clip_x0 as i32
                    && ex <= clip_x1 as i32
                    && ey >= clip_y0 as i32
                    && ey <= clip_y1 as i32
                {
                    self.framebuffer
                        .set_pixel(ex as u32, ey as u32, PackedRgba::rgb(255, 64, 52));
                }
            }
        }
        for p in &self.projectiles {
            let (ex, ey) = to_screen(p.x, p.y);
            if ex >= clip_x0 as i32
                && ex <= clip_x1 as i32
                && ey >= clip_y0 as i32
                && ey <= clip_y1 as i32
            {
                self.framebuffer
                    .set_pixel(ex as u32, ey as u32, PackedRgba::rgb(255, 190, 50));
            }
        }

        // Player center dot + facing vector
        let pcx = cx_f.round() as i32;
        let pcy = cy_f.round() as i32;
        let dir_len = (map_w.min(map_h) as f32 * 0.22).clamp(3.0, 6.0);
        let dir_x = (pcx as f32 + self.player.yaw.cos() * dir_len).round() as i32;
        let dir_y = (pcy as f32 - self.player.yaw.sin() * dir_len).round() as i32;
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
            PackedRgba::rgb(255, 240, 72),
        );
        self.framebuffer.set_pixel(
            pcx.clamp(clip_x0 as i32, clip_x1 as i32) as u32,
            pcy.clamp(clip_y0 as i32, clip_y1 as i32) as u32,
            PackedRgba::rgb(255, 255, 255),
        );
    }
}

impl Default for QuakeEngine {
    fn default() -> Self {
        let mut engine = Self::new();
        engine.load_test_map();
        engine
    }
}

/// Draw a Cohen-Sutherland clipped Bresenham line inside `[clip_x0..=clip_x1] × [clip_y0..=clip_y1]`.
#[allow(clippy::too_many_arguments)]
fn draw_line_fb_clipped(
    fb: &mut QuakeFramebuffer,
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
fn draw_line_fb(fb: &mut QuakeFramebuffer, x0: u32, y0: u32, x1: u32, y1: u32, color: PackedRgba) {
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
        if x0 >= 0 && y0 >= 0 {
            fb.set_pixel(x0 as u32, y0 as u32, color);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_default_creates_test_map() {
        let engine = QuakeEngine::default();
        assert!(engine.map.is_some());
    }

    #[test]
    fn engine_update_advances_time() {
        let mut engine = QuakeEngine::default();
        engine.update(0.1);
        assert!(engine.time > 0.0);
    }

    #[test]
    fn engine_fire_sets_flash() {
        let mut engine = QuakeEngine::default();
        engine.fire();
        assert!((engine.fire_flash - 1.0).abs() < 0.01);
    }

    #[test]
    fn engine_toggles() {
        let mut engine = QuakeEngine::default();
        assert!(!engine.player.noclip);
        engine.toggle_noclip();
        assert!(engine.player.noclip);
        engine.toggle_noclip();
        assert!(!engine.player.noclip);
    }

    #[test]
    fn engine_movement() {
        let mut engine = QuakeEngine::default();
        let start_pos = engine.player.pos;
        engine.move_forward(1.0);
        engine.update(0.1);
        // Position should have changed due to velocity + physics tick
        let moved = (engine.player.pos[0] - start_pos[0]).abs()
            + (engine.player.pos[1] - start_pos[1]).abs();
        assert!(moved > 0.0);
    }

    #[test]
    fn render_to_framebuffer() {
        let mut engine = QuakeEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert!(engine.frame > 0);
    }

    #[test]
    fn engine_jump() {
        let mut engine = QuakeEngine::default();
        assert!(engine.player.on_ground);
        engine.jump();
        assert!(!engine.player.on_ground);
    }

    #[test]
    fn engine_new_no_map() {
        let engine = QuakeEngine::new();
        assert!(engine.map.is_none());
        assert_eq!(engine.frame, 0);
        assert_eq!(engine.time, 0.0);
    }

    #[test]
    fn engine_load_test_map() {
        let mut engine = QuakeEngine::new();
        engine.load_test_map();
        assert!(engine.map.is_some());
    }

    #[test]
    fn engine_fire_flash_decays() {
        let mut engine = QuakeEngine::default();
        engine.fire();
        assert!((engine.fire_flash - 1.0).abs() < 0.01);
        engine.update(0.5);
        assert!(engine.fire_flash < 1.0, "flash should decay after update");
    }

    #[test]
    fn engine_update_caps_ticks() {
        let mut engine = QuakeEngine::default();
        // Very large dt should be capped (10 ticks max)
        engine.update(10.0);
        // Engine should still be in a valid state
        assert!(engine.time > 0.0);
    }

    #[test]
    fn engine_toggle_run() {
        let mut engine = QuakeEngine::default();
        assert!(!engine.player.running);
        engine.toggle_run();
        assert!(engine.player.running);
        engine.toggle_run();
        assert!(!engine.player.running);
    }

    #[test]
    fn engine_strafe_changes_velocity() {
        let mut engine = QuakeEngine::default();
        engine.strafe(1.0);
        let vel_mag = engine.player.vel[0].abs() + engine.player.vel[1].abs();
        assert!(vel_mag > 0.0, "strafing should add velocity");
    }

    #[test]
    fn engine_look_changes_yaw() {
        let mut engine = QuakeEngine::default();
        let original_yaw = engine.player.yaw;
        engine.look(0.5, 0.0);
        assert!((engine.player.yaw - original_yaw).abs() > 0.01);
    }

    #[test]
    fn engine_show_crosshair_default_true() {
        let engine = QuakeEngine::default();
        assert!(engine.show_crosshair);
        assert!(!engine.show_minimap);
    }

    #[test]
    fn engine_render_no_map() {
        let mut engine = QuakeEngine::new();
        let mut painter = Painter::new(120, 80, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 60, 20, 1);
        // Should not panic even without a map
        assert_eq!(engine.frame, 1);
    }

    #[test]
    fn engine_render_with_minimap() {
        let mut engine = QuakeEngine {
            show_minimap: true,
            ..QuakeEngine::default()
        };
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        // Should not panic with minimap enabled
    }

    #[test]
    fn engine_render_with_fire_flash() {
        let mut engine = QuakeEngine::default();
        engine.fire();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        // Should not panic with fire flash active
    }

    #[test]
    fn draw_line_fb_horizontal_is_inclusive() {
        let mut fb = QuakeFramebuffer::new(8, 6);
        let color = PackedRgba::GREEN;
        draw_line_fb(&mut fb, 1, 3, 5, 3, color);

        for x in 1..=5 {
            assert_eq!(fb.get_pixel(x, 3), color);
        }
        assert_eq!(fb.get_pixel(0, 3), PackedRgba::BLACK);
        assert_eq!(fb.get_pixel(6, 3), PackedRgba::BLACK);
    }

    #[test]
    fn draw_line_fb_reverse_diagonal_draws_expected_pixels() {
        let mut fb = QuakeFramebuffer::new(7, 7);
        let color = PackedRgba::RED;
        draw_line_fb(&mut fb, 5, 5, 1, 1, color);

        for i in 1..=5 {
            assert_eq!(fb.get_pixel(i, i), color);
        }
        assert_eq!(fb.get_pixel(0, 0), PackedRgba::BLACK);
        assert_eq!(fb.get_pixel(6, 6), PackedRgba::BLACK);
    }

    #[test]
    fn draw_line_fb_clips_via_framebuffer_bounds() {
        let mut fb = QuakeFramebuffer::new(5, 3);
        let color = PackedRgba::BLUE;
        draw_line_fb(&mut fb, 0, 1, 10, 1, color);

        for x in 0..5 {
            assert_eq!(fb.get_pixel(x, 1), color);
        }
    }

    #[test]
    fn draw_crosshair_sets_arm_pixels() {
        let mut engine = QuakeEngine::new();
        engine.framebuffer.clear();
        engine.draw_crosshair();

        let cx = engine.framebuffer.width / 2;
        let cy = engine.framebuffer.height / 2;
        for i in 1..=3 {
            assert_eq!(engine.framebuffer.get_pixel(cx + i, cy), PackedRgba::WHITE);
            assert_eq!(engine.framebuffer.get_pixel(cx - i, cy), PackedRgba::WHITE);
            assert_eq!(engine.framebuffer.get_pixel(cx, cy + i), PackedRgba::WHITE);
            assert_eq!(engine.framebuffer.get_pixel(cx, cy - i), PackedRgba::WHITE);
        }
        assert_eq!(engine.framebuffer.get_pixel(cx, cy), PackedRgba::BLACK);
    }

    #[test]
    fn draw_muzzle_flash_tints_bottom_center() {
        let mut engine = QuakeEngine::new();
        engine.framebuffer.clear();
        engine.fire_flash = 1.0;
        engine.draw_muzzle_flash();

        let cx = engine.framebuffer.width / 2;
        let cy =
            ((engine.framebuffer.height as f32 * 0.72) as u32).min(engine.framebuffer.height - 1);
        let flash = engine.framebuffer.get_pixel(cx, cy);
        assert!(flash.r() > 0 && flash.g() > 0 && flash.b() > 0);
        assert!(flash.r() >= flash.g() && flash.g() >= flash.b());
        assert_eq!(engine.framebuffer.get_pixel(0, 0), PackedRgba::BLACK);
    }

    #[test]
    fn draw_minimap_without_map_is_noop() {
        let mut engine = QuakeEngine::new();
        engine.framebuffer.clear();
        let before = engine.framebuffer.pixels.clone();

        engine.draw_minimap();

        assert_eq!(engine.framebuffer.pixels, before);
    }

    #[test]
    fn draw_minimap_with_map_draws_overlay_background() {
        let mut engine = QuakeEngine::default();
        engine.framebuffer.clear();
        engine.draw_minimap();

        let w = engine.framebuffer.width;
        let h = engine.framebuffer.height;
        let margin = 2u32;
        let map_w = (w / 3).clamp(22, 48).min(w.saturating_sub(margin * 2));
        let ox = w.saturating_sub(map_w + margin);
        let oy = margin;
        // Bronze border at top-left of radar frame
        assert_eq!(
            engine.framebuffer.get_pixel(ox, oy),
            PackedRgba::rgb(166, 122, 68)
        );
        // Alpha-blended charcoal interior over cleared black framebuffer
        let interior = engine.framebuffer.get_pixel(ox + 1, oy + 1);
        assert!(interior.r() > 0 && interior.g() > 0 && interior.b() > 0);
        // Compact radar must NEVER cover the center crosshair
        assert_eq!(
            engine.framebuffer.get_pixel(w / 2, h / 2),
            PackedRgba::BLACK
        );
    }

    #[test]
    fn engine_lifecycle_load_render_update_keeps_map_consistent() {
        let mut engine = QuakeEngine::new();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);

        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
        assert!(engine.map.is_none());

        engine.load_test_map();
        assert!(engine.map.is_some());

        let time_before = engine.time;
        engine.update(TICK_SECS * 3.5);
        assert!(engine.time > time_before);
        assert!(engine.tick_accumulator < TICK_SECS);

        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 2);
        assert!(engine.map.is_some());
    }

    #[test]
    fn engine_render_resizes_framebuffer_to_configured_dimensions() {
        let mut engine = QuakeEngine::new();
        engine.fb_width = 64;
        engine.fb_height = 40;

        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);

        assert_eq!(engine.framebuffer.width, 64);
        assert_eq!(engine.framebuffer.height, 40);
    }

    #[test]
    fn engine_reduced_stride_renders_only_sampled_framebuffer() {
        let mut engine = QuakeEngine::new();
        engine.fb_width = 320;
        engine.fb_height = 200;

        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 2);

        assert_eq!(engine.framebuffer.width, 120);
        assert_eq!(engine.framebuffer.height, 80);
    }

    // ---- draw_line_fb: additional Bresenham edge cases ----

    #[test]
    fn draw_line_fb_vertical_is_inclusive() {
        let mut fb = QuakeFramebuffer::new(6, 10);
        let color = PackedRgba::rgb(0, 255, 0);
        draw_line_fb(&mut fb, 3, 1, 3, 7, color);
        for y in 1..=7 {
            assert_eq!(fb.get_pixel(3, y), color, "pixel at (3, {y}) should be set");
        }
        assert_eq!(fb.get_pixel(3, 0), PackedRgba::BLACK);
        assert_eq!(fb.get_pixel(3, 8), PackedRgba::BLACK);
    }

    #[test]
    fn draw_line_fb_single_point() {
        let mut fb = QuakeFramebuffer::new(10, 10);
        let color = PackedRgba::rgb(0, 0, 255);
        draw_line_fb(&mut fb, 4, 4, 4, 4, color);
        assert_eq!(fb.get_pixel(4, 4), color);
    }

    #[test]
    fn draw_line_fb_steep_slope() {
        let mut fb = QuakeFramebuffer::new(10, 20);
        let color = PackedRgba::rgb(200, 100, 50);
        // Steep: 1 pixel wide, 8 pixels tall
        draw_line_fb(&mut fb, 3, 1, 4, 9, color);
        assert_eq!(fb.get_pixel(3, 1), color);
        assert_eq!(fb.get_pixel(4, 9), color);
    }

    #[test]
    fn draw_line_fb_reverse_vertical() {
        let mut fb = QuakeFramebuffer::new(6, 10);
        let color = PackedRgba::rgb(128, 0, 128);
        draw_line_fb(&mut fb, 2, 7, 2, 2, color);
        for y in 2..=7 {
            assert_eq!(
                fb.get_pixel(2, y),
                color,
                "reverse vertical: pixel at (2, {y}) should be set"
            );
        }
    }

    #[test]
    fn draw_line_fb_at_origin() {
        let mut fb = QuakeFramebuffer::new(5, 5);
        let color = PackedRgba::rgb(255, 0, 255);
        draw_line_fb(&mut fb, 0, 0, 0, 0, color);
        assert_eq!(fb.get_pixel(0, 0), color);
    }

    #[test]
    fn draw_line_fb_gentle_slope() {
        let mut fb = QuakeFramebuffer::new(20, 10);
        let color = PackedRgba::rgb(100, 200, 100);
        // Gentle: 8 pixels wide, 2 pixels tall
        draw_line_fb(&mut fb, 2, 3, 10, 5, color);
        assert_eq!(fb.get_pixel(2, 3), color);
        assert_eq!(fb.get_pixel(10, 5), color);
        // Intermediate pixels should be set (at least some in between)
        let mut count = 0u32;
        for x in 2..=10 {
            for y in 3..=5 {
                if fb.get_pixel(x, y) == color {
                    count += 1;
                }
            }
        }
        // Bresenham should set at least as many pixels as the longer dimension
        assert!(
            count >= 9,
            "gentle slope should set at least 9 pixels, got {count}"
        );
    }

    // ---- Overlay: additional edge cases ----

    #[test]
    fn draw_muzzle_flash_zero_intensity_is_noop() {
        let mut engine = QuakeEngine::new();
        engine.framebuffer.clear();
        engine.fire_flash = 0.0;
        let before = engine.framebuffer.pixels.clone();
        // fire_flash = 0.0 means draw_muzzle_flash won't be called by render,
        // but we can call it directly — radius will be 0
        engine.draw_muzzle_flash();
        assert_eq!(engine.framebuffer.pixels, before);
    }

    #[test]
    fn draw_crosshair_center_pixel_untouched() {
        // Crosshair draws arms from i=1..=3, center pixel (cx,cy) should be unchanged
        let mut engine = QuakeEngine::new();
        engine.framebuffer.clear();
        let cx = engine.framebuffer.width / 2;
        let cy = engine.framebuffer.height / 2;
        let before_center = engine.framebuffer.get_pixel(cx, cy);
        engine.draw_crosshair();
        assert_eq!(engine.framebuffer.get_pixel(cx, cy), before_center);
    }

    // ---- Engine lifecycle: additional edge cases ----

    #[test]
    fn lifecycle_multiple_renders_increment_frame() {
        let mut engine = QuakeEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        for i in 1..=5 {
            engine.render(&mut painter, 120, 40, 1);
            assert_eq!(engine.frame, i);
        }
    }

    #[test]
    fn lifecycle_render_without_update() {
        let mut engine = QuakeEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
        assert_eq!(engine.time, 0.0);
    }

    #[test]
    fn lifecycle_update_without_render() {
        let mut engine = QuakeEngine::default();
        engine.move_forward(1.0);
        engine.strafe(-0.5);
        engine.look(0.1, 0.0);
        for _ in 0..10 {
            engine.update(0.016);
        }
        assert!(engine.time > 0.1);
        assert_eq!(engine.frame, 0);
    }

    #[test]
    fn lifecycle_zero_dt_update() {
        let mut engine = QuakeEngine::default();
        engine.update(0.0);
        assert_eq!(engine.time, 0.0);
    }

    #[test]
    fn lifecycle_very_small_dt_no_tick() {
        let mut engine = QuakeEngine::default();
        let start_pos = engine.player.pos;
        // dt smaller than one tick (1/72 ≈ 0.0139s) should not trigger game_tick
        engine.update(0.001);
        assert!((engine.time - 0.001).abs() < f64::EPSILON);
        assert_eq!(engine.player.pos, start_pos);
    }

    #[test]
    fn lifecycle_fire_flash_fully_decays() {
        let mut engine = QuakeEngine::default();
        engine.fire();
        // Flash decays at rate 8.0/s, starting from 1.0 → zero after 0.125s
        engine.update(0.2);
        assert_eq!(engine.fire_flash, 0.0, "flash should be fully decayed");
    }

    #[test]
    fn lifecycle_all_controls_in_sequence() {
        let mut engine = QuakeEngine::default();
        engine.move_forward(1.0);
        engine.strafe(0.5);
        engine.look(0.2, -0.1);
        engine.fire();
        engine.jump();
        engine.toggle_noclip();
        engine.toggle_run();
        engine.update(0.016);

        assert!(!engine.player.on_ground);
        assert!(engine.player.noclip);
        assert!(engine.player.running);
        assert!(engine.fire_flash > 0.0);
    }

    #[test]
    fn lifecycle_default_spawns_player_at_map_start() {
        let engine = QuakeEngine::default();
        assert!(engine.map.is_some());
        let pos = engine.player.pos;
        let dist = (pos[0] * pos[0] + pos[1] * pos[1] + pos[2] * pos[2]).sqrt();
        assert!(dist > 0.0, "player should be spawned away from origin");
    }

    #[test]
    fn lifecycle_render_various_strides() {
        let mut engine = QuakeEngine::default();
        let mut painter = Painter::new(240, 160, crate::canvas::Mode::Braille);
        engine.render(&mut painter, 120, 40, 1);
        assert_eq!(engine.frame, 1);
        engine.render(&mut painter, 120, 40, 2);
        assert_eq!(engine.frame, 2);
        engine.render(&mut painter, 120, 40, 4);
        assert_eq!(engine.frame, 3);
    }

    #[test]
    fn e1m1_hub_platform_and_lava_pit_have_walkable_stairs() {
        let mut engine = QuakeEngine::default();
        // 1. Walk east from Hub floor (510, 64, -32) up stairs onto Hub platform (640, 64, 32)
        engine.player.spawn(510.0, 64.0, -32.0, 0.0);
        engine.set_wish_move(1.0, 0.0);
        for _ in 0..90 {
            engine.update(1.0 / 60.0);
        }
        assert!(
            engine.player.pos[0] > 605.0 && engine.player.pos[2] >= 31.0,
            "player should walk up west hub stairs onto z=32 platform, got pos={:?}",
            engine.player.pos
        );

        // 2. Walk north out of East lava pit (1056, -150, -64) up escape stairs onto z=32 bridge (y=-32..96)
        engine
            .player
            .spawn(1056.0, -150.0, -64.0, std::f32::consts::FRAC_PI_2);
        engine.set_wish_move(1.0, 0.0);
        let mut reached_bridge = false;
        for _ in 0..140 {
            engine.update(1.0 / 60.0);
            if engine.player.pos[1] >= -24.0
                && engine.player.pos[1] <= 88.0
                && engine.player.pos[2] >= 31.0
            {
                reached_bridge = true;
                break;
            }
        }
        assert!(
            reached_bridge,
            "player should walk out of lava pit up escape stairs onto z=32 bridge, got pos={:?}",
            engine.player.pos
        );
    }

    #[test]
    fn noclip_allows_true_3d_flight_without_gravity() {
        let mut engine = QuakeEngine::default();
        engine.toggle_noclip();
        // In Quake's Player convention, negative pitch tilts forward.z upward.
        engine.player.pitch = -0.7;
        let start_z = engine.player.pos[2];
        engine.set_wish_move(1.0, 0.0);
        for _ in 0..30 {
            engine.update(1.0 / 60.0);
        }
        assert!(
            engine.player.pos[2] > start_z + 20.0,
            "noclip looking up while moving forward should fly upward, start_z={start_z}, now={}",
            engine.player.pos[2]
        );
    }

    #[test]
    fn rocket_launcher_fires_projectile_and_rocket_jumps() {
        let mut engine = QuakeEngine::default();
        engine.set_weapon(2); // Rocket Launcher
        // Positive pitch tilts forward.z downward in quake/player.rs.
        engine.player.pitch = 1.35;
        engine.jump();
        engine.fire();
        assert_eq!(engine.projectiles.len(), 1);
        let mut max_z = engine.player.pos[2];
        for _ in 0..35 {
            engine.update(1.0 / 60.0);
            max_z = max_z.max(engine.player.pos[2]);
        }
        assert!(
            engine.projectiles.is_empty(),
            "rocket fired at feet should detonate"
        );
        // Normal jump apex is 270^2 / (2 * 800) ≈ 45.6; rocket-jump must clearly exceed it.
        assert!(
            max_z > 55.0,
            "rocket explosion near feet should rocket-jump player well above normal jump apex, max_z={max_z}"
        );
    }

    #[test]
    fn quake_attract_mode_moves_camera_and_yields_to_player() {
        let mut engine = QuakeEngine::default();
        engine.set_attract_mode(true);
        assert!(engine.is_attract_mode());
        let start_pos = engine.player.pos;
        for _ in 0..60 {
            engine.update(1.0 / 60.0);
        }
        let moved = ((engine.player.pos[0] - start_pos[0]).powi(2)
            + (engine.player.pos[1] - start_pos[1]).powi(2))
        .sqrt();
        assert!(
            moved > 10.0,
            "attract mode should patrol player along E1M1, moved={moved}"
        );
        engine.engage_player_control();
        assert!(!engine.is_attract_mode());
    }

    #[test]
    fn quake_stepping_off_bridge_falls_smoothly_without_hovering() {
        let mut engine = QuakeEngine::default();
        // Place player just off the south rim of the +32 lava bridge (east of the x=1024..1088
        // escape stairs, right next to the rim WallSeg at y=-32 whose ceil_z=14).
        engine.player.pos = [1180.0, -34.0, 32.0];
        engine.player.vel = [0.0, 0.0, 0.0];
        engine.player.on_ground = false;
        for _ in 0..90 {
            engine.update(1.0 / 60.0);
        }
        assert!(
            engine.player.pos[2] < -40.0,
            "stepping off tall bridge rim should fall smoothly to lava pit floor (-64), got z={}",
            engine.player.pos[2]
        );
    }

    #[test]
    fn quake_raycast_hits_raised_platform_horizontally() {
        let engine = QuakeEngine::default();
        let map = engine.map.as_ref().unwrap();
        // Level horizontal ray at z = 20 aimed straight at Hub Shrine west face (x = 600, z = -32..32)
        let d = map.raycast([500.0, 64.0, 20.0], [1.0, 0.0, 0.0], 400.0);
        assert!(
            (d - 100.0).abs() < 4.0,
            "level horizontal ray should hit Hub Shrine side at dist ~100, got {d}"
        );
    }

    #[test]
    fn quake_attract_mode_progresses_past_entry_grunt() {
        let mut engine = QuakeEngine::default();
        engine.set_attract_mode(true);
        let mut max_x = engine.player.pos[0];
        for _ in 0..480 {
            engine.update(1.0 / 60.0);
            max_x = max_x.max(engine.player.pos[0]);
        }
        assert!(
            max_x > 340.0,
            "Quake attract mode should engage entry grunt and advance into hub, max_x={max_x}"
        );
    }
}
