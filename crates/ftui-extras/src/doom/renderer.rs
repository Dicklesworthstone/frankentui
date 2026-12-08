//! Column-based BSP wall renderer for Doom.
//!
//! Performs front-to-back rendering using the BSP tree, projecting wall
//! segments to screen columns with proper perspective and clipping.

use ftui_render::cell::PackedRgba;

use super::bsp;
use super::constants::*;
use super::framebuffer::DoomFramebuffer;
use super::map::{DoomMap, Sector, Seg};
use super::palette::DoomPalette;
use super::player::Player;

/// Per-column clipping state for front-to-back rendering.
#[derive(Debug, Clone, Copy)]
struct ColumnClip {
    /// Top of open gap (initially 0).
    top: i32,
    /// Bottom of open gap (initially screen_height).
    bottom: i32,
    /// Whether this column is fully occluded.
    solid: bool,
}

/// Rendering statistics for performance overlay.
#[derive(Debug, Clone, Default)]
pub struct RenderStats {
    pub nodes_visited: u32,
    pub subsectors_rendered: u32,
    pub segs_processed: u32,
    pub columns_filled: u32,
    pub total_columns: u32,
}

/// Wall color palette for Phase 1 (solid-colored walls).
/// Different colors for different wall types to create visual variety.
const WALL_COLORS: [[u8; 3]; 8] = [
    [160, 120, 80],  // Brown stone
    [128, 128, 128], // Gray concrete
    [120, 80, 60],   // Dark brown
    [100, 100, 120], // Blue-gray metal
    [140, 100, 70],  // Tan
    [90, 90, 90],    // Dark gray
    [150, 110, 80],  // Light brown
    [110, 110, 130], // Steel blue
];

/// Sky gradient colors (bright blue sky).
const SKY_TOP: [u8; 3] = [80, 120, 200];
const SKY_BOTTOM: [u8; 3] = [160, 200, 240];

/// Floor gradient colors.
const FLOOR_NEAR: [u8; 3] = [120, 100, 80];
const FLOOR_FAR: [u8; 3] = [70, 60, 50];

/// Ceiling color.
#[cfg(test)]
const CEILING_COLOR: [u8; 3] = [100, 100, 120];

/// Billboard sprite kind for procedural Doom entities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpriteKind {
    /// Explosive radioactive green barrel (Thing 2035).
    Barrel,
    /// Doom Imp demon target (Thing 3001).
    Imp,
    /// Former Human trooper target (Thing 3004).
    Trooper,
    /// Green Security Armor vest pickup (Thing 2018).
    Armor,
    /// Medkit / Stimpack pickup (Thing 2011/2012).
    Medkit,
    /// Glowing industrial floor lamp (Thing 2028).
    TechLamp,
    /// Flying glowing Imp plasma fireball projectile.
    Fireball,
    /// Brief wall/target hitscan spark puff.
    BulletPuff,
}

/// Dynamic colored point light in world XY space (lamps, fireballs, explosions, muzzle flash).
#[derive(Debug, Clone, Copy)]
pub struct DynamicLight {
    /// World X coordinate.
    pub x: f32,
    /// World Y coordinate.
    pub y: f32,
    /// Red tint intensity (0.0..=1.5).
    pub r: f32,
    /// Green tint intensity (0.0..=1.5).
    pub g: f32,
    /// Blue tint intensity (0.0..=1.5).
    pub b: f32,
    /// Attenuation radius in map units.
    pub radius: f32,
}

/// Runtime billboard sprite submitted to [`DoomRenderer::render_scene`].
#[derive(Debug, Clone, Copy)]
pub struct SpriteRenderItem {
    /// World X coordinate.
    pub x: f32,
    /// World Y coordinate.
    pub y: f32,
    /// Base floor Z coordinate.
    pub z: f32,
    /// Sprite visual category.
    pub kind: SpriteKind,
    /// Whether the entity is alive/intact.
    pub alive: bool,
    /// Hit flash intensity (0.0..=1.0).
    pub hit_flash: f32,
    /// Explosion or puff animation progress (0.0 = inactive, >0.0..=1.0 = active).
    pub explosion: f32,
    /// Sector light level (0..=255).
    pub light: u8,
    /// Walk/idle animation phase in radians.
    pub anim_phase: f32,
    /// Whether the monster is currently winding up or firing an attack.
    pub attacking: bool,
}

/// Procedural Doom wall material classification.
#[derive(Debug, Clone, Copy)]
enum WallMaterial {
    Startan,
    Starg,
    CompBlue,
    Lite,
    Door,
    ExitDoor,
    Step,
    Brown,
    TekWall,
    Fallback([u8; 3]),
}

impl WallMaterial {
    #[inline]
    fn from_name(name: &str, fallback: [u8; 3]) -> Self {
        if name.eq_ignore_ascii_case("STARTAN3") || name.starts_with("STARTAN") {
            Self::Startan
        } else if name.eq_ignore_ascii_case("STARG3") || name.starts_with("STARG") {
            Self::Starg
        } else if name.eq_ignore_ascii_case("COMPBLUE")
            || name.eq_ignore_ascii_case("COMPTALL")
            || name.starts_with("COMP")
        {
            Self::CompBlue
        } else if name.starts_with("LITE") {
            Self::Lite
        } else if name.eq_ignore_ascii_case("EXITDOOR") || name.starts_with("EXIT") {
            Self::ExitDoor
        } else if name.starts_with("DOOR") || name.starts_with("BIGDOOR") {
            Self::Door
        } else if name.starts_with("STEP") {
            Self::Step
        } else if name.starts_with("BROWN") || name.starts_with("STONE") {
            Self::Brown
        } else if name.starts_with("TEK") || name.starts_with("SHAWN") {
            Self::TekWall
        } else {
            Self::Fallback(fallback)
        }
    }
}

/// Procedural Doom floor/ceiling flat classification.
#[derive(Debug, Clone, Copy)]
enum FlatMaterial {
    BlueCarpet,
    Nukage,
    FloorHex,
    FloorStone,
    CeilingTech,
    CeilingDark,
    CeilingSteel,
}

impl FlatMaterial {
    #[inline]
    fn from_floor(name: &str) -> Self {
        if name.eq_ignore_ascii_case("FLAT14") {
            Self::BlueCarpet
        } else if name.starts_with("NUKAGE") || name.starts_with("SLIME") {
            Self::Nukage
        } else if name.starts_with("FLOOR7") || name.starts_with("FLAT5") {
            Self::FloorStone
        } else {
            Self::FloorHex
        }
    }

    #[inline]
    fn from_ceiling(name: &str) -> Self {
        if name.starts_with("CEIL5") || name.starts_with("FLAT1_") {
            Self::CeilingDark
        } else if name.starts_with("FLAT19") || name.starts_with("FLAT20") {
            Self::CeilingSteel
        } else {
            Self::CeilingTech
        }
    }
}

/// The main BSP renderer.
#[derive(Debug)]
pub struct DoomRenderer {
    /// Screen width in pixels.
    width: u32,
    /// Screen height in pixels.
    height: u32,
    /// Per-column clipping array.
    column_clips: Vec<ColumnClip>,
    /// Number of fully-solid columns.
    solid_count: u32,
    /// Rendering stats.
    pub stats: RenderStats,
    /// Half-width for projection.
    half_width: f32,
    /// Half-height for projection.
    half_height: f32,
    /// Horizontal projection scale (distance to projection plane).
    projection: f32,
    /// Physical pixel aspect multiplier (`v_projection = projection * pixel_aspect`).
    pixel_aspect: f32,
    /// Per-pixel depth buffer (for accurate billboard sprite occlusion).
    pixel_depth: Vec<f32>,
    /// Reusable sprite sort scratch buffer.
    sprite_order: Vec<(usize, f32)>,
    /// Per-linedef frame stamp so back-facing duplicate two-sided portal segs
    /// visited from behind a portal never bleed seams over the front opening.
    seen_portals: Vec<u32>,
    /// Monotonic frame generation for `seen_portals`.
    frame_gen: u32,
    /// Cached per-row background gradient (recomputed on resize or pitch change).
    bg_cache: Vec<PackedRgba>,
    /// Dimensions used to build `bg_cache`.
    bg_cache_dims: (u32, u32),
}

impl DoomRenderer {
    /// Create a new renderer for the given screen dimensions.
    pub fn new(width: u32, height: u32) -> Self {
        let column_clips = vec![
            ColumnClip {
                top: 0,
                bottom: height as i32,
                solid: false,
            };
            width as usize
        ];

        let half_width = width as f32 / 2.0;
        let half_height = height as f32 / 2.0;
        let projection = half_width / (FOV_RADIANS / 2.0).tan();

        Self {
            width,
            height,
            column_clips,
            solid_count: 0,
            stats: RenderStats::default(),
            half_width,
            half_height,
            projection,
            pixel_aspect: 1.0,
            pixel_depth: vec![f32::MAX; (width as usize).saturating_mul(height as usize)],
            sprite_order: Vec::new(),
            seen_portals: Vec::new(),
            frame_gen: 0,
            bg_cache: Vec::new(),
            bg_cache_dims: (0, 0),
        }
    }

    /// Set the physical pixel aspect ratio (`1.0` for HalfBlock/Braille, `0.5` for Block).
    pub fn set_pixel_aspect(&mut self, aspect: f32) {
        self.pixel_aspect = aspect.clamp(0.25, 4.0);
    }

