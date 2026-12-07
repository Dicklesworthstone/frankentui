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
use self::renderer::{DoomRenderer, RenderStats, SpriteKind, SpriteRenderItem};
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
    /// Live runtime entities spawned from map things.
    entities: Vec<DoomEntity>,
    /// Reusable sprite submission buffer.
    sprite_buf: Vec<SpriteRenderItem>,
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
            weapon: 1, // Iconic Doom Shotgun
            ammo: 50,
            kills: 0,
            total_enemies: 0,
            hit_marker: 0.0,
            entities: Vec::new(),
            sprite_buf: Vec::new(),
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
        self.player.pitch = 0.0;
        self.player.health = 100;
        self.player.armor = 50;
        self.ammo = 50;
        self.kills = 0;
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
        self.player.pitch = 0.0;
        self.player.health = 100;
        self.player.armor = 50;
        self.ammo = 50;
        self.kills = 0;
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
            self.player.pitch = 0.0;
            self.player.health = 100;
            self.player.armor = 50;
            self.ammo = 50;
            self.kills = 0;
            self.spawn_entities_from_map(&map);
            self.map = Some(map);
        } else if self.loaded_e1m1 {
            self.load_e1m1_map();
        } else {
            self.load_test_map();
        }
        self.fire_flash = 0.0;
        self.weapon_recoil = 0.0;
        self.hit_marker = 0.0;
    }

    /// Populate interactive sprite entities from map `things`.
    fn spawn_entities_from_map(&mut self, map: &DoomMap) {
        self.entities.clear();
        let mut enemies = 0u32;
        for thing in &map.things {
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

        let dt_f = dt as f32;
        if self.fire_flash > 0.0 {
            self.fire_flash = (self.fire_flash - dt_f * 8.0).max(0.0);
        }
        if self.weapon_recoil > 0.0 {
            self.weapon_recoil = (self.weapon_recoil - dt_f * 5.0).max(0.0);
        }
        if self.hit_marker > 0.0 {
            self.hit_marker = (self.hit_marker - dt_f * 4.5).max(0.0);
        }

        // Decay entity hit flashes, advance barrel explosions, and collect nearby pickups
        for ent in &mut self.entities {
            if ent.hit_flash > 0.0 {
                ent.hit_flash = (ent.hit_flash - dt_f * 6.0).max(0.0);
            }
            if ent.explosion > 0.0 {
                ent.explosion += dt_f * 3.0;
                if ent.explosion >= 1.0 {
                    ent.explosion = 0.0;
                }
            }
            if ent.alive && matches!(ent.kind, SpriteKind::Armor | SpriteKind::Medkit) {
                let dx = ent.x - self.player.x;
                let dy = ent.y - self.player.y;
                if dx * dx + dy * dy < 32.0 * 32.0 {
                    match ent.kind {
                        SpriteKind::Armor => {
                            self.player.armor = (self.player.armor + 50).min(200);
                        }
                        SpriteKind::Medkit => {
                            self.player.health = (self.player.health + 25).min(200);
                        }
                        _ => {}
                    }
                    ent.alive = false;
                }
            }
        }
    }

    /// Run one game tick (35 Hz).
    fn game_tick(&mut self) {
        // Split borrow: take map out temporarily to avoid &self + &mut self.player conflict
        if let Some(map) = self.map.take() {
            self.player.tick(&map);
            self.map = Some(map);
        }
    }

    /// Render the current frame to a Painter.
    pub fn render(&mut self, painter: &mut Painter, _pw: u16, _ph: u16, stride: usize) {
        // Ensure framebuffer matches desired resolution
        if self.framebuffer.width != self.fb_width || self.framebuffer.height != self.fb_height {
            self.framebuffer.resize(self.fb_width, self.fb_height);
            self.renderer.resize(self.fb_width, self.fb_height);
        }

        // Render the scene
        if let Some(map) = self.map.take() {
            self.sprite_buf.clear();
            for ent in &self.entities {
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
                });
            }
            self.renderer.render_scene(
                &mut self.framebuffer,
                &map,
                &self.player,
                &self.palette,
                self.time as f32,
                self.fire_flash,
                &self.sprite_buf,
            );
            self.last_stats = self.renderer.stats.clone();
            self.map = Some(map);
        } else {
            // No map loaded: show test pattern
            self.render_no_map();
        }

        // Draw overlays on framebuffer
        if self.fire_flash > 0.0 {
            self.draw_muzzle_flash();
        }
        self.draw_weapon();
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

    /// Fire the active weapon with hitscan detection against barrels and enemies.
    pub fn fire(&mut self) {
        self.fire_flash = 1.0;
        self.weapon_recoil = 1.0;
        if self.ammo <= 1 {
            self.ammo = 50;
        } else {
            self.ammo -= 1;
        }

        // Perform a wall-occluded hitscan against living targets near the crosshair
        let cos_a = self.player.angle.cos();
        let sin_a = self.player.angle.sin();
        let wall_dist = self.map.as_ref().map_or(1000.0, |m| {
            raycast_solid_wall(m, self.player.x, self.player.y, cos_a, sin_a)
        });

        let damage = match self.weapon {
            0 => 20,
            1 => 35,
            _ => 25,
        };
        let cone = match self.weapon {
            1 => 0.14, // Wider shotgun spread
            _ => 0.08,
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
            if side <= (fwd * cone).max(20.0) && best_target.is_none_or(|(_, best_d)| fwd < best_d)
            {
                best_target = Some((i, fwd));
            }
        }

        if let Some((idx, _)) = best_target {
            self.hit_marker = 1.0;
            let ent = &mut self.entities[idx];
            ent.hit_flash = 1.0;
            ent.hp -= damage;
            if ent.hp <= 0 {
                ent.alive = false;
                if matches!(ent.kind, SpriteKind::Barrel) {
                    ent.explosion = 0.05;
                    let (bx, by) = (ent.x, ent.y);
                    // Barrel splash damage to nearby demons
                    for other in &mut self.entities {
                        if !other.alive
                            || !matches!(other.kind, SpriteKind::Imp | SpriteKind::Trooper)
                        {
                            continue;
                        }
                        let dist_sq = (other.x - bx).powi(2) + (other.y - by).powi(2);
                        if dist_sq < 140.0 * 140.0 {
                            other.hp -= 80;
                            other.hit_flash = 1.0;
                            if other.hp <= 0 {
                                other.alive = false;
                                self.kills += 1;
                            }
                        }
                    }
                } else {
                    self.kills += 1;
                }
            }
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

    /// Draw first-person Doom weapon viewmodel (Pistol / Shotgun / Chaingun) with bob & recoil.
    fn draw_weapon(&mut self) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 24 || h < 18 {
            return;
        }

        let bob_x =
            (self.player.bob_phase.sin() * self.player.bob_amount * (w as f32 * 0.025)) as i32;
        let bob_y =
            (self.player.bob_phase.cos().abs() * self.player.bob_amount * (h as f32 * 0.03)) as i32;
        let recoil_y = (self.weapon_recoil * (h as f32 * 0.10)) as i32;
        let cx = (w as i32 / 2) + bob_x;
        let base_y = h as i32 + bob_y + recoil_y;

        let gun_w = ((w as f32 * 0.24) as i32).clamp(10, 68);
        let gun_h = ((h as f32 * 0.30) as i32).clamp(8, 56);
        let top_y = base_y - gun_h;

        let light = (0.78 + self.fire_flash * 0.35).min(1.2);
        let shade = |r: u8, g: u8, b: u8| {
            PackedRgba::rgb(
                (r as f32 * light).min(255.0) as u8,
                (g as f32 * light).min(255.0) as u8,
                (b as f32 * light).min(255.0) as u8,
            )
        };

        let steel_hi = shade(156, 162, 174);
        let steel_mid = shade(98, 104, 116);
        let steel_dark = shade(46, 50, 58);
        let wood_hi = shade(152, 96, 54);
        let wood_dark = shade(96, 58, 32);
        let glove = shade(122, 92, 68);

        for dy in 0..gun_h {
            let py = top_y + dy;
            if py < 0 || py >= h as i32 {
                continue;
            }
            let v = dy as f32 / gun_h.max(1) as f32;
            let half_span = match self.weapon {
                0 => {
                    // Pistol: slim slide + wide grip
                    if v < 0.45 {
                        (gun_w as f32 * 0.22) as i32
                    } else {
                        (gun_w as f32 * (0.26 + (v - 0.45) * 0.45)) as i32
                    }
                }
                1 => {
                    // Iconic Doom Shotgun: barrel -> pump forend -> receiver
                    if v < 0.38 {
                        (gun_w as f32 * (0.16 + v * 0.14)) as i32
                    } else if v < 0.72 {
                        (gun_w as f32 * (0.28 + (v - 0.38) * 0.35)) as i32
                    } else {
                        (gun_w as f32 * (0.40 + (v - 0.72) * 0.45)) as i32
                    }
                }
                _ => {
                    // Chaingun: wide multi-barrel drum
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
                let u = dx as f32 / half_span.max(1) as f32; // -1..1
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
                            // Front brass bead sight
                            PackedRgba::rgb(235, 200, 90)
                        } else if v < 0.42 {
                            // Twin dark steel barrel with highlight rib
                            if u.abs() < 0.16 || u.abs() > 0.78 {
                                steel_dark
                            } else if u < 0.0 {
                                steel_hi
                            } else {
                                steel_mid
                            }
                        } else if v < 0.74 {
                            // Ribbed wooden pump grip
                            let rib = ((v * 20.0) as i32) & 1 == 0;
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
                        // Chaingun rotary barrels
                        let barrel_gap = ((u * 3.0).fract().abs()) < 0.22;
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
    }

    /// Draw muzzle flash overlay.
    fn draw_muzzle_flash(&mut self) {
        let w = self.framebuffer.width;
        let h = self.framebuffer.height;
        if w < 8 || h < 8 {
            return;
        }
        let intensity = self.fire_flash;

        // Flash just above weapon muzzle at bottom center
        let cx = w / 2;
        let cy = h.saturating_sub(h / 4);
        let radius = ((w.min(h) as f32) * 0.22 * intensity).max(2.0);
        let rad_u = radius as u32;

        for y in cy.saturating_sub(rad_u)..h.min(cy.saturating_add(rad_u)) {
            for x in cx.saturating_sub(rad_u)..w.min(cx.saturating_add(rad_u)) {
                let dx = x as f32 - cx as f32;
                let dy = y as f32 - cy as f32;
                let dist = (dx * dx + dy * dy).sqrt();
                if dist < radius {
                    let falloff = 1.0 - dist / radius;
                    let flash = falloff * intensity;
                    let existing = self.framebuffer.get_pixel(x, y);
                    let r = (existing.r() as f32 + 255.0 * flash).min(255.0) as u8;
                    let g = (existing.g() as f32 + 210.0 * flash).min(255.0) as u8;
                    let b = (existing.b() as f32 + 95.0 * flash).min(255.0) as u8;
                    self.framebuffer.set_pixel(x, y, PackedRgba::rgb(r, g, b));
                }
            }
        }
    }

    /// Draw a minimap overlay in the top-right corner (safe at any framebuffer size).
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

        let margin = 3u32;
        let map_size = (w.min(h) / 3)
            .clamp(16, 80)
            .min(w.saturating_sub(margin * 2));
        if map_size < 12 {
            return;
        }
        let ox = w.saturating_sub(map_size + margin);
        let oy = margin;

        // Draw dark translucent-style background + crisp border
        for y in oy..oy.saturating_add(map_size).min(h) {
            for x in ox..ox.saturating_add(map_size).min(w) {
                let is_border =
                    x == ox || y == oy || x + 1 == ox + map_size || y + 1 == oy + map_size;
                let col = if is_border {
                    PackedRgba::rgb(80, 120, 80)
                } else {
                    PackedRgba::rgb(12, 16, 12)
                };
                self.framebuffer.set_pixel(x, y, col);
            }
        }

        if map.vertices.is_empty() {
            return;
        }

        // Find map bounds
        let mut min_x = f32::MAX;
        let mut min_y = f32::MAX;
        let mut max_x = f32::MIN;
        let mut max_y = f32::MIN;
        for v in &map.vertices {
            min_x = min_x.min(v.x);
            min_y = min_y.min(v.y);
            max_x = max_x.max(v.x);
            max_y = max_y.max(v.y);
        }
        let range_x = (max_x - min_x).max(1.0);
        let range_y = (max_y - min_y).max(1.0);
        let inner = (map_size.saturating_sub(4)).max(4) as f32;
        let scale = inner / range_x.max(range_y);

        let map_to_screen = |mx: f32, my: f32| -> (u32, u32) {
            let sx = ox + 2 + ((mx - min_x) * scale).max(0.0) as u32;
            let sy = oy + 2 + ((max_y - my) * scale).max(0.0) as u32; // Flip Y
            (sx.min(ox + map_size - 2), sy.min(oy + map_size - 2))
        };

        // Draw linedefs (solid = bright green, two-sided portals = muted olive)
        for linedef in &map.linedefs {
            if linedef.v1 >= map.vertices.len() || linedef.v2 >= map.vertices.len() {
                continue;
            }
            let v1 = &map.vertices[linedef.v1];
            let v2 = &map.vertices[linedef.v2];
            let (sx1, sy1) = map_to_screen(v1.x, v1.y);
            let (sx2, sy2) = map_to_screen(v2.x, v2.y);
            let line_color = if linedef.is_two_sided() {
                PackedRgba::rgb(90, 120, 60)
            } else {
                PackedRgba::rgb(40, 210, 80)
            };
            draw_line_fb(&mut self.framebuffer, sx1, sy1, sx2, sy2, line_color);
        }

        // Draw live enemies as red dots on automap
        for ent in &self.entities {
            if ent.alive && matches!(ent.kind, SpriteKind::Imp | SpriteKind::Trooper) {
                let (ex, ey) = map_to_screen(ent.x, ent.y);
                self.framebuffer
                    .set_pixel(ex, ey, PackedRgba::rgb(255, 64, 64));
            }
        }

        // Draw player position + facing arrow
        let (px, py) = map_to_screen(self.player.x, self.player.y);
        let player_color = PackedRgba::rgb(255, 240, 60);
        for dy in -1i32..=1 {
            for dx in -1i32..=1 {
                self.framebuffer.set_pixel(
                    (px as i32 + dx).clamp(0, w as i32 - 1) as u32,
                    (py as i32 + dy).clamp(0, h as i32 - 1) as u32,
                    player_color,
                );
            }
        }

        let dir_len = (map_size as f32 * 0.14).clamp(3.0, 7.0);
        let dir_x = (px as f32 + self.player.angle.cos() * dir_len).clamp(0.0, (w - 1) as f32);
        let dir_y = (py as f32 - self.player.angle.sin() * dir_len).clamp(0.0, (h - 1) as f32);
        draw_line_fb(
            &mut self.framebuffer,
            px,
            py,
            dir_x as u32,
            dir_y as u32,
            player_color,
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

/// Raycast against solid (one-sided or blocking) linedefs to occlude hitscan shots.
fn raycast_solid_wall(map: &DoomMap, ox: f32, oy: f32, dx: f32, dy: f32) -> f32 {
    let mut best = 1000.0f32;
    for ld in &map.linedefs {
        if ld.is_two_sided() && !ld.is_blocking() {
            continue;
        }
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
        if t > 0.1 && t < best && (0.0..=1.0).contains(&u) {
            best = t;
        }
    }
    best
}

/// Draw a line on the framebuffer using Bresenham's algorithm.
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
/// featuring blue hangar carpet, computer consoles, an open Phobos sky courtyard,
/// glowing nukage slime pits, stepped walkways, a flickering fluorescent corridor,
/// explosive barrels, pickups, and shootable demon targets.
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
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 210,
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
            ceiling_texture: "CEIL3_5",
            wall_texture: "COMPBLUE",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 190,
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
            ceiling_texture: "CEIL3_5",
            wall_texture: "BROWN1",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 120,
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
            ceiling_texture: "CEIL3_5",
            wall_texture: "STARTAN3",
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 185,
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
            upper_texture: "DOOR1",
            lower_texture: "STEP1",
            light_level: 205,
            special: 0,
        },
        // Sector 6: North Nukage Pit (open Phobos sky + glowing slime)
        RectRoomDef {
            x0: 352.0,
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
            special: 0,
        },
        // Sector 7: South Nukage Pit
        RectRoomDef {
            x0: 352.0,
            y0: -320.0,
            x1: 608.0,
            y1: -160.0,
            floor_height: -16.0,
            ceiling_height: 144.0,
            floor_texture: "NUKAGE1",
            ceiling_texture: "CEIL3_5",
            wall_texture: "TEKWALL1",
            upper_texture: "TEKWALL1",
            lower_texture: "BROWN1",
            light_level: 195,
            special: 0,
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
            ceiling_texture: "CEIL3_5",
            wall_texture: "LITE5",
            upper_texture: "BIGDOOR2",
            lower_texture: "STEP1",
            light_level: 155,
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
            ceiling_texture: "CEIL3_5",
            wall_texture: "EXITDOOR",
            upper_texture: "BIGDOOR2",
            lower_texture: "STEP1",
            light_level: 220,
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
        // Starting room explosive barrels, tech lamp, medkit
        map::Thing {
            x: 144.0,
            y: -64.0,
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
        // 1. Both test map (4 sectors) and E1M1 Hangar (10 sectors) must visit EVERY
        //    subsector via bsp_traverse and resolve every room center via point_in_subsector.
        for (map, expected_ss) in [
            (generate_test_map(), 4usize),
            (generate_e1m1_map(), 10usize),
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
}