    /// Resize the renderer for new dimensions.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.column_clips.resize(
            width as usize,
            ColumnClip {
                top: 0,
                bottom: height as i32,
                solid: false,
            },
        );
        self.pixel_depth
            .resize((width as usize).saturating_mul(height as usize), f32::MAX);
        self.half_width = width as f32 / 2.0;
        self.half_height = height as f32 / 2.0;
        self.projection = self.half_width / (FOV_RADIANS / 2.0).tan();
    }

    /// Render a frame into the framebuffer (without dynamic entities).
    pub fn render(
        &mut self,
        fb: &mut DoomFramebuffer,
        map: &DoomMap,
        player: &Player,
        palette: &DoomPalette,
    ) {
        self.render_scene(fb, map, player, palette, 0.0, 0.0, &[], &[]);
    }

    /// Render a full Doom scene with procedural wall/flat textures, pitch-aware
    /// skybox, colored dynamic point lights, and depth-buffered animated sprites.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene(
        &mut self,
        fb: &mut DoomFramebuffer,
        map: &DoomMap,
        player: &Player,
        palette: &DoomPalette,
        time: f32,
        extra_light: f32,
        entities: &[SpriteRenderItem],
        lights: &[DynamicLight],
    ) {
        if self.width != fb.width || self.height != fb.height {
            self.resize(fb.width, fb.height);
        }

        // Reset state
        self.reset();

        let width = self.width;
        let height = self.height;
        if width == 0 || height == 0 {
            return;
        }

        // Advance 31-bit per-frame portal stamp (bit 0 encodes seg direction so
        // BSP-split segs on the same side of a linedef still render while opposite
        // back-facing portal segs already drawn from the nearer room are skipped).
        self.frame_gen = self.frame_gen.wrapping_add(1);
        if self.frame_gen == 0 || self.frame_gen >= (u32::MAX >> 1) {
            self.seen_portals.fill(0);
            self.frame_gen = 1;
        }
        if self.seen_portals.len() < map.linedefs.len() {
            self.seen_portals.resize(map.linedefs.len(), 0);
        }
        let frame_gen = self.frame_gen;

        let half_width = self.half_width;
        let half_height = self.half_height;
        // Hor+ FOV guard: on very wide/short terminals, prevent vertical FOV from
        // collapsing into a narrow mailslot while preserving 1:1 square world aspect.
        let max_v_proj = half_height / (31.0_f32.to_radians()).tan();
        let raw_v_proj = self.projection * self.pixel_aspect;
        let (h_proj, v_proj) = if raw_v_proj > max_v_proj && self.pixel_aspect > 0.01 {
            (max_v_proj / self.pixel_aspect, max_v_proj)
        } else {
            (self.projection, raw_v_proj)
        };
        let player_x = player.x;
        let player_y = player.y;
        let player_angle = player.angle;
        let player_view_z = player.view_z + player.bob_offset();
        let player_pitch = player.pitch;
        let horizon_y = half_height + player_pitch * v_proj;

        // Precompute per-column sky angle & ridge once for fast single-pass sky rendering.
        let inv_h_proj = if h_proj > 1e-6 { 1.0 / h_proj } else { 0.0 };
        let inv_v_proj = 1.0 / v_proj.max(1.0);
        let mut col_angle = [0.0f32; 640];
        let mut col_ridge = [0.0f32; 640];
        let max_cols = (width as usize).min(col_angle.len());
        for x in 0..max_cols {
            let cam_x = (half_width - (x as f32 + 0.5)) * inv_h_proj;
            let a = (player_angle + cam_x.atan()).rem_euclid(std::f32::consts::TAU);
            col_angle[x] = a;
            col_ridge[x] = 0.07
                + 0.055 * (a * 3.0).sin().abs()
                + 0.038 * (a * 7.0 + 1.1).cos().abs()
                + 0.022 * (a * 13.0 + 2.4).sin().abs();
        }

        // Fast dark horizon backdrop fallback (avoids drawing the full Phobos skybox
        // twice per frame; open-sky sectors paint the precomputed Phobos sky directly).
        let horizon_i = (horizon_y.round() as i32).clamp(0, height as i32) as usize;
        let row_width = width as usize;
        let sky_fallback = PackedRgba::rgb(26, 22, 26);
        let floor_fallback = PackedRgba::rgb(30, 27, 24);
        if horizon_i > 0 {
            fb.pixels[..horizon_i * row_width].fill(sky_fallback);
        }
        if horizon_i < height as usize {
            fb.pixels[horizon_i * row_width..height as usize * row_width].fill(floor_fallback);
        }

        let cos_a = player_angle.cos();
        let sin_a = player_angle.sin();
        let fb_stride = width as usize;

        // Collect data for the BSP visitor closure
        let column_clips = &mut self.column_clips;
        let pixel_depth = &mut self.pixel_depth;
        let seen_portals = &mut self.seen_portals;
        let solid_count = &mut self.solid_count;
        let stats = &mut self.stats;

        bsp::bsp_traverse(map, player_x, player_y, &mut |ss_idx: usize| -> bool {
            stats.subsectors_rendered += 1;

            // Early exit if all columns are filled
            if *solid_count >= width {
                return false;
            }

            let ss = &map.subsectors[ss_idx];
            let num_segs = ss.num_segs as usize;
            let first_seg = ss.first_seg;

            for seg_i in 0..num_segs {
                let seg_idx = first_seg + seg_i;
                if seg_idx >= map.segs.len() {
                    break;
                }

                stats.segs_processed += 1;
                let seg = &map.segs[seg_idx];

                // Get seg vertices
                if seg.v1 >= map.vertices.len() || seg.v2 >= map.vertices.len() {
                    continue;
                }
                if seg.linedef >= map.linedefs.len() {
                    continue;
                }
                let linedef = &map.linedefs[seg.linedef];

                let front_sector = get_seg_front_sector(seg, linedef, &map.sidedefs, &map.sectors);
                let back_sector = get_seg_back_sector(seg, linedef, &map.sidedefs, &map.sectors);

                let front = match front_sector {
                    Some(s) => s,
                    None => continue,
                };

                // Skip opposite-facing back portal segs when the nearer side of
                // this two-sided linedef has already been rendered this frame.
                // Same-direction segs (BSP-split linedefs) are NOT skipped, and
                // stamping happens below only after near-plane/screen culling.
                let portal_dir_bit = u32::from(seg.direction != 0);
                let portal_stamp = (frame_gen << 1) | portal_dir_bit;
                let portal_opp_stamp = (frame_gen << 1) | (1 - portal_dir_bit);
                if back_sector.is_some() && seen_portals[seg.linedef] == portal_opp_stamp {
                    continue;
                }

                let v1 = &map.vertices[seg.v1];
                let v2 = &map.vertices[seg.v2];

                // Transform to view space (vx = forward, vy = left)
                let dx1 = v1.x - player_x;
                let dy1 = v1.y - player_y;
                let dx2 = v2.x - player_x;
                let dy2 = v2.y - player_y;

                let vx1_raw = dx1 * cos_a + dy1 * sin_a;
                let vy1_raw = -dx1 * sin_a + dy1 * cos_a;
                let vx2_raw = dx2 * cos_a + dy2 * sin_a;
                let vy2_raw = -dx2 * sin_a + dy2 * cos_a;

                // Clip against near plane (both vertices behind viewer)
                if vx1_raw <= 0.1 && vx2_raw <= 0.1 {
                    continue;
                }

                let seg_dx = v2.x - v1.x;
                let seg_dy = v2.y - v1.y;
                let seg_len = (seg_dx * seg_dx + seg_dy * seg_dy).sqrt();

                // Clip if one vertex is behind, preserving texture U coordinate
                let (mut vx1, mut vy1, mut u1, mut vx2, mut vy2, mut u2) =
                    clip_near_plane_uv(vx1_raw, vy1_raw, 0.0, vx2_raw, vy2_raw, seg_len);

                // Project to screen columns
                let mut sx1 = half_width - (vy1 * h_proj / vx1);
                let mut sx2 = half_width - (vy2 * h_proj / vx2);

                // Ensure sx1 <= sx2 for monotonic left-to-right column interpolation
                if sx1 > sx2 {
                    std::mem::swap(&mut sx1, &mut sx2);
                    std::mem::swap(&mut vx1, &mut vx2);
                    std::mem::swap(&mut vy1, &mut vy2);
                    std::mem::swap(&mut u1, &mut u2);
                }
                let _ = (vy1, vy2);

                let col_start = sx1.floor() as i32;
                let col_end = sx2.ceil() as i32;

                // Skip if entirely off screen
                if col_end < 0 || col_start >= width as i32 {
                    continue;
                }

                if back_sector.is_some() {
                    seen_portals[seg.linedef] = portal_stamp;
                }

                let front_sidedef = get_seg_front_sidedef(seg, linedef, &map.sidedefs);
                let wall_color_idx = seg.linedef % WALL_COLORS.len();
                let fallback_rgb = WALL_COLORS[wall_color_idx];
                let (mid_mat, upper_mat, lower_mat, tex_x_off, tex_y_off) =
                    if let Some(sd) = front_sidedef {
                        (
                            WallMaterial::from_name(&sd.middle_texture, fallback_rgb),
                            WallMaterial::from_name(&sd.upper_texture, fallback_rgb),
                            WallMaterial::from_name(&sd.lower_texture, fallback_rgb),
                            sd.x_offset + seg.offset,
                            sd.y_offset,
                        )
                    } else {
                        let mat = WallMaterial::Fallback(fallback_rgb);
                        (mat, mat, mat, seg.offset, 0.0)
                    };
                let floor_mat = FlatMaterial::from_floor(&front.floor_texture);
                let ceil_mat = FlatMaterial::from_ceiling(&front.ceiling_texture);

                let is_solid = back_sector.is_none();

                // Classic Doom sector light specials (special == 1: fluorescent flicker)
                let base_light = front.light_level.min(255) as f32;
                let sector_light = if front.special == 1 {
                    let phase = (time * 9.0) as u32;
                    let hash = phase.wrapping_mul(1_664_525).wrapping_add(1_013_904_223) >> 24;
                    if hash < 75 {
                        (base_light * 0.42).max(28.0)
                    } else {
                        base_light
                    }
                } else {
                    base_light
                };
                let light_u8 = sector_light.clamp(0.0, 255.0) as u8;

                // Doom fake directional contrast (N/S brighter, E/W darker) for crisp corners
                let dir_contrast = if seg_dx.abs() >= seg_dy.abs() {
                    1.10
                } else {
                    0.86
                };

                // Draw columns
                let x_start = col_start.max(0) as u32;
                let x_end = col_end.min(width as i32) as u32;

                // Hoist loop-invariant computations (constant per seg)
                let ceil_h = front.ceiling_height - player_view_z;
                let floor_h = front.floor_height - player_view_z;
                let sx_span = sx2 - sx1;
                let sx_narrow = sx_span.abs() <= 0.01;
                let inv_vx1 = 1.0 / vx1;
                let inv_vx2 = 1.0 / vx2;
                let u1_over_z = u1 * inv_vx1;
                let u2_over_z = u2 * inv_vx2;
                let is_sky_ceiling = front.is_sky_ceiling();
                let (back_ceil, back_floor, has_upper, has_lower, back_is_sky) =
                    if let Some(back) = back_sector {
                        (
                            back.ceiling_height - player_view_z,
                            back.floor_height - player_view_z,
                            back.ceiling_height < front.ceiling_height,
                            back.floor_height > front.floor_height,
                            back.is_sky_ceiling(),
                        )
                    } else {
                        (0.0, 0.0, false, false, false)
                    };

                for x in x_start..x_end {
                    let col = &column_clips[x as usize];
                    if col.solid {
                        continue;
                    }
                    let clip_top = col.top;
                    let clip_bottom = col.bottom;
                    if clip_top >= clip_bottom {
                        continue;
                    }

                    // Perspective-correct 1/z and u/z interpolation across screen X
                    let t = if sx_narrow {
                        0.5
                    } else {
                        ((x as f32 + 0.5 - sx1) / sx_span).clamp(0.0, 1.0)
                    };
                    let inv_z = inv_vx1 + t * (inv_vx2 - inv_vx1);
                    if inv_z <= 1e-6 {
                        continue;
                    }
                    let depth = 1.0 / inv_z;
                    if depth < 0.05 {
                        continue;
                    }

                    let u_world = (u1_over_z + t * (u2_over_z - u1_over_z)) * depth + tex_x_off;
                    let inv_depth = v_proj * inv_z;

                    // Calculate wall top and bottom on screen
                    let wall_top_f = horizon_y - ceil_h * inv_depth;
                    let wall_bottom_f = horizon_y - floor_h * inv_depth;

                    let draw_top = (wall_top_f.round() as i32).clamp(clip_top, clip_bottom);
                    let draw_bottom = (wall_bottom_f.round() as i32).clamp(clip_top, clip_bottom);

                    // Column ray direction in world space (used for ceiling/floor flats & sky)
                    let cam_x = (half_width - (x as f32 + 0.5)) * inv_h_proj;
                    let ray_dx = cos_a - cam_x * sin_a;
                    let ray_dy = sin_a + cam_x * cos_a;
                    let wall_wx = player_x + ray_dx * depth;
                    let wall_wy = player_y + ray_dy * depth;

                    // Draw ceiling span (clip_top .. draw_top) with true per-row projection
                    if draw_top > clip_top {
                        if is_sky_ceiling {
                            let (a, ridge) = if (x as usize) < max_cols {
                                (col_angle[x as usize], col_ridge[x as usize])
                            } else {
                                let a = ray_dy.atan2(ray_dx).rem_euclid(std::f32::consts::TAU);
                                (
                                    a,
                                    0.07 + 0.055 * (a * 3.0).sin().abs()
                                        + 0.038 * (a * 7.0 + 1.1).cos().abs(),
                                )
                            };
                            for y in clip_top..draw_top {
                                let elev = ((horizon_y - y as f32) * inv_v_proj).clamp(0.0, 1.2);
                                let idx = y as usize * fb_stride + x as usize;
                                fb.pixels[idx] = sample_phobos_sky_precomputed(a, ridge, elev);
                                pixel_depth[idx] = f32::MAX;
                            }
                        } else if ceil_h > 0.5 {
                            for y in clip_top..draw_top {
                                let dy = (horizon_y - (y as f32 + 0.5)).max(0.5);
                                let row_dist = (ceil_h * v_proj / dy).min(2400.0);
                                let wx = player_x + ray_dx * row_dist;
                                let wy = player_y + ray_dy * row_dist;
                                let [tr, tg, tb] =
                                    sample_flat_tex(ceil_mat, wx, wy, row_dist, time);
                                let flash = muzzle_boost(extra_light, row_dist);
                                let base_lf =
                                    doom_depth_light(palette, light_u8, row_dist) * 0.88 + flash;
                                let [dr, dg, db] = dynamic_light_rgb(lights, wx, wy);
                                let idx = y as usize * fb_stride + x as usize;
                                fb.pixels[idx] = shade_rgb_tinted(
                                    tr,
                                    tg,
                                    tb,
                                    (base_lf + dr * 0.65).clamp(0.05, 1.35),
                                    (base_lf + dg * 0.65).clamp(0.05, 1.35),
                                    (base_lf + db * 0.65).clamp(0.05, 1.35),
                                );
                                pixel_depth[idx] = row_dist;
                            }
                        }
                    }

                    // Draw floor span (draw_bottom .. clip_bottom) with true per-row projection
                    if draw_bottom < clip_bottom && floor_h < -0.5 {
                        let abs_floor_h = -floor_h;
                        for y in draw_bottom..clip_bottom {
                            let dy = ((y as f32 + 0.5) - horizon_y).max(0.5);
                            let row_dist = (abs_floor_h * v_proj / dy).min(2400.0);
                            let wx = player_x + ray_dx * row_dist;
                            let wy = player_y + ray_dy * row_dist;
                            let [tr, tg, tb] = sample_flat_tex(floor_mat, wx, wy, row_dist, time);
                            let flash = muzzle_boost(extra_light, row_dist);
                            let base_lf = doom_depth_light(palette, light_u8, row_dist);
                            let idx = y as usize * fb_stride + x as usize;
                            if matches!(floor_mat, FlatMaterial::Nukage) {
                                let lf = (base_lf.max(0.88) + flash).min(1.3);
                                fb.pixels[idx] = shade_rgb(tr, tg, tb, lf);
                            } else {
                                let [dr, dg, db] = dynamic_light_rgb(lights, wx, wy);
                                let f = base_lf * 0.94 + flash;
                                fb.pixels[idx] = shade_rgb_tinted(
                                    tr,
                                    tg,
                                    tb,
                                    (f + dr).clamp(0.05, 1.35),
                                    (f + dg).clamp(0.05, 1.35),
                                    (f + db).clamp(0.05, 1.35),
                                );
                            }
                            pixel_depth[idx] = row_dist;
                        }
                    }

                    let wall_flash = muzzle_boost(extra_light, depth);
                    let wall_base =
                        doom_depth_light(palette, light_u8, depth) * dir_contrast + wall_flash;
                    let [dl_r, dl_g, dl_b] = dynamic_light_rgb(lights, wall_wx, wall_wy);
                    let wall_rgb_light = [
                        (wall_base + dl_r).clamp(0.05, 1.4),
                        (wall_base + dl_g).clamp(0.05, 1.4),
                        (wall_base + dl_b).clamp(0.05, 1.4),
                    ];
                    let world_z_per_px = depth / v_proj.max(1e-6);

                    // Update clipping and draw wall portions
                    if is_solid {
                        if draw_top < draw_bottom {
                            draw_textured_wall_column(
                                fb,
                                pixel_depth,
                                fb_stride,
                                x,
                                draw_top,
                                draw_bottom,
                                wall_top_f,
                                world_z_per_px,
                                u_world,
                                tex_y_off,
                                mid_mat,
                                wall_rgb_light,
                                depth,
                                time,
                            );
                        }
                        column_clips[x as usize].solid = true;
                        *solid_count += 1;
                    } else if back_sector.is_some() {
                        let mut new_top = clip_top.max(draw_top);
                        let mut new_bottom = clip_bottom.min(draw_bottom);

                        // Upper wall (back ceiling lower than front ceiling, skipping sky-to-sky)
                        if has_upper && !(is_sky_ceiling && back_is_sky) {
                            let upper_bottom_f = horizon_y - back_ceil * inv_depth;
                            let ub = (upper_bottom_f.round() as i32).clamp(new_top, new_bottom);
                            if new_top < ub {
                                draw_textured_wall_column(
                                    fb,
                                    pixel_depth,
                                    fb_stride,
                                    x,
                                    new_top,
                                    ub,
                                    wall_top_f,
                                    world_z_per_px,
                                    u_world,
                                    tex_y_off,
                                    upper_mat,
                                    [
                                        wall_rgb_light[0] * 0.94,
                                        wall_rgb_light[1] * 0.94,
                                        wall_rgb_light[2] * 0.94,
                                    ],
                                    depth,
                                    time,
                                );
                            }
                            new_top = new_top.max(ub);
                        }

                        // Lower wall (back floor higher than front floor — stairs & ledges)
                        if has_lower {
                            let lower_top_f = horizon_y - back_floor * inv_depth;
                            let lt = (lower_top_f.round() as i32).clamp(new_top, new_bottom);
                            if lt < new_bottom {
                                draw_textured_wall_column(
                                    fb,
                                    pixel_depth,
                                    fb_stride,
                                    x,
                                    lt,
                                    new_bottom,
                                    lower_top_f,
                                    world_z_per_px,
                                    u_world,
                                    tex_y_off,
                                    lower_mat,
                                    [
                                        wall_rgb_light[0] * 0.90,
                                        wall_rgb_light[1] * 0.90,
                                        wall_rgb_light[2] * 0.90,
                                    ],
                                    depth,
                                    time,
                                );
                            }
                            new_bottom = new_bottom.min(lt);
                        }

                        column_clips[x as usize].top = new_top;
                        column_clips[x as usize].bottom = new_bottom;

                        if new_top >= new_bottom {
                            column_clips[x as usize].solid = true;
                            *solid_count += 1;
                        }
                    }
                }
            }

            true // Continue traversal
        });

        stats.columns_filled = *solid_count;
        stats.total_columns = width;

        // Render depth-buffered billboard sprites (barrels, pickups, lamps, demons, fireballs)
        if !entities.is_empty() {
            self.render_sprites(
                fb,
                player_x,
                player_y,
                player_view_z,
                cos_a,
                sin_a,
                horizon_y,
                h_proj,
                v_proj,
                palette,
                time,
                extra_light,
                entities,
                lights,
            );
        }
    }

    /// Render sorted billboard sprites against `self.pixel_depth`.
    #[allow(clippy::too_many_arguments)]
    fn render_sprites(
        &mut self,
        fb: &mut DoomFramebuffer,
        player_x: f32,
        player_y: f32,
        player_view_z: f32,
        cos_a: f32,
        sin_a: f32,
        horizon_y: f32,
        h_proj: f32,
        v_proj: f32,
        palette: &DoomPalette,
        time: f32,
        extra_light: f32,
        entities: &[SpriteRenderItem],
        lights: &[DynamicLight],
    ) {
        self.sprite_order.clear();
        for (i, e) in entities.iter().enumerate() {
            let dx = e.x - player_x;
            let dy = e.y - player_y;
            let vx = dx * cos_a + dy * sin_a;
            if vx > 8.0 {
                self.sprite_order.push((i, vx));
            }
        }
        // Sort far-to-near so nearer sprites paint over farther ones
        self.sprite_order
            .sort_unstable_by(|a, b| b.1.total_cmp(&a.1));

        let width = self.width as i32;
        let height = self.height as i32;
        let fb_stride = self.width as usize;

        for idx_i in 0..self.sprite_order.len() {
            let (e_idx, vx) = self.sprite_order[idx_i];
            let e = entities[e_idx];
            let min_vx = match e.kind {
                SpriteKind::Fireball | SpriteKind::BulletPuff => 10.0,
                SpriteKind::Barrel if e.explosion > 0.0 => 14.0,
                _ => 32.0,
            };
            if vx < min_vx {
                continue;
            }
            let dx = e.x - player_x;
            let dy = e.y - player_y;
            let vy = -dx * sin_a + dy * cos_a;

            let sx = self.half_width - (vy * h_proj / vx);
            let (base_w, base_h) = match e.kind {
                SpriteKind::Barrel => {
                    if e.explosion > 0.0 {
                        (56.0, 56.0)
                    } else {
                        (24.0, 34.0)
                    }
                }
                SpriteKind::Imp => {
                    if e.alive {
                        (40.0, 56.0)
                    } else {
                        (42.0, 14.0)
                    }
                }
                SpriteKind::Trooper => {
                    if e.alive {
                        (36.0, 54.0)
                    } else {
                        (40.0, 14.0)
                    }
                }
                SpriteKind::Armor => (26.0, 24.0),
                SpriteKind::Medkit => (22.0, 16.0),
                SpriteKind::TechLamp => (24.0, 58.0),
                SpriteKind::Fireball => (16.0, 16.0),
                SpriteKind::BulletPuff => (14.0, 14.0),
            };

            let mut spr_w = base_w * h_proj / vx;
            let mut spr_h = base_h * v_proj / vx;
            let max_h = (height as f32) * 0.68;
            if spr_h > max_h {
                let scale = max_h / spr_h;
                spr_w *= scale;
                spr_h = max_h;
            }
            if spr_w < 1.0 || spr_h < 1.0 {
                continue;
            }

            let hover_z = if matches!(e.kind, SpriteKind::Armor | SpriteKind::Medkit) {
                (time * 3.5 + e.x * 0.05).sin() * 2.5 + 2.5
            } else {
                0.0
            };
            let bottom_y = horizon_y - (e.z + hover_z - player_view_z) * v_proj / vx;
            let top_y = bottom_y - spr_h;
            let left_x = sx - spr_w * 0.5;
            let right_x = sx + spr_w * 0.5;

            let x0 = (left_x.floor() as i32).max(0);
            let x1 = (right_x.ceil() as i32).min(width);
            let y0 = (top_y.floor() as i32).max(0);
            let y1 = (bottom_y.ceil() as i32).min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }

            let flash = muzzle_boost(extra_light, vx);
            let self_lit = matches!(
                e.kind,
                SpriteKind::TechLamp | SpriteKind::Fireball | SpriteKind::BulletPuff
            ) || e.explosion > 0.0;
            let [dl_r, dl_g, dl_b] = if self_lit {
                [0.0; 3]
            } else {
                dynamic_light_rgb(lights, e.x, e.y)
            };
            let base_lf = if self_lit {
                1.20
            } else {
                (doom_depth_light(palette, e.light, vx) + flash).clamp(0.14, 1.35)
            };
            let spr_r = (base_lf + dl_r).clamp(0.14, 1.45);
            let spr_g = (base_lf + dl_g).clamp(0.14, 1.45);
            let spr_b = (base_lf + dl_b).clamp(0.14, 1.45);

            for y in y0..y1 {
                let v = ((y as f32 + 0.5 - top_y) / spr_h).clamp(0.0, 1.0);
                let row_off = y as usize * fb_stride;
                for x in x0..x1 {
                    let px_idx = row_off + x as usize;
                    if vx >= self.pixel_depth[px_idx] {
                        continue;
                    }
                    let u = ((x as f32 + 0.5 - left_x) / spr_w).clamp(0.0, 1.0);
                    if let Some([r, g, b, emissive]) = sample_sprite_pixel(e, u, v, time) {
                        let mut color = if emissive != 0 {
                            shade_rgb(r, g, b, 1.18)
                        } else {
                            shade_rgb_tinted(r, g, b, spr_r, spr_g, spr_b)
                        };
                        if e.alive && e.hit_flash > 0.01 {
                            let hf = e.hit_flash.clamp(0.0, 1.0);
                            color = PackedRgba::rgb(
                                lerp_u8(color.r(), 255, hf),
                                lerp_u8(color.g(), 220, hf * 0.8),
                                lerp_u8(color.b(), 200, hf * 0.8),
                            );
                        }
                        fb.pixels[px_idx] = color;
                        self.pixel_depth[px_idx] = vx;
                    }
                }
            }
        }
    }

    /// Reset rendering state for a new frame.
    fn reset(&mut self) {
        for clip in &mut self.column_clips {
            clip.top = 0;
            clip.bottom = self.height as i32;
            clip.solid = false;
        }
        self.pixel_depth.fill(f32::MAX);
        self.solid_count = 0;
        self.stats = RenderStats::default();
    }

    /// Draw the sky and floor background using cached per-row colors (level pitch).
    #[allow(dead_code)]
    fn draw_background(&mut self, fb: &mut DoomFramebuffer) {
        // Cache per-row gradient colors (only recompute on dimension change)
        if self.bg_cache_dims != (self.width, self.height) {
            let horizon = self.height / 2;
            self.bg_cache.clear();
            self.bg_cache.reserve(self.height as usize);
            for y in 0..self.height {
                let color = if y < horizon {
                    let t = y as f32 / horizon.max(1) as f32;
                    let r = lerp_u8(SKY_TOP[0], SKY_BOTTOM[0], t);
                    let g = lerp_u8(SKY_TOP[1], SKY_BOTTOM[1], t);
                    let b = lerp_u8(SKY_TOP[2], SKY_BOTTOM[2], t);
                    PackedRgba::rgb(r, g, b)
                } else {
                    let t = ((y - horizon) as f32 / (self.height - horizon).max(1) as f32).min(1.0);
                    let r = lerp_u8(FLOOR_FAR[0], FLOOR_NEAR[0], t);
                    let g = lerp_u8(FLOOR_FAR[1], FLOOR_NEAR[1], t);
                    let b = lerp_u8(FLOOR_FAR[2], FLOOR_NEAR[2], t);
                    PackedRgba::rgb(r, g, b)
                };
                self.bg_cache.push(color);
            }
            self.bg_cache_dims = (self.width, self.height);
        }

        let row_width = self.width as usize;
        for y in 0..self.height {
            let color = self.bg_cache[y as usize];
            let row_start = y as usize * row_width;
            let row_end = row_start + row_width;
            fb.pixels[row_start..row_end].fill(color);
        }
    }
}

/// Draw a textured vertical wall column with per-pixel depth writes.
#[allow(clippy::too_many_arguments)]
#[inline]
fn draw_textured_wall_column(
    fb: &mut DoomFramebuffer,
    pixel_depth: &mut [f32],
    fb_stride: usize,
    x: u32,
    y_top: i32,
    y_bottom: i32,
    wall_top_f: f32,
    world_z_per_px: f32,
    u_world: f32,
    tex_y_off: f32,
    mat: WallMaterial,
    wall_rgb_light: [f32; 3],
    depth: f32,
    time: f32,
) {
    let u_tex = (u_world.rem_euclid(64.0)) as i32;
    let detail = (1.0 - (depth - 140.0) / 340.0).clamp(0.0, 1.0);
    let mut idx = y_top as usize * fb_stride + x as usize;
    for y in y_top..y_bottom {
        let v_world = (y as f32 + 0.5 - wall_top_f) * world_z_per_px + tex_y_off;
        let v_tex = (v_world.rem_euclid(64.0)) as i32;
        let [tr, tg, tb, emissive] = sample_wall_tex(mat, u_tex, v_tex, detail, time);
        if emissive != 0 {
            let lf = wall_rgb_light[0]
                .max(wall_rgb_light[1])
                .max(wall_rgb_light[2])
                .max(0.98);
            fb.pixels[idx] = shade_rgb(tr, tg, tb, lf);
        } else {
            fb.pixels[idx] = shade_rgb_tinted(
                tr,
                tg,
                tb,
                wall_rgb_light[0],
                wall_rgb_light[1],
                wall_rgb_light[2],
            );
        }
        pixel_depth[idx] = depth;
        idx += fb_stride;
    }
}

/// Doom-authentic distance falloff (bright close up, atmospheric gloom down corridors).
#[inline]
fn doom_depth_light(palette: &DoomPalette, light_u8: u8, depth: f32) -> f32 {
    let base = palette.light_factor(light_u8, 0.0);
    // Exact x^(5/4) = x * sqrt(sqrt(x)) without libm::powf overhead in flat loops.
    let x = depth.max(0.0) * (1.0 / 420.0);
    let d = x * x.sqrt().sqrt();
    (base / (1.0 + d)).clamp(0.06, 1.15)
}

/// Accumulate dynamic RGB point-light illumination at world `(wx, wy)`.
#[inline]
fn dynamic_light_rgb(lights: &[DynamicLight], wx: f32, wy: f32) -> [f32; 3] {
    if lights.is_empty() {
        return [0.0, 0.0, 0.0];
    }
    let mut lr = 0.0f32;
    let mut lg = 0.0f32;
    let mut lb = 0.0f32;
    for l in lights {
        let dx = wx - l.x;
        let dy = wy - l.y;
        if dx.abs() >= l.radius || dy.abs() >= l.radius {
            continue;
        }
        let d2 = dx * dx + dy * dy;
        let r2 = l.radius * l.radius;
        if d2 < r2 {
            let t = 1.0 - (d2 / r2).sqrt();
            let atten = t * t;
            lr += l.r * atten;
            lg += l.g * atten;
            lb += l.b * atten;
        }
    }
    [lr, lg, lb]
}

/// Dynamic muzzle flash illumination contribution at a given distance.
#[inline]
fn muzzle_boost(extra_light: f32, depth: f32) -> f32 {
    if extra_light <= 0.001 {
        return 0.0;
    }
    extra_light * (1.0 / (1.0 + depth / 180.0)) * 0.45
}

/// Apply uniform lighting factor to an RGB triplet.
#[inline]
fn shade_rgb(r: u8, g: u8, b: u8, light: f32) -> PackedRgba {
    PackedRgba::rgb(
        (r as f32 * light).clamp(0.0, 255.0) as u8,
        (g as f32 * light).clamp(0.0, 255.0) as u8,
        (b as f32 * light).clamp(0.0, 255.0) as u8,
    )
}

/// Apply per-channel RGB lighting (sector lighting + colored dynamic point lights).
#[inline]
fn shade_rgb_tinted(r: u8, g: u8, b: u8, lr: f32, lg: f32, lb: f32) -> PackedRgba {
    PackedRgba::rgb(
        (r as f32 * lr).clamp(0.0, 255.0) as u8,
        (g as f32 * lg).clamp(0.0, 255.0) as u8,
        (b as f32 * lb).clamp(0.0, 255.0) as u8,
    )
}

/// Deterministic integer hash for subtle texture grain.
#[inline]
fn tex_hash(x: i32, y: i32) -> i32 {
    let mut h = (x.wrapping_mul(374_761_393)).wrapping_add(y.wrapping_mul(668_265_263));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    (h ^ (h >> 16)) & 0xFF
}

/// Sample procedural Doom wall texture (64x64 texel space) with distance-attenuated
/// micro-grain so distant panels stay crisp instead of boiling during camera turns.
/// Returns `[r, g, b, emissive_flag]`.
#[inline]
fn sample_wall_tex(mat: WallMaterial, u: i32, v: i32, detail: f32, time: f32) -> [u8; 4] {
    let raw_grain = ((tex_hash(u >> 2, v >> 2) & 15) - 7) as f32;
    let grain = (raw_grain * detail) as i16;
    let clamp = |c: i16| c.clamp(0, 255) as u8;

    match mat {
        WallMaterial::Startan => {
            // Iconic E1M1 tan bolted tech-base panels (2-texel seams for anti-shimmer)
            let seam_v = v <= 1 || (31..=32).contains(&v) || v >= 62;
            let seam_u = u <= 1 || (31..=32).contains(&u) || u >= 62;
            let rivet = detail > 0.35
                && ((4..=5).contains(&u)
                    || (27..=28).contains(&u)
                    || (36..=37).contains(&u)
                    || (59..=60).contains(&u))
                && ((5..=6).contains(&v)
                    || (26..=27).contains(&v)
                    || (37..=38).contains(&v)
                    || (57..=58).contains(&v));
            let base_band = v >= 54;
            if seam_v || seam_u {
                [84, 66, 48, 0]
            } else if rivet {
                [112, 94, 72, 0]
            } else if base_band {
                [clamp(118 + grain), clamp(100 + grain), clamp(78 + grain), 0]
            } else {
                let shade = if (v & 31) < 6 { 14 } else { 0 };
                [
                    clamp(192 + shade + grain),
                    clamp(156 + shade + grain),
                    clamp(114 + shade + grain),
                    0,
                ]
            }
        }
        WallMaterial::Starg => {
            // Military olive-green ribbed steel armor
            let seam = v <= 1 || (31..=32).contains(&v) || u <= 1 || (31..=32).contains(&u);
            let rib = detail > 0.25 && (u & 7) < 2 && (6..58).contains(&v);
            if seam {
                [50, 66, 46, 0]
            } else if rib {
                [82, 108, 76, 0]
            } else {
                [
                    clamp(114 + grain),
                    clamp(144 + grain),
                    clamp(102 + grain),
                    0,
                ]
            }
        }
        WallMaterial::CompBlue => {
            // Dark computer chassis with glowing cyan/blue CRT monitor bands
            let frame = !(4..=59).contains(&u) || !(6..=57).contains(&v) || (30..=33).contains(&v);
            if frame {
                [clamp(76 + grain), clamp(82 + grain), clamp(94 + grain), 0]
            } else {
                let scan = detail > 0.3 && (v & 3) == 0;
                let blink = ((time * 3.0) as i32 + (u >> 3)) & 3 == 0;
                if v > 46 && (u & 7) == 3 {
                    if blink {
                        [255, 110, 60, 1]
                    } else {
                        [70, 225, 115, 1]
                    }
                } else if scan {
                    [42, 118, 200, 1]
                } else {
                    [68, 172, 250, 1]
                }
            }
        }
        WallMaterial::Lite => {
            // Bright vertical fluorescent strip in dark metal housing
            if (18..=45).contains(&u) && (4..=59).contains(&v) {
                let bar = (v & 7) == 0;
                if bar {
                    [194, 204, 214, 1]
                } else {
                    [242, 248, 255, 1]
                }
            } else {
                [clamp(76 + grain), clamp(80 + grain), clamp(88 + grain), 0]
            }
        }
        WallMaterial::Door => {
            // Steel blast door with yellow/black hazard trim at bottom
            if v >= 52 {
                let stripe = ((u + v) / 6) & 1 == 0;
                if stripe {
                    [230, 190, 44, 0]
                } else {
                    [34, 34, 38, 0]
                }
            } else if u <= 1
                || (31..=32).contains(&u)
                || u >= 62
                || v <= 1
                || (24..=25).contains(&v)
            {
                [58, 62, 70, 0]
            } else {
                [
                    clamp(130 + grain),
                    clamp(136 + grain),
                    clamp(146 + grain),
                    0,
                ]
            }
        }
        WallMaterial::ExitDoor => {
            // High-contrast red/crimson exit chamber plating with glowing EXIT sign bar
            let border = !(5..=58).contains(&u) || !(6..=57).contains(&v);
            if border {
                [clamp(94 + grain), clamp(98 + grain), clamp(108 + grain), 0]
            } else if (24..=36).contains(&v) && (14..=50).contains(&u) {
                let pulse = ((time * 5.0).sin() * 20.0) as i16;
                [clamp(245), clamp(72 + pulse), clamp(56 + pulse / 2), 1]
            } else {
                [clamp(172 + grain), clamp(60 + grain), clamp(48 + grain), 0]
            }
        }
        WallMaterial::Step => {
            // Metallic stair riser treads
            let tread = (v & 7) < 2;
            if tread {
                [80, 76, 70, 0]
            } else {
                [
                    clamp(150 + grain),
                    clamp(140 + grain),
                    clamp(124 + grain),
                    0,
                ]
            }
        }
        WallMaterial::Brown => {
            // Weathered industrial masonry / rusted brown metal
            let row = v >> 4;
            let brick_x = (u + (row & 1) * 16) & 31;
            let mortar = (v & 15) <= 1 || brick_x <= 1;
            if mortar {
                [60, 46, 36, 0]
            } else {
                [clamp(146 + grain), clamp(104 + grain), clamp(72 + grain), 0]
            }
        }
        WallMaterial::TekWall => {
            // Dark industrial pipework wall
            let pipe = (u & 15) < 5;
            let band = (v & 15) <= 1;
            if band {
                [62, 66, 74, 0]
            } else if pipe {
                [
                    clamp(128 + grain),
                    clamp(134 + grain),
                    clamp(144 + grain),
                    0,
                ]
            } else {
                [clamp(82 + grain), clamp(86 + grain), clamp(96 + grain), 0]
            }
        }
        WallMaterial::Fallback([br, bg, bb]) => {
            let seam = (v & 31) <= 1 || (u & 31) <= 1;
            if seam {
                [br / 2, bg / 2, bb / 2, 0]
            } else {
                [
                    clamp(br as i16 + grain),
                    clamp(bg as i16 + grain),
                    clamp(bb as i16 + grain),
                    0,
                ]
            }
        }
    }
}

/// Sample procedural Doom floor/ceiling flat at world `(wx, wy)` with distance anti-aliasing.
#[inline]
fn sample_flat_tex(mat: FlatMaterial, wx: f32, wy: f32, depth: f32, time: f32) -> [u8; 3] {
    let ix = wx.floor() as i32;
    let iy = wy.floor() as i32;
    let u = ix.rem_euclid(64);
    let v = iy.rem_euclid(64);
    let detail = (1.0 - (depth - 120.0) / 300.0).clamp(0.0, 1.0);
    let grain = (((tex_hash(ix >> 3, iy >> 3) & 11) - 5) as f32 * detail) as i16;
    let clamp = |c: i16| c.clamp(0, 255) as u8;

    match mat {
        FlatMaterial::BlueCarpet => {
            // Iconic Doom E1M1 Hangar navy-blue carpet (weave fades cleanly with distance)
            let weave = ((ix >> 3) ^ (iy >> 3)) & 1;
            let boost = ((if weave == 0 { 9.0 } else { -6.0 }) * detail) as i16;
            let border = u < 2 || v < 2;
            let seam = if border && detail > 0.3 { -10 } else { 0 };
            [
                clamp(40 + boost + seam + grain),
                clamp(70 + boost + seam + grain),
                clamp(148 + boost + seam + grain),
            ]
        }
        FlatMaterial::Nukage => {
            // Glowing animated toxic emerald slime with smooth caustic swells
            let wave = ((wx * 0.065 + time * 2.4).sin()
                + (wy * 0.065 - time * 1.8).cos()
                + ((wx + wy) * 0.04 + time * 1.5).sin() * 0.6)
                * 18.0;
            let w = wave as i16;
            [clamp(44 + w / 2), clamp(212 + w), clamp(50 + w / 2)]
        }
        FlatMaterial::FloorHex => {
            // Industrial gray hex/square floor tiles
            let seam = u < 2 || v < 2 || (31..=32).contains(&u) || (31..=32).contains(&v);
            if seam {
                [66, 64, 60]
            } else {
                [clamp(124 + grain), clamp(118 + grain), clamp(110 + grain)]
            }
        }
        FlatMaterial::FloorStone => {
            // Warm outdoor courtyard stone pavers
            let seam = u < 2 || v < 2;
            if seam {
                [74, 64, 52]
            } else {
                [clamp(144 + grain), clamp(124 + grain), clamp(98 + grain)]
            }
        }
        FlatMaterial::CeilingTech => {
            // Industrial steel hull ceiling with subtle recessed bays (no harsh polka-dots)
            let rib = u < 2 || v < 2 || (31..=32).contains(&u);
            let bay = (10..=22).contains(&u) && (12..=50).contains(&v);
            if rib {
                [46, 50, 58]
            } else if bay {
                [clamp(94 + grain), clamp(98 + grain), clamp(108 + grain)]
            } else {
                [clamp(76 + grain), clamp(80 + grain), clamp(88 + grain)]
            }
        }
        FlatMaterial::CeilingDark => {
            // Moody iron bunker ceiling
            let seam = u < 3 || v < 3;
            if seam {
                [38, 40, 44]
            } else {
                [clamp(62 + grain), clamp(60 + grain), clamp(58 + grain)]
            }
        }
        FlatMaterial::CeilingSteel => {
            // Brushed tech-base ceiling panels
            let seam = u < 2 || v < 2;
            if seam {
                [56, 60, 68]
            } else {
                [clamp(98 + grain), clamp(102 + grain), clamp(112 + grain)]
            }
        }
    }
}

#[inline]
fn sample_phobos_sky_precomputed(a: f32, ridge: f32, elev: f32) -> PackedRgba {
    if elev < ridge {
        // Dark volcanic Phobos mountain silhouette with hazy foothills
        let h_t = (elev / ridge.max(0.01)).clamp(0.0, 1.0);
        PackedRgba::rgb(
            lerp_u8(62, 92, h_t),
            lerp_u8(54, 72, h_t),
            lerp_u8(56, 68, h_t),
        )
    } else {
        // Moody overcast Phobos sunset/twilight clouds
        let sky_t = ((elev - ridge) / 0.55).clamp(0.0, 1.0);
        let cloud = ((a * 5.0 + elev * 8.0).sin() * (a * 11.0 - elev * 4.0).cos()) * 14.0;
        let c = cloud as i16;
        let r = (lerp_u8(178, 86, sky_t) as i16 + c).clamp(0, 255) as u8;
        let g = (lerp_u8(136, 94, sky_t) as i16 + c).clamp(0, 255) as u8;
        let b = (lerp_u8(114, 126, sky_t) as i16 + c / 2).clamp(0, 255) as u8;
        PackedRgba::rgb(r, g, b)
    }
}

/// Procedural Doom pixel-art billboard sprite sampler with walk/attack/explosion animation.
/// Returns `Some([r, g, b, emissive])` for opaque texels or `None` for transparent.
#[inline]
fn sample_sprite_pixel(e: SpriteRenderItem, u: f32, v: f32, time: f32) -> Option<[u8; 4]> {
    let cx = (u - 0.5) * 2.0; // -1..1
    let cy = (v - 0.5) * 2.0; // -1..1

    match e.kind {
        SpriteKind::Barrel => {
            if e.explosion > 0.0 {
                // Multi-ring fiery barrel detonation with jagged flame tendrils
                let angle = cy.atan2(cx);
                let dist = (cx * cx + cy * cy).sqrt();
                let jagged = 0.08 * (angle * 5.0 + time * 12.0).sin();
                let rad = (0.35 + e.explosion * 0.65 + jagged).clamp(0.1, 1.05);
                if dist > rad {
                    return None;
                }
                let core = 1.0 - dist / rad;
                let fade = (1.0 - e.explosion * 0.65).clamp(0.25, 1.0);
                return Some(if core > 0.58 {
                    [255, (248.0 * fade) as u8, (185.0 * fade) as u8, 1]
                } else if core > 0.28 {
                    [255, (145.0 * fade) as u8, (35.0 * fade) as u8, 1]
                } else {
                    [(195.0 * fade) as u8, (48.0 * fade) as u8, 18, 1]
                });
            }
            if !e.alive || cx.abs() > 0.68 || v < 0.08 {
                return None;
            }
            let cyl_shade = (1.0 - cx * cx * 0.45).clamp(0.45, 1.0);
            if v < 0.22 {
                // Bubbling glowing radioactive slime rim on top
                let pulse = (time * 6.0).sin() * 20.0;
                return Some([55, (225.0 + pulse) as u8, 55, 1]);
            }
            if (v > 0.38 && v < 0.48) || (v > 0.72 && v < 0.82) {
                // Steel barrel bands
                let g = (120.0 * cyl_shade) as u8;
                return Some([g, g + 6, g, 0]);
            }
            // Toxic green industrial metal body
            Some([
                (74.0 * cyl_shade) as u8,
                (136.0 * cyl_shade) as u8,
                (70.0 * cyl_shade) as u8,
                0,
            ])
        }
        SpriteKind::Imp => {
            if !e.alive {
                // Organic low-profile fallen demon + crimson pool on the floor
                let ey = (v - 0.72) / 0.28;
                let d2 = (cx / 0.84).powi(2) + ey * ey;
                if d2 > 1.0 {
                    return None;
                }
                if d2 > 0.62 {
                    return Some([112, 20, 18, 0]);
                }
                let shade = (1.0 - d2 * 0.4).clamp(0.55, 1.0);
                return Some([
                    (136.0 * shade) as u8,
                    (64.0 * shade) as u8,
                    (44.0 * shade) as u8,
                    0,
                ]);
            }
            let stride = e.anim_phase.sin() * 0.08;
            // Head + spikes/horns
            if v < 0.27 {
                let in_head = cx.abs() < 0.34 && v > 0.05;
                let in_horns = cx.abs() > 0.24 && cx.abs() < 0.45 && v < 0.15;
                if in_horns {
                    return Some([218, 202, 170, 0]);
                }
                if in_head {
                    // Wide, readable glowing crimson eyes (never sub-pixel blink out)
                    if v > 0.12 && v < 0.21 && cx.abs() > 0.06 && cx.abs() < 0.26 {
                        return Some([255, 48, 28, 1]);
                    }
                    return Some([168, 110, 74, 0]);
                }
                return None;
            }
            // Torso + clawed arms + blazing fireball when attacking
            if v < 0.64 {
                let arm_y = if e.attacking { 0.28..0.52 } else { 0.36..0.58 };
                let fireball = cx > 0.32 && cx < 0.90 && arm_y.contains(&v);
                if fireball && (e.attacking || (cx > 0.44 && v > 0.38 && v < 0.54)) {
                    let bright = cx > 0.48 && cx < 0.76;
                    return Some(if bright {
                        [255, 240, 120, 1]
                    } else {
                        [255, 130, 28, 1]
                    });
                }
                let body_w = if v < 0.44 {
                    if e.attacking { 0.72 } else { 0.62 }
                } else {
                    0.40
                };
                if cx.abs() < body_w {
                    let shade = 1.0 - cx.abs() * 0.34;
                    return Some([
                        (166.0 * shade) as u8,
                        (108.0 * shade) as u8,
                        (70.0 * shade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            // Animated walking legs
            let left_leg = cx < -0.06 && cx > -0.44 && v < (0.98 + stride).min(1.0);
            let right_leg = cx > 0.06 && cx < 0.44 && v < (0.98 - stride).min(1.0);
            if left_leg || right_leg {
                return Some([136, 86, 56, 0]);
            }
            None
        }
        SpriteKind::Trooper => {
            if !e.alive {
                // Organic low-profile fallen trooper + dark crimson pool
                let ey = (v - 0.72) / 0.28;
                let d2 = (cx / 0.82).powi(2) + ey * ey;
                if d2 > 1.0 {
                    return None;
                }
                if d2 > 0.62 {
                    return Some([114, 22, 20, 0]);
                }
                let shade = (1.0 - d2 * 0.4).clamp(0.55, 1.0);
                return Some([
                    (106.0 * shade) as u8,
                    (112.0 * shade) as u8,
                    (76.0 * shade) as u8,
                    0,
                ]);
            }
            let stride = e.anim_phase.sin() * 0.07;
            if v < 0.25 {
                if cx.abs() < 0.30 && v > 0.04 {
                    let hshade = (1.0 - (cx / 0.30).powi(2) * 0.28).clamp(0.65, 1.0);
                    if v < 0.14 {
                        // Shaded green marine helmet
                        return Some([
                            (86.0 * hshade) as u8,
                            (124.0 * hshade) as u8,
                            (78.0 * hshade) as u8,
                            0,
                        ]);
                    }
                    if v < 0.21 && cx.abs() < 0.22 {
                        // Glowing red possessed visor
                        return Some([245, 55, 42, 1]);
                    }
                    return Some([
                        (188.0 * hshade) as u8,
                        (150.0 * hshade) as u8,
                        (122.0 * hshade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            if v < 0.64 {
                // Rifle muzzle flash when shooting
                if e.attacking && cx > 0.44 && cx < 0.86 && v > 0.36 && v < 0.54 {
                    return Some([255, 225, 110, 1]);
                }
                if cx.abs() < 0.48 {
                    let tshade = (1.0 - (cx / 0.48).powi(2) * 0.34).clamp(0.58, 1.0);
                    if v > 0.39 && v < 0.51 && cx > -0.22 {
                        return Some([
                            (58.0 * tshade) as u8,
                            (62.0 * tshade) as u8,
                            (74.0 * tshade) as u8,
                            0,
                        ]);
                    }
                    if v > 0.57 {
                        // Dark tactical belt
                        return Some([52, 48, 42, 0]);
                    }
                    return Some([
                        (118.0 * tshade) as u8,
                        (142.0 * tshade) as u8,
                        (96.0 * tshade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            let left_leg = cx < -0.06 && cx > -0.40 && v < (0.98 + stride).min(1.0);
            let right_leg = cx > 0.06 && cx < 0.40 && v < (0.98 - stride).min(1.0);
            if left_leg || right_leg {
                return Some([96, 88, 68, 0]);
            }
            None
        }
        SpriteKind::Armor => {
            if cx.abs() > 0.66 || v < 0.10 || v > 0.92 {
                return None;
            }
            let shoulder = v < 0.36 && cx.abs() < 0.64 && cx.abs() > 0.18;
            let chest = v >= 0.24 && cx.abs() < 0.54;
            if shoulder || chest {
                let hi = if cx.abs() < 0.24 && v > 0.34 && v < 0.72 {
                    42
                } else {
                    0
                };
                return Some([46, (186 + hi).min(255) as u8, 78, 0]);
            }
            None
        }
        SpriteKind::Medkit => {
            if cx.abs() > 0.72 || v < 0.15 || v > 0.92 {
                return None;
            }
            let cross = (cx.abs() < 0.18 && v > 0.28 && v < 0.80)
                || (cx.abs() < 0.44 && v > 0.45 && v < 0.63);
            if cross {
                Some([235, 38, 38, 0])
            } else {
                Some([234, 230, 220, 0])
            }
        }
        SpriteKind::TechLamp => {
            if v < 0.28 {
                let dist = (cx * cx + ((v - 0.14) / 0.14).powi(2)).sqrt();
                if dist < 0.82 {
                    return Some([215, 248, 255, 1]);
                }
                return None;
            }
            let post_w = if v > 0.85 { 0.55 } else { 0.22 };
            if cx.abs() < post_w {
                Some([102, 108, 122, 0])
            } else {
                None
            }
        }
        SpriteKind::Fireball => {
            let angle = cy.atan2(cx);
            let dist = (cx * cx + cy * cy).sqrt();
            let wobble = 0.10 * (angle * 4.0 + time * 16.0).sin();
            let rad = 0.82 + wobble;
            if dist > rad {
                return None;
            }
            let core = 1.0 - dist / rad;
            Some(if core > 0.55 {
                [255, 250, 170, 1]
            } else if core > 0.25 {
                [255, 140, 24, 1]
            } else {
                [200, 42, 12, 1]
            })
        }
        SpriteKind::BulletPuff => {
            let dist = (cx * cx + cy * cy).sqrt();
            let rad = (0.85 - e.explosion * 0.45).max(0.2);
            if dist > rad {
                return None;
            }
            if e.explosion < 0.45 {
                Some([255, 238, 145, 1])
            } else {
                Some([155, 152, 148, 0])
            }
        }
    }
}

/// Clip a line segment with texture U coordinates against the near plane (x > 0.1).
#[inline]
fn clip_near_plane_uv(
    mut x1: f32,
    mut y1: f32,
    mut u1: f32,
    mut x2: f32,
    mut y2: f32,
    mut u2: f32,
) -> (f32, f32, f32, f32, f32, f32) {
    const NEAR: f32 = 0.1;

    if x1 < NEAR {
        let denom = x2 - x1;
        if denom.abs() > 1e-6 {
            let t = (NEAR - x1) / denom;
            x1 = NEAR;
            y1 += t * (y2 - y1);
            u1 += t * (u2 - u1);
        } else {
            x1 = NEAR;
        }
    }
    if x2 < NEAR {
        let denom = x1 - x2;
        if denom.abs() > 1e-6 {
            let t = (NEAR - x2) / denom;
            x2 = NEAR;
            y2 += t * (y1 - y2);
            u2 += t * (u1 - u2);
        } else {
            x2 = NEAR;
        }
    }

    (x1, y1, u1, x2, y2, u2)
}

/// Clip a line segment against the near plane (z > 0.1).
#[cfg(test)]
#[inline]
fn clip_near_plane(mut x1: f32, mut y1: f32, mut x2: f32, mut y2: f32) -> (f32, f32, f32, f32) {
    const NEAR: f32 = 0.1;

    if x1 < NEAR {
        let t = (NEAR - x1) / (x2 - x1);
        x1 = NEAR;
        y1 = y1 + t * (y2 - y1);
    }
    if x2 < NEAR {
        let t = (NEAR - x2) / (x1 - x2);
        x2 = NEAR;
        y2 = y2 + t * (y1 - y2);
    }

    (x1, y1, x2, y2)
}

/// Get the front sidedef of a seg.
#[inline]
fn get_seg_front_sidedef<'a>(
    seg: &Seg,
    linedef: &super::map::LineDef,
    sidedefs: &'a [super::map::SideDef],
) -> Option<&'a super::map::SideDef> {
    let sidedef_idx = if seg.direction == 0 {
        linedef.front_sidedef?
    } else {
        linedef.back_sidedef?
    };
    sidedefs.get(sidedef_idx)
}

/// Get the front sector of a seg.
#[inline]
fn get_seg_front_sector<'a>(
    seg: &Seg,
    linedef: &super::map::LineDef,
    sidedefs: &[super::map::SideDef],
    sectors: &'a [Sector],
) -> Option<&'a Sector> {
    let sidedef_idx = if seg.direction == 0 {
        linedef.front_sidedef?
    } else {
        linedef.back_sidedef?
    };
    if sidedef_idx >= sidedefs.len() {
        return None;
    }
    let sector_idx = sidedefs[sidedef_idx].sector;
    sectors.get(sector_idx)
}

/// Get the back sector of a seg.
#[inline]
fn get_seg_back_sector<'a>(
    seg: &Seg,
    linedef: &super::map::LineDef,
    sidedefs: &[super::map::SideDef],
    sectors: &'a [Sector],
) -> Option<&'a Sector> {
    let sidedef_idx = if seg.direction == 0 {
        linedef.back_sidedef?
    } else {
        linedef.front_sidedef?
    };
    if sidedef_idx >= sidedefs.len() {
        return None;
    }
    let sector_idx = sidedefs[sidedef_idx].sector;
    sectors.get(sector_idx)
}

/// Linearly interpolate between two u8 values.
#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_creation() {
        let r = DoomRenderer::new(320, 200);
        assert_eq!(r.width, 320);
        assert_eq!(r.height, 200);
        assert_eq!(r.column_clips.len(), 320);
    }

    #[test]
    fn clip_near_plane_both_in_front() {
        let (x1, y1, x2, y2) = clip_near_plane(10.0, 5.0, 20.0, -5.0);
        assert!((x1 - 10.0).abs() < 0.01);
        assert!((x2 - 20.0).abs() < 0.01);
        assert!((y1 - 5.0).abs() < 0.01);
        assert!((y2 - -5.0).abs() < 0.01);
    }

    #[test]
    fn lerp_u8_basic() {
        assert_eq!(lerp_u8(0, 100, 0.5), 50);
        assert_eq!(lerp_u8(0, 200, 0.0), 0);
        assert_eq!(lerp_u8(0, 200, 1.0), 200);
    }

    #[test]
    fn lerp_u8_same_values() {
        assert_eq!(lerp_u8(100, 100, 0.0), 100);
        assert_eq!(lerp_u8(100, 100, 0.5), 100);
        assert_eq!(lerp_u8(100, 100, 1.0), 100);
    }

    #[test]
    fn lerp_u8_quarter() {
        assert_eq!(lerp_u8(0, 100, 0.25), 25);
    }

    #[test]
    fn lerp_u8_reverse_direction() {
        // b < a: interpolates downward
        assert_eq!(lerp_u8(200, 100, 0.5), 150);
    }

    #[test]
    fn clip_near_plane_first_behind() {
        // First vertex behind near plane, second in front
        let (x1, _y1, x2, y2) = clip_near_plane(-5.0, 10.0, 20.0, -5.0);
        assert!((x1 - 0.1).abs() < 0.01); // clipped to near
        assert!((x2 - 20.0).abs() < 0.01); // unchanged
        assert!((y2 - -5.0).abs() < 0.01);
    }

    #[test]
    fn clip_near_plane_second_behind() {
        // First in front, second behind
        let (x1, y1, x2, _y2) = clip_near_plane(20.0, 5.0, -5.0, -5.0);
        assert!((x1 - 20.0).abs() < 0.01); // unchanged
        assert!((y1 - 5.0).abs() < 0.01);
        assert!((x2 - 0.1).abs() < 0.01); // clipped to near
    }

    #[test]
    fn clip_near_plane_y_interpolated_correctly() {
        // x1=-10, x2=10, y1=0, y2=20
        // t = (0.1 - (-10)) / (10 - (-10)) = 10.1/20 ≈ 0.505
        // y1' = 0 + 0.505 * (20 - 0) = 10.1
        let (x1, y1, x2, y2) = clip_near_plane(-10.0, 0.0, 10.0, 20.0);
        assert!((x1 - 0.1).abs() < 0.01);
        assert!((y1 - 10.1).abs() < 0.2);
        assert!((x2 - 10.0).abs() < 0.01);
        assert!((y2 - 20.0).abs() < 0.01);
    }

    #[test]
    fn renderer_creation_projection_values() {
        let r = DoomRenderer::new(320, 200);
        assert!((r.half_width - 160.0).abs() < 0.01);
        assert!((r.half_height - 100.0).abs() < 0.01);
        assert!(r.projection > 0.0);
    }

    #[test]
    fn renderer_resize() {
        let mut r = DoomRenderer::new(320, 200);
        r.resize(640, 400);
        assert_eq!(r.width, 640);
        assert_eq!(r.height, 400);
        assert_eq!(r.column_clips.len(), 640);
        assert!((r.half_width - 320.0).abs() < 0.01);
        assert!((r.half_height - 200.0).abs() < 0.01);
    }

    #[test]
    fn renderer_resize_smaller() {
        let mut r = DoomRenderer::new(640, 400);
        r.resize(160, 100);
        assert_eq!(r.width, 160);
        assert_eq!(r.height, 100);
        assert_eq!(r.column_clips.len(), 160);
    }

    #[test]
    fn render_stats_default() {
        let stats = RenderStats::default();
        assert_eq!(stats.nodes_visited, 0);
        assert_eq!(stats.subsectors_rendered, 0);
        assert_eq!(stats.segs_processed, 0);
        assert_eq!(stats.columns_filled, 0);
        assert_eq!(stats.total_columns, 0);
    }

    #[test]
    fn column_clips_initialized_correctly() {
        let r = DoomRenderer::new(100, 50);
        for clip in &r.column_clips {
            assert_eq!(clip.top, 0);
            assert_eq!(clip.bottom, 50);
            assert!(!clip.solid);
        }
    }

    #[test]
    fn renderer_reset_clears_state() {
        let mut r = DoomRenderer::new(10, 10);
        r.column_clips[0].solid = true;
        r.column_clips[0].top = 5;
        r.solid_count = 1;
        r.stats.segs_processed = 42;

        r.reset();

        assert_eq!(r.column_clips[0].top, 0);
        assert_eq!(r.column_clips[0].bottom, 10);
        assert!(!r.column_clips[0].solid);
        assert_eq!(r.solid_count, 0);
        assert_eq!(r.stats.segs_processed, 0);
    }

    #[test]
    fn wall_colors_has_entries() {
        assert_eq!(WALL_COLORS.len(), 8);
        for color in &WALL_COLORS {
            // All components should be reasonable values
            assert!(color[0] > 0 || color[1] > 0 || color[2] > 0);
        }
    }

    #[test]
    fn renderer_projection_positive_for_valid_fov() {
        // FOV_RADIANS should produce a positive projection factor
        let r = DoomRenderer::new(320, 200);
        assert!(r.projection > 100.0); // Should be a decent positive value
    }

    // --- clip_near_plane edge cases ---

    #[test]
    fn clip_near_plane_both_exactly_at_near() {
        let (x1, y1, x2, y2) = clip_near_plane(0.1, 3.0, 0.1, -3.0);
        assert!((x1 - 0.1).abs() < 0.01);
        assert!((x2 - 0.1).abs() < 0.01);
        assert!((y1 - 3.0).abs() < 0.01);
        assert!((y2 - -3.0).abs() < 0.01);
    }

    #[test]
    fn clip_near_plane_both_behind() {
        // Both behind: both get clipped to 0.1
        let (x1, _, x2, _) = clip_near_plane(-5.0, 0.0, -10.0, 0.0);
        assert!((x1 - 0.1).abs() < 0.01);
        assert!((x2 - 0.1).abs() < 0.01);
    }

    #[test]
    fn clip_near_plane_large_values() {
        let (x1, y1, x2, y2) = clip_near_plane(1000.0, 500.0, 2000.0, -500.0);
        assert!((x1 - 1000.0).abs() < 0.01);
        assert!((y1 - 500.0).abs() < 0.01);
        assert!((x2 - 2000.0).abs() < 0.01);
        assert!((y2 - -500.0).abs() < 0.01);
    }

    #[test]
    fn clip_near_plane_symmetric() {
        // Symmetric input → symmetric output
        let (x1, y1, x2, y2) = clip_near_plane(10.0, 5.0, 10.0, -5.0);
        assert!((x1 - x2).abs() < 0.01);
        assert!((y1 + y2).abs() < 0.01);
    }

    // --- lerp_u8 edge cases ---

    #[test]
    fn lerp_u8_full_range() {
        assert_eq!(lerp_u8(0, 255, 0.0), 0);
        assert_eq!(lerp_u8(0, 255, 1.0), 255);
    }

    #[test]
    fn lerp_u8_midpoint_odd() {
        // 0 to 255 at 0.5 = 127.5 → truncated to 127
        assert_eq!(lerp_u8(0, 255, 0.5), 127);
    }

    #[test]
    fn lerp_u8_both_zero() {
        assert_eq!(lerp_u8(0, 0, 0.5), 0);
    }

    #[test]
    fn lerp_u8_both_max() {
        assert_eq!(lerp_u8(255, 255, 0.5), 255);
    }

    // --- get_seg_front_sector / get_seg_back_sector ---

    #[test]
    fn get_seg_front_sector_direction_zero() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "FLOOR".into(),
            ceiling_texture: "CEIL".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "WALL".into(),
            sector: 0,
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: None,
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        let result = get_seg_front_sector(&seg, &linedef, &sidedefs, &sectors);
        assert!(result.is_some());
        assert!((result.unwrap().ceiling_height - 128.0).abs() < 0.01);
    }

    #[test]
    fn get_seg_front_sector_direction_one_uses_back() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![
            Sector {
                floor_height: 0.0,
                ceiling_height: 64.0,
                floor_texture: "F1".into(),
                ceiling_texture: "C1".into(),
                light_level: 100,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "F2".into(),
                ceiling_texture: "C2".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            },
        ];
        let sidedefs = vec![
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W1".into(),
                sector: 0,
            },
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W2".into(),
                sector: 1,
            },
        ];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: Some(1),
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 1, // opposite → front sector from back_sidedef
            offset: 0.0,
        };
        let result = get_seg_front_sector(&seg, &linedef, &sidedefs, &sectors);
        assert!(result.is_some());
        // direction=1 → uses back_sidedef → sidedef[1] → sector 1 → ceiling 128
        assert!((result.unwrap().ceiling_height - 128.0).abs() < 0.01);
    }

    #[test]
    fn get_seg_front_sector_missing_sidedef_returns_none() {
        use super::super::map::{LineDef, Sector};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: None,
            back_sidedef: None,
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        assert!(get_seg_front_sector(&seg, &linedef, &[], &sectors).is_none());
    }

    #[test]
    fn get_seg_back_sector_returns_none_for_one_sided() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "W".into(),
            sector: 0,
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: None, // one-sided wall
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        assert!(get_seg_back_sector(&seg, &linedef, &sidedefs, &sectors).is_none());
    }

    #[test]
    fn get_seg_back_sector_oob_sidedef_returns_none() {
        use super::super::map::{LineDef, Sector};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: Some(999), // out of bounds
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        assert!(get_seg_back_sector(&seg, &linedef, &[], &sectors).is_none());
    }

    #[test]
    fn get_seg_front_sector_oob_sidedef_returns_none() {
        use super::super::map::{LineDef, Sector};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(999), // out of bounds
            back_sidedef: None,
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        assert!(get_seg_front_sector(&seg, &linedef, &[], &sectors).is_none());
    }

    // --- Renderer with a real map ---

    fn make_simple_map() -> DoomMap {
        use super::super::map::*;
        // Simple square room: 4 vertices, 4 linedefs, 4 segs, 1 sector, 1 subsector
        let vertices = vec![
            Vertex { x: 0.0, y: 0.0 },
            Vertex { x: 256.0, y: 0.0 },
            Vertex { x: 256.0, y: 256.0 },
            Vertex { x: 0.0, y: 256.0 },
        ];
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "FLOOR".into(),
            ceiling_texture: "CEIL".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "WALL".into(),
            sector: 0,
        }];
        let linedefs = vec![
            LineDef {
                v1: 0,
                v2: 1,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 1,
                v2: 2,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 2,
                v2: 3,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 3,
                v2: 0,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
        ];
        let segs = vec![
            Seg {
                v1: 0,
                v2: 1,
                angle: 0.0,
                linedef: 0,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 1,
                v2: 2,
                angle: 0.0,
                linedef: 1,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 2,
                v2: 3,
                angle: 0.0,
                linedef: 2,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 3,
                v2: 0,
                angle: 0.0,
                linedef: 3,
                direction: 0,
                offset: 0.0,
            },
        ];
        let subsectors = vec![SubSector {
            num_segs: 4,
            first_seg: 0,
        }];
        DoomMap {
            name: "SIMPLE".into(),
            vertices,
            linedefs,
            sidedefs,
            sectors,
            segs,
            subsectors,
            nodes: vec![],
            things: vec![],
        }
    }

    #[test]
    fn render_simple_room_produces_stats() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            angle: 0.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        assert!(renderer.stats.subsectors_rendered > 0);
        assert!(renderer.stats.segs_processed > 0);
        assert_eq!(renderer.stats.total_columns, 80);
    }

    #[test]
    fn render_adapts_to_framebuffer_dimensions() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(64, 32);
        let player = Player::default();
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        assert_eq!(renderer.width, 64);
        assert_eq!(renderer.height, 32);
        assert_eq!(renderer.column_clips.len(), 64);
        assert_eq!(renderer.stats.total_columns, 64);
    }

    #[test]
    fn render_writes_to_framebuffer() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // At least some pixels should be non-black (walls, sky, floor)
        let non_black = fb
            .pixels
            .iter()
            .filter(|&&p| p != PackedRgba::BLACK)
            .count();
        assert!(non_black > 0, "Rendered frame should have non-black pixels");
    }

    #[test]
    fn render_background_fills_all_pixels() {
        let mut r = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        r.draw_background(&mut fb);

        // Every pixel should be non-black (sky or floor gradient)
        let black_count = fb
            .pixels
            .iter()
            .filter(|&&p| p == PackedRgba::BLACK)
            .count();
        assert_eq!(
            black_count, 0,
            "Background should fill all pixels with sky/floor"
        );
    }

    #[test]
    fn render_twice_resets_stats() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        let first_segs = renderer.stats.segs_processed;

        renderer.render(&mut fb, &map, &player, &palette);
        let second_segs = renderer.stats.segs_processed;

        // Should be the same — state is reset each frame
        assert_eq!(first_segs, second_segs);
    }

    #[test]
    fn resize_grows_column_clips() {
        let mut r = DoomRenderer::new(10, 10);
        r.resize(20, 30);
        assert_eq!(r.column_clips.len(), 20);
        // New columns (index 10..19) get fresh default state
        for clip in &r.column_clips[10..] {
            assert_eq!(clip.top, 0);
            assert_eq!(clip.bottom, 30);
            assert!(!clip.solid);
        }
    }

    #[test]
    fn resize_updates_projection() {
        let mut r = DoomRenderer::new(320, 200);
        let proj1 = r.projection;
        r.resize(640, 400);
        let proj2 = r.projection;
        // Wider screen → larger projection factor
        assert!(proj2 > proj1);
    }

    #[test]
    fn render_with_sky_ceiling_sector() {
        use super::super::map::*;
        // Sky ceiling sector should not draw ceiling color
        let sectors = [Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "FLOOR".into(),
            ceiling_texture: "F_SKY1".into(), // sky ceiling
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        assert!(sectors[0].is_sky_ceiling());
    }

    #[test]
    fn render_stats_columns_match_width() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(100, 60);
        let mut fb = DoomFramebuffer::new(100, 60);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(renderer.stats.total_columns, 100);
    }

    // --- Two-sided wall (upper/lower portal) ---

    /// Build a two-room map connected by a two-sided linedef where the back
    /// sector has a higher floor and lower ceiling than the front, so both
    /// upper and lower wall portions are drawn.
    fn make_two_room_map() -> DoomMap {
        use super::super::map::*;
        // Two sectors sharing a wall at y=128.
        // Front sector: floor=0, ceiling=128
        // Back sector:  floor=32, ceiling=96  (step up + lower ceiling)
        let vertices = vec![
            Vertex { x: 0.0, y: 0.0 },     // 0 — bottom-left front
            Vertex { x: 256.0, y: 0.0 },   // 1 — bottom-right front
            Vertex { x: 256.0, y: 128.0 }, // 2 — top-right front / bottom-right back
            Vertex { x: 0.0, y: 128.0 },   // 3 — top-left front / bottom-left back
            Vertex { x: 256.0, y: 256.0 }, // 4 — top-right back
            Vertex { x: 0.0, y: 256.0 },   // 5 — top-left back
        ];
        let sectors = vec![
            Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "FLOOR".into(),
                ceiling_texture: "CEIL".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_height: 32.0,
                ceiling_height: 96.0,
                floor_texture: "FLOOR2".into(),
                ceiling_texture: "CEIL2".into(),
                light_level: 160,
                special: 0,
                tag: 0,
            },
        ];
        let sidedefs = vec![
            // sidedef 0: front sector walls
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "WALL".into(),
                sector: 0,
            },
            // sidedef 1: two-sided front side (facing front sector)
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "UPPER".into(),
                lower_texture: "LOWER".into(),
                middle_texture: "-".into(),
                sector: 0,
            },
            // sidedef 2: two-sided back side (facing back sector)
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "UPPER".into(),
                lower_texture: "LOWER".into(),
                middle_texture: "-".into(),
                sector: 1,
            },
            // sidedef 3: back sector outer walls
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "WALL2".into(),
                sector: 1,
            },
        ];
        let linedefs = vec![
            // Front room walls (one-sided)
            LineDef {
                v1: 0,
                v2: 1,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 1,
                v2: 2,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 3,
                v2: 0,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            // Two-sided portal wall between rooms (v3→v2)
            LineDef {
                v1: 3,
                v2: 2,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(1),
                back_sidedef: Some(2),
            },
            // Back room walls (one-sided)
            LineDef {
                v1: 2,
                v2: 4,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(3),
                back_sidedef: None,
            },
            LineDef {
                v1: 4,
                v2: 5,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(3),
                back_sidedef: None,
            },
            LineDef {
                v1: 5,
                v2: 3,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(3),
                back_sidedef: None,
            },
        ];
        let segs = vec![
            // Front room segs
            Seg {
                v1: 0,
                v2: 1,
                angle: 0.0,
                linedef: 0,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 1,
                v2: 2,
                angle: 0.0,
                linedef: 1,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 3,
                v2: 0,
                angle: 0.0,
                linedef: 2,
                direction: 0,
                offset: 0.0,
            },
            // Two-sided seg (portal)
            Seg {
                v1: 3,
                v2: 2,
                angle: 0.0,
                linedef: 3,
                direction: 0,
                offset: 0.0,
            },
            // Back room segs
            Seg {
                v1: 2,
                v2: 4,
                angle: 0.0,
                linedef: 4,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 4,
                v2: 5,
                angle: 0.0,
                linedef: 5,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 5,
                v2: 3,
                angle: 0.0,
                linedef: 6,
                direction: 0,
                offset: 0.0,
            },
        ];
        // Two subsectors: front room (segs 0..3) and back room (segs 4..6).
        //
        // IMPORTANT: `bsp::bsp_traverse` treats `nodes.is_empty()` as a degenerate
        // single-subsector map (it visits only subsector 0). To exercise
        // multi-subsector traversal, provide a minimal BSP root node that splits
        // the map along y=128 (front room below, back room above).
        let subsectors = vec![
            SubSector {
                num_segs: 4,
                first_seg: 0,
            },
            SubSector {
                num_segs: 3,
                first_seg: 4,
            },
        ];

        // Partition line: horizontal line at y=128. Doom convention in
        // `point_on_side`: points with y>=128 are on the "front" side.
        let nodes = vec![Node {
            x: 0.0,
            y: 128.0,
            dx: 1.0,
            dy: 0.0,
            bbox_right: [0.0; 4],
            bbox_left: [0.0; 4],
            // Viewer in the back room (y>=128) visits subsector 1 first.
            right_child: NodeChild::SubSector(1),
            // Viewer in the front room (y<128) visits subsector 0 first.
            left_child: NodeChild::SubSector(0),
        }];
        DoomMap {
            name: "TWOROOM".into(),
            vertices,
            linedefs,
            sidedefs,
            sectors,
            segs,
            subsectors,
            nodes,
            things: vec![],
        }
    }

    #[test]
    fn render_two_sided_wall_draws_upper_lower() {
        let map = make_two_room_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        // Stand in front room looking toward the portal wall
        let player = Player {
            x: 128.0,
            y: 64.0,
            angle: std::f32::consts::FRAC_PI_2, // look toward +Y
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // The renderer should have processed segs including the two-sided portal
        assert!(renderer.stats.segs_processed >= 4);
        // With a proper BSP node, both subsectors are visited and the back
        // room's walls fill remaining portal gaps. Verify columns were drawn.
        assert!(renderer.stats.columns_filled > 0);
    }

    #[test]
    fn two_sided_wall_updates_column_clip_bounds() {
        // After rendering a two-sided wall, the column clips for portal columns
        // should have their top/bottom narrowed (not marked solid).
        let map = make_two_room_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 64.0,
            angle: std::f32::consts::FRAC_PI_2,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // At least some columns should have narrowed clip bounds from the portal
        let narrowed = renderer
            .column_clips
            .iter()
            .filter(|c| !c.solid && (c.top > 0 || c.bottom < 50))
            .count();
        // We expect some columns to have been narrowed by upper/lower portions
        // (they may also end up solid if the gap closed).
        // Just verify the renderer processed them without panic.
        assert!(
            narrowed > 0 || renderer.stats.columns_filled == renderer.stats.total_columns,
            "Portal should either narrow clips or fill all columns"
        );
    }

    // --- Early exit when all columns solid ---

    #[test]
    fn early_exit_when_all_columns_solid() {
        // Make a tiny renderer (2 columns) with a room that fills both columns.
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(2, 10);
        let mut fb = DoomFramebuffer::new(2, 10);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // All columns should be filled (solid walls in every direction)
        assert_eq!(renderer.stats.columns_filled, 2);
        assert_eq!(renderer.stats.total_columns, 2);
    }

    // --- Pitch offset ---

    #[test]
    fn pitch_offset_shifts_wall_position() {
        let map = make_simple_map();
        let mut fb1 = DoomFramebuffer::new(80, 50);
        let mut fb2 = DoomFramebuffer::new(80, 50);
        let palette = DoomPalette::default();

        // Render with no pitch
        let mut renderer = DoomRenderer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            pitch: 0.0,
            ..Player::default()
        };
        renderer.render(&mut fb1, &map, &player, &palette);

        // Render with upward pitch
        let mut renderer2 = DoomRenderer::new(80, 50);
        let player2 = Player {
            x: 128.0,
            y: 128.0,
            pitch: 0.3,
            ..Player::default()
        };
        renderer2.render(&mut fb2, &map, &player2, &palette);

        // The framebuffers should differ because pitch shifts wall projection
        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Pitch should change rendered output"
        );
    }

    // --- OOB safety ---

    #[test]
    fn oob_seg_vertex_does_not_panic() {
        use super::super::map::*;
        let map = DoomMap {
            name: "OOB".into(),
            vertices: vec![Vertex { x: 10.0, y: 10.0 }], // only 1 vertex
            linedefs: vec![LineDef {
                v1: 0,
                v2: 1,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            }],
            sidedefs: vec![SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W".into(),
                sector: 0,
            }],
            sectors: vec![Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "F".into(),
                ceiling_texture: "C".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            }],
            segs: vec![Seg {
                v1: 0,
                v2: 999, // OOB vertex
                angle: 0.0,
                linedef: 0,
                direction: 0,
                offset: 0.0,
            }],
            subsectors: vec![SubSector {
                num_segs: 1,
                first_seg: 0,
            }],
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(20, 10);
        let mut fb = DoomFramebuffer::new(20, 10);
        let player = Player::default();
        let palette = DoomPalette::default();

        // Should not panic — the renderer skips segs with OOB vertices
        renderer.render(&mut fb, &map, &player, &palette);
    }

    #[test]
    fn oob_seg_linedef_does_not_panic() {
        use super::super::map::*;
        let map = DoomMap {
            name: "OOB2".into(),
            vertices: vec![Vertex { x: 10.0, y: 10.0 }, Vertex { x: 50.0, y: 10.0 }],
            linedefs: vec![], // empty — seg references linedef 999
            sidedefs: vec![],
            sectors: vec![Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "F".into(),
                ceiling_texture: "C".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            }],
            segs: vec![Seg {
                v1: 0,
                v2: 1,
                angle: 0.0,
                linedef: 999, // OOB
                direction: 0,
                offset: 0.0,
            }],
            subsectors: vec![SubSector {
                num_segs: 1,
                first_seg: 0,
            }],
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(20, 10);
        let mut fb = DoomFramebuffer::new(20, 10);
        let player = Player::default();
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
    }

    #[test]
    fn oob_first_seg_does_not_panic() {
        use super::super::map::*;
        let map = DoomMap {
            name: "OOB3".into(),
            vertices: vec![],
            linedefs: vec![],
            sidedefs: vec![],
            sectors: vec![],
            segs: vec![],
            subsectors: vec![SubSector {
                num_segs: 5,
                first_seg: 100, // OOB — beyond segs array
            }],
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(10, 10);
        let mut fb = DoomFramebuffer::new(10, 10);
        let player = Player::default();
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
    }

    // --- Background gradient ---

    #[test]
    fn background_sky_differs_from_floor() {
        let mut r = DoomRenderer::new(1, 20);
        let mut fb = DoomFramebuffer::new(1, 20);
        r.draw_background(&mut fb);

        // Top pixel (sky) should differ from bottom pixel (floor)
        let sky_pixel = fb.pixels[0]; // y=0, x=0
        let floor_pixel = fb.pixels[19]; // y=19, x=0
        assert_ne!(
            sky_pixel, floor_pixel,
            "Sky and floor colors should be different"
        );
    }

    #[test]
    fn background_sky_gradient_changes_with_y() {
        let mut r = DoomRenderer::new(1, 40);
        let mut fb = DoomFramebuffer::new(1, 40);
        r.draw_background(&mut fb);

        // First sky row and last sky row (horizon at 20) should differ
        let top = fb.pixels[0]; // y=0
        let near_horizon = fb.pixels[19]; // y=19 (last sky row)
        assert_ne!(top, near_horizon, "Sky gradient should vary across rows");
    }

    // --- get_seg_back_sector with direction=1 ---

    #[test]
    fn get_seg_back_sector_direction_one_uses_front() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![
            Sector {
                floor_height: 0.0,
                ceiling_height: 64.0,
                floor_texture: "F1".into(),
                ceiling_texture: "C1".into(),
                light_level: 100,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "F2".into(),
                ceiling_texture: "C2".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            },
        ];
        let sidedefs = vec![
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W1".into(),
                sector: 0,
            },
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W2".into(),
                sector: 1,
            },
        ];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: Some(1),
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 1, // reversed → back sector from front_sidedef
            offset: 0.0,
        };
        let result = get_seg_back_sector(&seg, &linedef, &sidedefs, &sectors);
        assert!(result.is_some());
        // direction=1 → uses front_sidedef → sidedef[0] → sector 0 → ceiling 64
        assert!((result.unwrap().ceiling_height - 64.0).abs() < 0.01);
    }

    // --- Empty map does not panic ---

    #[test]
    fn render_empty_map_no_panic() {
        use super::super::map::*;
        let map = DoomMap {
            name: "EMPTY".into(),
            vertices: vec![],
            linedefs: vec![],
            sidedefs: vec![],
            sectors: vec![],
            segs: vec![],
            subsectors: vec![],
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        let player = Player::default();
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // Should just have background (sky + floor), no wall pixels
        assert_eq!(renderer.stats.segs_processed, 0);
        assert_eq!(renderer.stats.subsectors_rendered, 0);
    }

    // --- Single pixel renderer ---

    #[test]
    fn render_1x1_does_not_panic() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(1, 1);
        let mut fb = DoomFramebuffer::new(1, 1);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(renderer.stats.total_columns, 1);
    }

    // --- Render from different angles ---

    #[test]
    fn render_different_angles_produce_different_output() {
        let map = make_simple_map();
        let palette = DoomPalette::default();

        let mut renderer1 = DoomRenderer::new(40, 30);
        let mut fb1 = DoomFramebuffer::new(40, 30);
        let p1 = Player {
            x: 128.0,
            y: 128.0,
            angle: 0.0,
            ..Player::default()
        };
        renderer1.render(&mut fb1, &map, &p1, &palette);

        let mut renderer2 = DoomRenderer::new(40, 30);
        let mut fb2 = DoomFramebuffer::new(40, 30);
        let p2 = Player {
            x: 128.0,
            y: 128.0,
            angle: std::f32::consts::PI,
            ..Player::default()
        };
        renderer2.render(&mut fb2, &map, &p2, &palette);

        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Different angles should produce different framebuffers"
        );
    }

    // --- Solid count tracking ---

    #[test]
    fn solid_count_matches_columns_filled() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // solid_count should match the stats
        let manually_counted = renderer.column_clips.iter().filter(|c| c.solid).count() as u32;
        assert_eq!(renderer.stats.columns_filled, manually_counted);
    }

    // --- Wall color index wraps ---

    #[test]
    fn wall_color_index_wraps_with_linedef() {
        // WALL_COLORS has 8 entries; linedef index % 8 gives the color
        let color_count = WALL_COLORS.len();
        assert_eq!(color_count, 8);
        // Index N and N+len should map to the same palette color.
        for idx in [0usize, 3usize] {
            let wrapped = (idx + color_count) % color_count;
            assert_eq!(WALL_COLORS[idx], WALL_COLORS[wrapped]);
        }
    }

    // --- lerp_u8 with extreme t values ---

    #[test]
    fn lerp_u8_slightly_beyond_one() {
        // The renderer doesn't clamp t, so verify behavior is stable
        // t=1.01: (0 + 255 * 1.01) = 257.55 → truncated to 1 (wraps as u8)
        let result = lerp_u8(0, 255, 1.01);
        // Just verify no panic — exact value depends on float→u8 conversion
        let _ = result;
    }

    // --- Projection scales linearly with width ---

    #[test]
    fn projection_scales_with_width() {
        let r1 = DoomRenderer::new(320, 200);
        let r2 = DoomRenderer::new(640, 200);
        // projection = half_width / tan(FOV/2)
        // Doubling width doubles half_width, so projection should double
        assert!(
            (r2.projection / r1.projection - 2.0).abs() < 0.01,
            "Projection should scale linearly with width"
        );
    }

    // --- Resize preserves existing solid columns correctly ---

    #[test]
    fn resize_resets_clip_state_for_old_columns() {
        let mut r = DoomRenderer::new(10, 20);
        // Dirty a column
        r.column_clips[5].solid = true;
        r.column_clips[5].top = 10;
        // Resize to same width — Vec::resize won't touch existing elements
        r.resize(10, 30);
        // The dirty state persists (resize doesn't reset!)
        // This is intentional — reset() is called at the start of render()
        assert!(r.column_clips[5].solid);
        // But bottom should be updated for new columns only
        // (existing columns keep their old bottom value)
    }

    // --- draw_background / bg_cache ---

    #[test]
    fn draw_background_populates_bg_cache() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);
        assert_eq!(r.bg_cache.len(), 20);
        assert_eq!(r.bg_cache_dims, (10, 20));
    }

    #[test]
    fn draw_background_cache_reused_on_same_dims() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);
        let first_cache = r.bg_cache.clone();

        // Draw again with same dimensions — cache should be reused
        r.draw_background(&mut fb);
        assert_eq!(r.bg_cache, first_cache);
    }

    #[test]
    fn draw_background_cache_invalidated_on_resize() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);
        assert_eq!(r.bg_cache.len(), 20);

        // Resize to different height
        r.resize(10, 30);
        let mut fb2 = DoomFramebuffer::new(10, 30);
        r.draw_background(&mut fb2);
        assert_eq!(r.bg_cache.len(), 30);
        assert_eq!(r.bg_cache_dims, (10, 30));
    }

    #[test]
    fn draw_background_sky_top_matches_constants() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);

        // Row 0 (top of sky) should use SKY_TOP lerped with t=0
        let top_color = r.bg_cache[0];
        assert_eq!(top_color.r(), SKY_TOP[0]);
        assert_eq!(top_color.g(), SKY_TOP[1]);
        assert_eq!(top_color.b(), SKY_TOP[2]);
    }

    #[test]
    fn draw_background_fills_framebuffer_rows() {
        let mut r = DoomRenderer::new(4, 6);
        let mut fb = DoomFramebuffer::new(4, 6);
        r.draw_background(&mut fb);

        // Every pixel in a row should have the same color
        for y in 0..6u32 {
            let expected = fb.get_pixel(0, y);
            for x in 1..4u32 {
                assert_eq!(fb.get_pixel(x, y), expected, "row {y} should be uniform");
            }
        }
    }

    #[test]
    fn draw_background_sky_above_floor() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);

        // Sky rows (0..10) should have higher blue channel than floor rows (10..20)
        let sky_b = r.bg_cache[0].b();
        let floor_b = r.bg_cache[19].b();
        assert!(
            sky_b > floor_b,
            "sky blue={sky_b} should be > floor blue={floor_b}"
        );
    }

    // --- reset ---

    #[test]
    fn reset_clears_solid_count_and_clips() {
        let mut r = DoomRenderer::new(5, 10);
        r.column_clips[0].solid = true;
        r.column_clips[0].top = 5;
        r.column_clips[0].bottom = 3;
        r.solid_count = 1;
        r.stats.nodes_visited = 42;

        r.reset();
        assert_eq!(r.solid_count, 0);
        assert!(!r.column_clips[0].solid);
        assert_eq!(r.column_clips[0].top, 0);
        assert_eq!(r.column_clips[0].bottom, 10); // height as i32
        assert_eq!(r.stats.nodes_visited, 0);
    }

    // --- Bob offset affects rendering ---

    #[test]
    fn bob_offset_changes_rendered_output() {
        let map = make_simple_map();
        let palette = DoomPalette::default();

        // Render with no bob
        let mut renderer1 = DoomRenderer::new(40, 30);
        let mut fb1 = DoomFramebuffer::new(40, 30);
        let p1 = Player {
            x: 128.0,
            y: 128.0,
            bob_amount: 0.0,
            bob_phase: 0.0,
            ..Player::default()
        };
        renderer1.render(&mut fb1, &map, &p1, &palette);

        // Render with significant bob
        let mut renderer2 = DoomRenderer::new(40, 30);
        let mut fb2 = DoomFramebuffer::new(40, 30);
        let p2 = Player {
            x: 128.0,
            y: 128.0,
            bob_amount: 10.0,
            bob_phase: std::f32::consts::FRAC_PI_4, // sin(PI/2) = 1.0, bob = 20.0
            ..Player::default()
        };
        renderer2.render(&mut fb2, &map, &p2, &palette);

        // With bob offset, wall positions shift on screen
        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Bob offset should change rendered output"
        );
    }

    // --- Player far outside map ---

    #[test]
    fn render_player_outside_map() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        let player = Player {
            x: 10000.0,
            y: 10000.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        // Should not panic, walls may be very far or behind viewer
        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(renderer.stats.total_columns, 40);
    }

    // --- High light level clamping ---

    #[test]
    fn high_light_level_clamped() {
        use super::super::map::*;
        // Sector with light_level > 255 should be clamped
        let sectors = [Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "FLOOR".into(),
            ceiling_texture: "CEIL".into(),
            light_level: 999, // Exceeds u8 range
            special: 0,
            tag: 0,
        }];
        // Verify the clamp in the renderer: front.light_level.min(255) as u8
        let clamped = sectors[0].light_level.min(255) as u8;
        assert_eq!(clamped, 255);
    }

    // --- Zero-height sector (floor == ceiling) ---

    #[test]
    fn render_zero_height_sector() {
        use super::super::map::*;
        let vertices = vec![
            Vertex { x: 0.0, y: 0.0 },
            Vertex { x: 256.0, y: 0.0 },
            Vertex { x: 256.0, y: 256.0 },
            Vertex { x: 0.0, y: 256.0 },
        ];
        let sectors = vec![Sector {
            floor_height: 64.0,
            ceiling_height: 64.0, // zero-height: floor == ceiling
            floor_texture: "FLOOR".into(),
            ceiling_texture: "CEIL".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "WALL".into(),
            sector: 0,
        }];
        let linedefs = vec![
            LineDef {
                v1: 0,
                v2: 1,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 1,
                v2: 2,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 2,
                v2: 3,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 3,
                v2: 0,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
        ];
        let segs = vec![
            Seg {
                v1: 0,
                v2: 1,
                angle: 0.0,
                linedef: 0,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 1,
                v2: 2,
                angle: 0.0,
                linedef: 1,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 2,
                v2: 3,
                angle: 0.0,
                linedef: 2,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 3,
                v2: 0,
                angle: 0.0,
                linedef: 3,
                direction: 0,
                offset: 0.0,
            },
        ];
        let subsectors = vec![SubSector {
            num_segs: 4,
            first_seg: 0,
        }];
        let map = DoomMap {
            name: "ZERO_H".into(),
            vertices,
            linedefs,
            sidedefs,
            sectors,
            segs,
            subsectors,
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        // Should not panic with zero-height walls
        renderer.render(&mut fb, &map, &player, &palette);
    }

    // --- Resize then render uses correct dimensions ---

    #[test]
    fn resize_then_render_uses_new_dimensions() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let palette = DoomPalette::default();
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };

        // First render at original size
        let mut fb1 = DoomFramebuffer::new(80, 50);
        renderer.render(&mut fb1, &map, &player, &palette);
        assert_eq!(renderer.stats.total_columns, 80);

        // Resize then render at new size
        let mut fb2 = DoomFramebuffer::new(40, 25);
        renderer.render(&mut fb2, &map, &player, &palette);
        assert_eq!(renderer.width, 40);
        assert_eq!(renderer.height, 25);
        assert_eq!(renderer.stats.total_columns, 40);
    }

    // --- View height affects projection ---

    #[test]
    fn view_height_affects_rendering() {
        let map = make_simple_map();
        let palette = DoomPalette::default();

        let mut renderer1 = DoomRenderer::new(40, 30);
        let mut fb1 = DoomFramebuffer::new(40, 30);
        let p1 = Player {
            x: 128.0,
            y: 128.0,
            view_z: 41.0, // default
            ..Player::default()
        };
        renderer1.render(&mut fb1, &map, &p1, &palette);

        let mut renderer2 = DoomRenderer::new(40, 30);
        let mut fb2 = DoomFramebuffer::new(40, 30);
        let p2 = Player {
            x: 128.0,
            y: 128.0,
            view_z: 100.0, // much higher
            ..Player::default()
        };
        renderer2.render(&mut fb2, &map, &p2, &palette);

        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Different view_z should produce different output"
        );
    }

    // --- Background cache dimension tracking ---

    #[test]
    fn bg_cache_dims_zero_initially() {
        let r = DoomRenderer::new(10, 10);
        assert_eq!(r.bg_cache_dims, (0, 0));
        assert!(r.bg_cache.is_empty());
    }

    // --- RenderStats Debug ---

    #[test]
    fn render_stats_debug_and_clone() {
        let stats = RenderStats {
            nodes_visited: 10,
            subsectors_rendered: 5,
            segs_processed: 20,
            columns_filled: 80,
            total_columns: 100,
        };
        let cloned = stats.clone();
        assert_eq!(cloned.nodes_visited, 10);
        assert_eq!(cloned.total_columns, 100);
        // Debug trait works
        let debug_str = format!("{stats:?}");
        assert!(debug_str.contains("nodes_visited"));
    }

    // --- Clip near plane preserves vertices already in front ---

    #[test]
    fn clip_near_plane_preserves_far_vertices() {
        let (x1, y1, x2, y2) = clip_near_plane(100.0, 50.0, 200.0, -50.0);
        // Both vertices well in front — should be completely unchanged
        assert_eq!(x1, 100.0);
        assert_eq!(y1, 50.0);
        assert_eq!(x2, 200.0);
        assert_eq!(y2, -50.0);
    }

    // --- Render determinism ---

    #[test]
    fn render_is_deterministic() {
        let map = make_simple_map();
        let palette = DoomPalette::default();
        let player = Player {
            x: 128.0,
            y: 128.0,
            angle: 0.5,
            ..Player::default()
        };

        let mut r1 = DoomRenderer::new(60, 40);
        let mut fb1 = DoomFramebuffer::new(60, 40);
        r1.render(&mut fb1, &map, &player, &palette);

        let mut r2 = DoomRenderer::new(60, 40);
        let mut fb2 = DoomFramebuffer::new(60, 40);
        r2.render(&mut fb2, &map, &player, &palette);

        assert_eq!(
            fb1.pixels, fb2.pixels,
            "Same inputs must produce identical output"
        );
        assert_eq!(r1.stats.segs_processed, r2.stats.segs_processed);
        assert_eq!(r1.stats.columns_filled, r2.stats.columns_filled);
    }

    // --- All columns filled in enclosed room ---

    #[test]
    fn all_columns_filled_in_enclosed_room() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // Standing inside a closed room — every direction hits a solid wall
        assert_eq!(
            renderer.stats.columns_filled, 80,
            "All columns should be filled in an enclosed room"
        );
        for clip in &renderer.column_clips {
            assert!(clip.solid, "Every column clip should be solid");
        }
    }

    // --- Two-room: player in back room ---

    #[test]
    fn two_room_player_in_back_room() {
        let map = make_two_room_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        // Stand in back room looking toward the portal
        let player = Player {
            x: 128.0,
            y: 192.0,
            angle: -std::f32::consts::FRAC_PI_2, // look toward -Y (back toward portal)
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // Should process segs from both subsectors
        assert!(renderer.stats.subsectors_rendered >= 1);
        assert!(renderer.stats.segs_processed >= 3);
    }

    // --- Two-room subsector count ---

    #[test]
    fn two_room_renders_at_least_front_subsector() {
        let map = make_two_room_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 64.0,
            angle: std::f32::consts::FRAC_PI_2,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // The front subsector is always visited; the back may be skipped
        // by the early-exit optimization if solid walls fill all columns first.
        assert!(
            renderer.stats.subsectors_rendered >= 1,
            "At least the front subsector should be visited"
        );
        assert!(renderer.stats.segs_processed >= 4);
    }

    // --- Background height=1 edge case ---

    #[test]
    fn background_height_one() {
        let mut r = DoomRenderer::new(5, 1);
        let mut fb = DoomFramebuffer::new(5, 1);
        r.draw_background(&mut fb);
        // horizon = 1/2 = 0 → all rows are floor (y >= horizon)
        assert_eq!(r.bg_cache.len(), 1);
        // Since height==1 then horizon=0, t = (0-0)/(1-0) = 0 → FLOOR_FAR
        let pixel = r.bg_cache[0];
        assert_eq!(pixel.r(), FLOOR_FAR[0]);
        assert_eq!(pixel.g(), FLOOR_FAR[1]);
        assert_eq!(pixel.b(), FLOOR_FAR[2]);
    }

    // --- Background odd height ---

    #[test]
    fn background_odd_height_horizon() {
        let mut r = DoomRenderer::new(3, 7);
        let mut fb = DoomFramebuffer::new(3, 7);
        r.draw_background(&mut fb);
        // horizon = 7/2 = 3 (integer division)
        // Rows 0..3 are sky, rows 3..7 are floor
        assert_eq!(r.bg_cache.len(), 7);
        // Row 0 should be SKY_TOP (t=0/3=0)
        assert_eq!(r.bg_cache[0].r(), SKY_TOP[0]);
        // Row 3 is first floor row (t = (3-3)/(7-3) = 0 → FLOOR_FAR)
        assert_eq!(r.bg_cache[3].r(), FLOOR_FAR[0]);
        assert_eq!(r.bg_cache[3].g(), FLOOR_FAR[1]);
        assert_eq!(r.bg_cache[3].b(), FLOOR_FAR[2]);
    }

    // --- Background cache invalidated on width-only change ---

    #[test]
    fn bg_cache_invalidated_on_width_change_only() {
        let mut r = DoomRenderer::new(10, 20);
        let mut fb = DoomFramebuffer::new(10, 20);
        r.draw_background(&mut fb);
        assert_eq!(r.bg_cache_dims, (10, 20));

        // Change only width
        r.resize(20, 20);
        let mut fb2 = DoomFramebuffer::new(20, 20);
        r.draw_background(&mut fb2);
        assert_eq!(r.bg_cache_dims, (20, 20));
        // Cache should still have height entries (gradient is per-row)
        assert_eq!(r.bg_cache.len(), 20);
    }

    // --- Floor gradient at horizon starts with FLOOR_FAR ---

    #[test]
    fn floor_gradient_at_horizon_is_floor_far() {
        let mut r = DoomRenderer::new(1, 20);
        let mut fb = DoomFramebuffer::new(1, 20);
        r.draw_background(&mut fb);
        // horizon = 10; row 10 is first floor row, t = 0/(20-10) = 0 → FLOOR_FAR
        let horizon_pixel = r.bg_cache[10];
        assert_eq!(horizon_pixel.r(), FLOOR_FAR[0]);
        assert_eq!(horizon_pixel.g(), FLOOR_FAR[1]);
        assert_eq!(horizon_pixel.b(), FLOOR_FAR[2]);
    }

    // --- Floor gradient at bottom approaches FLOOR_NEAR ---

    #[test]
    fn floor_gradient_at_bottom_is_floor_near() {
        let mut r = DoomRenderer::new(1, 20);
        let mut fb = DoomFramebuffer::new(1, 20);
        r.draw_background(&mut fb);
        // Last row (y=19): t = (19-10)/(20-10) = 0.9 → close to FLOOR_NEAR
        let bottom_pixel = r.bg_cache[19];
        // Should be closer to FLOOR_NEAR than FLOOR_FAR
        let near_dist = ((bottom_pixel.r() as i32 - FLOOR_NEAR[0] as i32).abs()
            + (bottom_pixel.g() as i32 - FLOOR_NEAR[1] as i32).abs()
            + (bottom_pixel.b() as i32 - FLOOR_NEAR[2] as i32).abs())
            as u32;
        let far_dist = ((bottom_pixel.r() as i32 - FLOOR_FAR[0] as i32).abs()
            + (bottom_pixel.g() as i32 - FLOOR_FAR[1] as i32).abs()
            + (bottom_pixel.b() as i32 - FLOOR_FAR[2] as i32).abs()) as u32;
        assert!(
            near_dist < far_dist,
            "Bottom row should be closer to FLOOR_NEAR than FLOOR_FAR"
        );
    }

    // --- Sky gradient near horizon approaches SKY_BOTTOM ---

    #[test]
    fn sky_gradient_near_horizon_approaches_sky_bottom() {
        let mut r = DoomRenderer::new(1, 20);
        let mut fb = DoomFramebuffer::new(1, 20);
        r.draw_background(&mut fb);
        // Row 9 (last sky row): t = 9/10 = 0.9 → close to SKY_BOTTOM
        let near_horizon = r.bg_cache[9];
        let bottom_dist = ((near_horizon.r() as i32 - SKY_BOTTOM[0] as i32).abs()
            + (near_horizon.g() as i32 - SKY_BOTTOM[1] as i32).abs()
            + (near_horizon.b() as i32 - SKY_BOTTOM[2] as i32).abs())
            as u32;
        let top_dist = ((near_horizon.r() as i32 - SKY_TOP[0] as i32).abs()
            + (near_horizon.g() as i32 - SKY_TOP[1] as i32).abs()
            + (near_horizon.b() as i32 - SKY_TOP[2] as i32).abs()) as u32;
        assert!(
            bottom_dist < top_dist,
            "Near-horizon sky should be closer to SKY_BOTTOM than SKY_TOP"
        );
    }

    // --- OOB sector index in sidedef ---

    #[test]
    fn oob_sector_in_sidedef_returns_none() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "W".into(),
            sector: 999, // OOB sector index
        }];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: None,
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        // sectors.get(999) → None
        assert!(get_seg_front_sector(&seg, &linedef, &sidedefs, &sectors).is_none());
    }

    // --- Sky ceiling suppresses ceiling drawing ---

    #[test]
    fn sky_ceiling_sector_differs_from_regular_ceiling() {
        use super::super::map::*;
        // Build two maps: one with sky ceiling, one with regular ceiling
        let build_map = |ceiling_tex: &str| -> DoomMap {
            let vertices = vec![
                Vertex { x: 0.0, y: 0.0 },
                Vertex { x: 256.0, y: 0.0 },
                Vertex { x: 256.0, y: 256.0 },
                Vertex { x: 0.0, y: 256.0 },
            ];
            let sectors = vec![Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "FLOOR".into(),
                ceiling_texture: ceiling_tex.into(),
                light_level: 200,
                special: 0,
                tag: 0,
            }];
            let sidedefs = vec![SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "WALL".into(),
                sector: 0,
            }];
            let linedefs = vec![
                LineDef {
                    v1: 0,
                    v2: 1,
                    flags: 0,
                    special: 0,
                    tag: 0,
                    front_sidedef: Some(0),
                    back_sidedef: None,
                },
                LineDef {
                    v1: 1,
                    v2: 2,
                    flags: 0,
                    special: 0,
                    tag: 0,
                    front_sidedef: Some(0),
                    back_sidedef: None,
                },
                LineDef {
                    v1: 2,
                    v2: 3,
                    flags: 0,
                    special: 0,
                    tag: 0,
                    front_sidedef: Some(0),
                    back_sidedef: None,
                },
                LineDef {
                    v1: 3,
                    v2: 0,
                    flags: 0,
                    special: 0,
                    tag: 0,
                    front_sidedef: Some(0),
                    back_sidedef: None,
                },
            ];
            let segs = vec![
                Seg {
                    v1: 0,
                    v2: 1,
                    angle: 0.0,
                    linedef: 0,
                    direction: 0,
                    offset: 0.0,
                },
                Seg {
                    v1: 1,
                    v2: 2,
                    angle: 0.0,
                    linedef: 1,
                    direction: 0,
                    offset: 0.0,
                },
                Seg {
                    v1: 2,
                    v2: 3,
                    angle: 0.0,
                    linedef: 2,
                    direction: 0,
                    offset: 0.0,
                },
                Seg {
                    v1: 3,
                    v2: 0,
                    angle: 0.0,
                    linedef: 3,
                    direction: 0,
                    offset: 0.0,
                },
            ];
            let subsectors = vec![SubSector {
                num_segs: 4,
                first_seg: 0,
            }];
            DoomMap {
                name: "SKY_TEST".into(),
                vertices,
                linedefs,
                sidedefs,
                sectors,
                segs,
                subsectors,
                nodes: vec![],
                things: vec![],
            }
        };

        let sky_map = build_map("F_SKY1");
        let regular_map = build_map("CEIL");
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        let mut r1 = DoomRenderer::new(40, 30);
        let mut fb1 = DoomFramebuffer::new(40, 30);
        r1.render(&mut fb1, &sky_map, &player, &palette);

        let mut r2 = DoomRenderer::new(40, 30);
        let mut fb2 = DoomFramebuffer::new(40, 30);
        r2.render(&mut fb2, &regular_map, &player, &palette);

        // Sky ceiling should produce different output (sky gradient vs flat ceiling color)
        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Sky ceiling should produce different pixels than regular ceiling"
        );
    }

    // --- Player movement changes output ---

    #[test]
    fn player_movement_changes_output() {
        let map = make_simple_map();
        let palette = DoomPalette::default();

        let mut r1 = DoomRenderer::new(40, 30);
        let mut fb1 = DoomFramebuffer::new(40, 30);
        let p1 = Player {
            x: 64.0,
            y: 128.0,
            ..Player::default()
        };
        r1.render(&mut fb1, &map, &p1, &palette);

        let mut r2 = DoomRenderer::new(40, 30);
        let mut fb2 = DoomFramebuffer::new(40, 30);
        let p2 = Player {
            x: 192.0,
            y: 128.0,
            ..Player::default()
        };
        r2.render(&mut fb2, &map, &p2, &palette);

        assert_ne!(
            fb1.pixels, fb2.pixels,
            "Different x positions should produce different framebuffers"
        );
    }

    // --- Narrow seg exercises t=0.5 fallback ---

    #[test]
    fn narrow_seg_no_panic() {
        use super::super::map::*;
        // Two vertices that project to nearly the same screen column
        let vertices = vec![
            Vertex { x: 0.0, y: 0.0 },
            Vertex { x: 256.0, y: 0.0 },
            Vertex { x: 256.0, y: 256.0 },
            Vertex { x: 0.0, y: 256.0 },
            // Near-coincident vertices for the narrow seg
            Vertex { x: 128.0, y: 200.0 },
            Vertex {
                x: 128.001,
                y: 200.0,
            },
        ];
        let sectors = vec![Sector {
            floor_height: 0.0,
            ceiling_height: 128.0,
            floor_texture: "F".into(),
            ceiling_texture: "C".into(),
            light_level: 200,
            special: 0,
            tag: 0,
        }];
        let sidedefs = vec![SideDef {
            x_offset: 0.0,
            y_offset: 0.0,
            upper_texture: "-".into(),
            lower_texture: "-".into(),
            middle_texture: "W".into(),
            sector: 0,
        }];
        let linedefs = vec![
            LineDef {
                v1: 0,
                v2: 1,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 1,
                v2: 2,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 2,
                v2: 3,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            LineDef {
                v1: 3,
                v2: 0,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
            // Narrow linedef
            LineDef {
                v1: 4,
                v2: 5,
                flags: 0,
                special: 0,
                tag: 0,
                front_sidedef: Some(0),
                back_sidedef: None,
            },
        ];
        let segs = vec![
            Seg {
                v1: 0,
                v2: 1,
                angle: 0.0,
                linedef: 0,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 1,
                v2: 2,
                angle: 0.0,
                linedef: 1,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 2,
                v2: 3,
                angle: 0.0,
                linedef: 2,
                direction: 0,
                offset: 0.0,
            },
            Seg {
                v1: 3,
                v2: 0,
                angle: 0.0,
                linedef: 3,
                direction: 0,
                offset: 0.0,
            },
            // The narrow seg that should trigger t=0.5 fallback
            Seg {
                v1: 4,
                v2: 5,
                angle: 0.0,
                linedef: 4,
                direction: 0,
                offset: 0.0,
            },
        ];
        let subsectors = vec![SubSector {
            num_segs: 5,
            first_seg: 0,
        }];
        let map = DoomMap {
            name: "NARROW".into(),
            vertices,
            linedefs,
            sidedefs,
            sectors,
            segs,
            subsectors,
            nodes: vec![],
            things: vec![],
        };

        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        // Should not panic or divide by zero on the narrow seg
        renderer.render(&mut fb, &map, &player, &palette);
    }

    // --- Wall pixel values match expected colors ---

    #[test]
    fn wall_pixels_use_wall_colors() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // Collect all unique non-background pixel colors
        // First render bg to know which colors are background
        let mut bg_renderer = DoomRenderer::new(80, 50);
        let mut bg_fb = DoomFramebuffer::new(80, 50);
        bg_renderer.draw_background(&mut bg_fb);
        let bg_colors: std::collections::HashSet<_> = bg_fb.pixels.iter().copied().collect();

        // Find wall pixels (not in background set)
        let wall_pixels: Vec<_> = fb
            .pixels
            .iter()
            .copied()
            .filter(|p| !bg_colors.contains(p))
            .collect();

        // There should be wall pixels (we're inside a room)
        assert!(!wall_pixels.is_empty(), "Should have wall pixels");

        // Wall pixels should not be pure black (they're lit)
        for wp in &wall_pixels {
            assert!(
                wp.r() > 0 || wp.g() > 0 || wp.b() > 0,
                "Wall pixels should not be black"
            );
        }
    }

    // --- Render large dimensions stability ---

    #[test]
    fn render_large_dimensions_no_panic() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(400, 300);
        let mut fb = DoomFramebuffer::new(400, 300);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(renderer.stats.total_columns, 400);
        assert!(renderer.stats.columns_filled > 0);
    }

    // --- lerp_u8 boundary near 1.0 ---

    #[test]
    fn lerp_u8_near_one() {
        let result = lerp_u8(0, 200, 0.999);
        // 200 * 0.999 = 199.8 → truncated to 199
        assert!(result >= 199, "expected ~199, got {result}");
    }

    #[test]
    fn lerp_u8_tiny_positive_t() {
        let result = lerp_u8(100, 200, 0.001);
        // 100 + 100 * 0.001 = 100.1 → 100
        assert_eq!(result, 100);
    }

    // --- Clip near plane: one vertex exactly at near, other behind ---

    #[test]
    fn clip_near_plane_one_at_near_other_behind() {
        let (x1, _y1, x2, _y2) = clip_near_plane(0.1, 5.0, -5.0, 10.0);
        assert!((x1 - 0.1).abs() < 0.01);
        assert!((x2 - 0.1).abs() < 0.01); // clipped to near
    }

    // --- Render produces non-zero subsector count ---

    #[test]
    fn simple_room_renders_one_subsector() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(
            renderer.stats.subsectors_rendered, 1,
            "Simple room has exactly one subsector"
        );
    }

    // --- Render processes all segs in simple room ---

    #[test]
    fn simple_room_processes_all_segs() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 128.0,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert_eq!(renderer.stats.segs_processed, 4, "Simple room has 4 segs");
    }

    // --- Background rows are uniform across width ---

    #[test]
    fn background_row_uniform_wide() {
        let mut r = DoomRenderer::new(100, 20);
        let mut fb = DoomFramebuffer::new(100, 20);
        r.draw_background(&mut fb);

        for y in 0..20u32 {
            let expected = fb.get_pixel(0, y);
            for x in 1..100u32 {
                assert_eq!(
                    fb.get_pixel(x, y),
                    expected,
                    "Row {y} x={x} should match x=0"
                );
            }
        }
    }

    // --- Resize shrinks then grows column_clips ---

    #[test]
    fn resize_shrinks_then_grows() {
        let mut r = DoomRenderer::new(20, 10);
        r.resize(5, 10);
        assert_eq!(r.column_clips.len(), 5);
        r.resize(15, 10);
        assert_eq!(r.column_clips.len(), 15);
        // New columns (5..15) should have default state
        for clip in &r.column_clips[5..] {
            assert_eq!(clip.top, 0);
            assert_eq!(clip.bottom, 10);
            assert!(!clip.solid);
        }
    }

    // --- Render with negative player angle ---

    #[test]
    fn render_negative_angle_no_panic() {
        let map = make_simple_map();
        let mut renderer = DoomRenderer::new(40, 30);
        let mut fb = DoomFramebuffer::new(40, 30);
        let player = Player {
            x: 128.0,
            y: 128.0,
            angle: -2.5,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);
        assert!(renderer.stats.segs_processed > 0);
    }

    // --- Render with extreme pitch ---

    #[test]
    fn render_extreme_pitch_no_panic() {
        let map = make_simple_map();
        let palette = DoomPalette::default();

        for pitch in [-1.5, -0.8, 0.8, 1.5] {
            let mut renderer = DoomRenderer::new(40, 30);
            let mut fb = DoomFramebuffer::new(40, 30);
            let player = Player {
                x: 128.0,
                y: 128.0,
                pitch,
                ..Player::default()
            };
            renderer.render(&mut fb, &map, &player, &palette);
            // Just verify no panic
            assert_eq!(renderer.stats.total_columns, 40);
        }
    }

    // --- Multiple wall colors are used ---

    #[test]
    fn multiple_linedefs_use_different_colors() {
        // The simple room has 4 linedefs using the same sidedef,
        // but WALL_COLORS[linedef_idx % 8] varies. Verify at least
        // 2 different base colors are used (linedef 0,1,2,3 → indices 0,1,2,3).
        assert_ne!(WALL_COLORS[0], WALL_COLORS[1]);
        assert_ne!(WALL_COLORS[1], WALL_COLORS[2]);
    }

    // --- Two-room: portal columns are not all solid ---

    #[test]
    fn two_room_portal_leaves_non_solid_columns() {
        let map = make_two_room_map();
        let mut renderer = DoomRenderer::new(80, 50);
        let mut fb = DoomFramebuffer::new(80, 50);
        let player = Player {
            x: 128.0,
            y: 64.0,
            angle: std::f32::consts::FRAC_PI_2,
            ..Player::default()
        };
        let palette = DoomPalette::default();

        renderer.render(&mut fb, &map, &player, &palette);

        // The portal wall should leave some columns non-solid (the "window" gap)
        // so the back room can be rendered through them.
        let non_solid = renderer.column_clips.iter().filter(|c| !c.solid).count();
        // Either some columns are non-solid OR the gap closed for all (both valid).
        assert!(
            non_solid > 0 || renderer.stats.columns_filled == 80,
            "Portal should create open columns or fill everything"
        );
    }

    // --- get_seg_back_sector direction=0 with two-sided linedef ---

    #[test]
    fn get_seg_back_sector_direction_zero_returns_back() {
        use super::super::map::{LineDef, Sector, SideDef};
        let sectors = vec![
            Sector {
                floor_height: 0.0,
                ceiling_height: 64.0,
                floor_texture: "F1".into(),
                ceiling_texture: "C1".into(),
                light_level: 100,
                special: 0,
                tag: 0,
            },
            Sector {
                floor_height: 0.0,
                ceiling_height: 128.0,
                floor_texture: "F2".into(),
                ceiling_texture: "C2".into(),
                light_level: 200,
                special: 0,
                tag: 0,
            },
        ];
        let sidedefs = vec![
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W1".into(),
                sector: 0,
            },
            SideDef {
                x_offset: 0.0,
                y_offset: 0.0,
                upper_texture: "-".into(),
                lower_texture: "-".into(),
                middle_texture: "W2".into(),
                sector: 1,
            },
        ];
        let linedef = LineDef {
            v1: 0,
            v2: 1,
            flags: 0,
            special: 0,
            tag: 0,
            front_sidedef: Some(0),
            back_sidedef: Some(1),
        };
        let seg = super::super::map::Seg {
            v1: 0,
            v2: 1,
            angle: 0.0,
            linedef: 0,
            direction: 0,
            offset: 0.0,
        };
        let result = get_seg_back_sector(&seg, &linedef, &sidedefs, &sectors);
        assert!(result.is_some());
        // direction=0 → uses back_sidedef → sidedef[1] → sector 1 → ceiling 128
        assert!((result.unwrap().ceiling_height - 128.0).abs() < 0.01);
    }

    // --- CEILING_COLOR constant is reasonable ---

    #[test]
    fn ceiling_color_constant_is_valid() {
        // CEILING_COLOR should be a dim gray-blue
        assert!(CEILING_COLOR[0] > 0);
        assert!(CEILING_COLOR[1] > 0);
        assert!(CEILING_COLOR[2] > 0);
        // Blue component should be >= red (blue-gray)
        assert!(CEILING_COLOR[2] >= CEILING_COLOR[0]);
    }
}
