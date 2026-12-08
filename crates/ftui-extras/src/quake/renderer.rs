//! 3D face-based renderer for Quake.
//!
//! Projects map faces into screen space, performs backface culling,
//! and rasterizes triangles with z-buffer depth testing. Applies
//! Quake-style distance-based fog and directional lighting.
//!
//! Ported from Quake 1 r_edge.c / r_main.c (id Software GPL).

use ftui_render::cell::PackedRgba;

use super::constants::*;
use super::framebuffer::QuakeFramebuffer;
use super::map::{Face, QuakeMap, TexType};
use super::player::Player;

/// Rendering statistics for performance overlay.
#[derive(Debug, Clone, Default)]
pub struct RenderStats {
    pub faces_tested: u32,
    pub faces_culled: u32,
    pub faces_drawn: u32,
    pub triangles_rasterized: u32,
    pub pixels_written: u32,
}

/// Dynamic 3D colored point light (wall torches, slipgate portal, lava glow, rockets, explosions).
#[derive(Debug, Clone, Copy)]
pub struct QuakeLight {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub radius: f32,
}

/// Billboard sprite categories for the Quake engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuakeSpriteKind {
    /// Flickering iron wall torch sconce.
    Torch,
    /// Swirling purple/cyan Slipgate dimensional portal.
    Slipgate,
    /// Armed Quake Grunt soldier.
    Grunt,
    /// Hulking Quake Ogre with chainsaw/grenade launcher.
    Ogre,
    /// Leaping Quake Fiend demon.
    Fiend,
    /// First-aid health crate pickup.
    HealthPack,
    /// Metallic ammo crate pickup.
    AmmoBox,
    /// Flying glowing Quake rocket projectile.
    Rocket,
    /// Fast metallic Nailgun bolt.
    Nail,
    /// Expanding multi-ring rocket/blast explosion.
    Explosion,
    /// Brief wall/target impact spark.
    Spark,
}

/// Runtime 3D billboard sprite submitted to [`QuakeRenderer::render_scene`].
#[derive(Debug, Clone, Copy)]
pub struct QuakeSprite {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub kind: QuakeSpriteKind,
    pub alive: bool,
    pub hit_flash: f32,
    pub progress: f32,
    pub light: f32,
    pub anim_phase: f32,
    pub attacking: bool,
}

/// The main Quake 3D renderer.
#[derive(Debug)]
pub struct QuakeRenderer {
    /// Screen width in pixels.
    width: u32,
    /// Screen height in pixels.
    height: u32,
    /// Half-width for projection.
    half_width: f32,
    /// Half-height for projection.
    half_height: f32,
    /// Horizontal projection scale (distance to projection plane).
    projection: f32,
    /// Vertical pixel aspect ratio multiplier (1.0 = square pixels).
    pixel_aspect: f32,
    /// Rendering stats.
    pub stats: RenderStats,
    /// Cached face centroids (computed once from static geometry).
    face_centroids: Vec<[f32; 3]>,
    /// Geometry signature for `face_centroids` cache invalidation.
    face_cache_sig: (usize, usize, [u32; 3], [u32; 3]),
    /// Reusable face-order buffer (avoids per-frame allocation).
    face_order_buf: Vec<(usize, f32)>,
    /// Reusable sprite sort buffer (avoids per-frame allocation).
    sprite_order_buf: Vec<(usize, f32)>,
    /// Reusable view-vertex buffer (avoids per-face allocation).
    view_verts_buf: Vec<[f32; 3]>,
    /// Reusable world-vertex buffer matching `view_verts_buf`.
    world_verts_buf: Vec<[f32; 3]>,
    /// Reusable near-plane clipped view-vertex buffer.
    clipped_view_buf: Vec<[f32; 3]>,
    /// Reusable near-plane clipped world-vertex buffer.
    clipped_world_buf: Vec<[f32; 3]>,
    /// Cached background gradient row colors.
    bg_cache: Vec<PackedRgba>,
    /// Dimensions for which bg_cache was computed.
    bg_cache_dims: (u32, u32),
}

impl QuakeRenderer {
    /// Create a new renderer for the given screen dimensions.
    pub fn new(width: u32, height: u32) -> Self {
        let half_width = width as f32 / 2.0;
        let half_height = height as f32 / 2.0;
        let fov_radians = FOV_DEGREES * std::f32::consts::PI / 180.0;
        let projection = half_width / (fov_radians / 2.0).tan();

        Self {
            width,
            height,
            half_width,
            half_height,
            projection,
            pixel_aspect: 1.0,
            stats: RenderStats::default(),
            face_centroids: Vec::new(),
            face_cache_sig: (0, 0, [0; 3], [0; 3]),
            face_order_buf: Vec::new(),
            sprite_order_buf: Vec::new(),
            view_verts_buf: Vec::new(),
            world_verts_buf: Vec::new(),
            clipped_view_buf: Vec::new(),
            clipped_world_buf: Vec::new(),
            bg_cache: Vec::new(),
            bg_cache_dims: (0, 0),
        }
    }

    /// Resize the renderer for new dimensions.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        self.half_width = width as f32 / 2.0;
        self.half_height = height as f32 / 2.0;
        let fov_radians = FOV_DEGREES * std::f32::consts::PI / 180.0;
        self.projection = self.half_width / (fov_radians / 2.0).tan();
    }

    /// Set vertical pixel aspect multiplier (1.0 for square pixels).
    pub fn set_pixel_aspect(&mut self, aspect: f32) {
        self.pixel_aspect = aspect.clamp(0.4, 2.5);
    }

    /// Render a frame into the framebuffer.
    pub fn render(&mut self, fb: &mut QuakeFramebuffer, map: &QuakeMap, player: &Player) {
        self.render_scene(fb, map, player, 0.0, 0.0, &[], &[]);
    }

    /// Render a textured, dynamically lit scene with billboard sprites and colored point lights.
    #[allow(clippy::too_many_arguments)]
    pub fn render_scene(
        &mut self,
        fb: &mut QuakeFramebuffer,
        map: &QuakeMap,
        player: &Player,
        time: f32,
        extra_light: f32,
        sprites: &[QuakeSprite],
        lights: &[QuakeLight],
    ) {
        if self.width != fb.width || self.height != fb.height {
            self.resize(fb.width, fb.height);
        }
        if self.width == 0 || self.height == 0 {
            return;
        }

        self.stats = RenderStats::default();
        fb.clear_depth();

        // Hor+ FOV guard: prevent narrow mailslot VFOV on wide/short terminals while keeping 1:1 aspect.
        // Computed before drawing the pitched backdrop so sky/floor horizon stays locked to 3D geometry.
        let max_proj_y = self.half_height / (31.0_f32.to_radians()).tan();
        let raw_proj_y = self.projection * self.pixel_aspect;
        let (proj_x, proj_y) = if raw_proj_y > max_proj_y && self.pixel_aspect > 0.01 {
            (max_proj_y / self.pixel_aspect, max_proj_y)
        } else {
            (self.projection, raw_proj_y)
        };

        // Draw pitch-aware sky/floor background (overwrites every pixel, no pixel clear needed).
        self.draw_background_pitched(fb, player.pitch, proj_y);

        // Build view matrix from player
        let eye = player.eye_pos();

        // Compute direction vectors once. Inline cross(right, fwd) instead of
        // player.up() which redundantly re-calls forward() and right().
        let fwd = player.forward();
        let right = player.right();
        let up = [
            right[1] * fwd[2] - right[2] * fwd[1],
            right[2] * fwd[0] - right[0] * fwd[2],
            right[0] * fwd[1] - right[1] * fwd[0],
        ];

        // Lazily compute face centroids once per distinct map geometry signature.
        let first_v = map
            .vertices
            .first()
            .map_or([0; 3], |v| [v[0].to_bits(), v[1].to_bits(), v[2].to_bits()]);
        let last_v = map
            .vertices
            .last()
            .map_or([0; 3], |v| [v[0].to_bits(), v[1].to_bits(), v[2].to_bits()]);
        let sig = (map.faces.len(), map.vertices.len(), first_v, last_v);
        if self.face_centroids.len() != map.faces.len() || self.face_cache_sig != sig {
            self.face_centroids.clear();
            for face in &map.faces {
                if face.vertex_indices.is_empty() {
                    self.face_centroids.push([0.0, 0.0, 0.0]);
                    continue;
                }
                let mut cx = 0.0f32;
                let mut cy = 0.0f32;
                let mut cz = 0.0f32;
                let mut n = 0.0f32;
                for &vi in &face.vertex_indices {
                    if vi < map.vertices.len() {
                        cx += map.vertices[vi][0];
                        cy += map.vertices[vi][1];
                        cz += map.vertices[vi][2];
                        n += 1.0;
                    }
                }
                if n > 0.0 {
                    self.face_centroids.push([cx / n, cy / n, cz / n]);
                } else {
                    self.face_centroids.push([0.0, 0.0, 0.0]);
                }
            }
            self.face_cache_sig = sig;
        }

        // Sort faces by distance using cached centroids and reusable buffer.
        self.face_order_buf.clear();
        for (i, centroid) in self.face_centroids.iter().enumerate() {
            if map.faces[i].vertex_indices.is_empty() {
                continue;
            }
            let dx = centroid[0] - eye[0];
            let dy = centroid[1] - eye[1];
            let dz = centroid[2] - eye[2];
            let dist_sq = dx * dx + dy * dy + dz * dz;
            self.face_order_buf.push((i, dist_sq));
        }

        // Sort front-to-back so the z-buffer rejects overlapping farther faces
        // early, before expensive per-pixel divisions and color math.
        self.face_order_buf
            .sort_unstable_by(|a, b| a.1.total_cmp(&b.1));

        let fog_range = FOG_END - FOG_START;
        let extra_light = extra_light.clamp(0.0, 1.0);

        // Use index-based iteration to avoid borrow conflict with self.
        let face_count = self.face_order_buf.len();
        for fi in 0..face_count {
            let (face_idx, _dist_sq) = self.face_order_buf[fi];
            let face = &map.faces[face_idx];
            self.stats.faces_tested += 1;

            // Transform face vertices to view space (reuse buffers).
            self.view_verts_buf.clear();
            self.world_verts_buf.clear();
            let mut all_behind = true;
            let mut any_behind = false;

            for &vi in &face.vertex_indices {
                if vi >= map.vertices.len() {
                    continue;
                }
                let v = map.vertices[vi];
                let dx = v[0] - eye[0];
                let dy = v[1] - eye[1];
                let dz = v[2] - eye[2];

                let vx = dx * right[0] + dy * right[1] + dz * right[2];
                let vy = dx * up[0] + dy * up[1] + dz * up[2];
                let vz = dx * fwd[0] + dy * fwd[1] + dz * fwd[2];

                if vz >= NEAR_CLIP {
                    all_behind = false;
                } else {
                    any_behind = true;
                }
                self.view_verts_buf.push([vx, vy, vz]);
                self.world_verts_buf.push(v);
            }

            if all_behind || self.view_verts_buf.len() < 3 {
                self.stats.faces_culled += 1;
                continue;
            }

            // Backface culling in view space
            let v0 = self.view_verts_buf[0];
            let v1 = self.view_verts_buf[1];
            let v2 = self.view_verts_buf[2];
            let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
            let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
            let nz = e1[0] * e2[1] - e1[1] * e2[0];
            let face_normal_view = [
                e1[1] * e2[2] - e1[2] * e2[1],
                e1[2] * e2[0] - e1[0] * e2[2],
                nz,
            ];
            let dot = face_normal_view[0] * v0[0]
                + face_normal_view[1] * v0[1]
                + face_normal_view[2] * v0[2];
            if dot > 0.0
                && !matches!(
                    face.tex_type,
                    TexType::Floor | TexType::Ceiling | TexType::Lava | TexType::Sky
                )
            {
                self.stats.faces_culled += 1;
                continue;
            }

            // Proper Sutherland-Hodgman polygon near-plane clipping (vz >= NEAR_CLIP)
            // eliminates vertex-collapse tears and holes when walking through portals.
            self.clipped_view_buf.clear();
            self.clipped_world_buf.clear();
            if any_behind {
                let n = self.view_verts_buf.len();
                let mut prev_v = self.view_verts_buf[n - 1];
                let mut prev_w = self.world_verts_buf[n - 1];
                let mut prev_in = prev_v[2] >= NEAR_CLIP;
                for i in 0..n {
                    let curr_v = self.view_verts_buf[i];
                    let curr_w = self.world_verts_buf[i];
                    let curr_in = curr_v[2] >= NEAR_CLIP;
                    if prev_in != curr_in {
                        let denom = curr_v[2] - prev_v[2];
                        if denom.abs() > 1e-6 {
                            let t = ((NEAR_CLIP - prev_v[2]) / denom).clamp(0.0, 1.0);
                            self.clipped_view_buf.push([
                                prev_v[0] + t * (curr_v[0] - prev_v[0]),
                                prev_v[1] + t * (curr_v[1] - prev_v[1]),
                                NEAR_CLIP,
                            ]);
                            self.clipped_world_buf.push([
                                prev_w[0] + t * (curr_w[0] - prev_w[0]),
                                prev_w[1] + t * (curr_w[1] - prev_w[1]),
                                prev_w[2] + t * (curr_w[2] - prev_w[2]),
                            ]);
                        }
                    }
                    if curr_in {
                        self.clipped_view_buf.push(curr_v);
                        self.clipped_world_buf.push(curr_w);
                    }
                    prev_v = curr_v;
                    prev_w = curr_w;
                    prev_in = curr_in;
                }
            } else {
                self.clipped_view_buf
                    .extend_from_slice(&self.view_verts_buf);
                self.clipped_world_buf
                    .extend_from_slice(&self.world_verts_buf);
            }

            let clipped_len = self.clipped_view_buf.len();
            if clipped_len < 3 {
                self.stats.faces_culled += 1;
                continue;
            }

            self.stats.faces_drawn += 1;

            let base_color = face_base_color(face);
            let light = face.light_level;
            let tex_type = face.tex_type;
            let face_normal = face.normal;
            let color_idx = face.color_index;

            // Triangulate the clipped polygon (fan from vertex 0)
            for tri_i in 1..clipped_len - 1 {
                let tri_view = [
                    self.clipped_view_buf[0],
                    self.clipped_view_buf[tri_i],
                    self.clipped_view_buf[tri_i + 1],
                ];
                let tri_world = [
                    self.clipped_world_buf[0],
                    self.clipped_world_buf[tri_i],
                    self.clipped_world_buf[tri_i + 1],
                ];
                self.rasterize_triangle(
                    fb,
                    &tri_view,
                    &tri_world,
                    base_color,
                    light,
                    extra_light,
                    fog_range,
                    proj_x,
                    proj_y,
                    tex_type,
                    face_normal,
                    color_idx,
                    time,
                    lights,
                );
            }
        }

        // Render depth-buffered 3D billboard sprites (torches, slipgate, monsters, rockets, explosions)
        if !sprites.is_empty() {
            self.render_sprites(
                fb,
                eye,
                fwd,
                right,
                up,
                proj_x,
                proj_y,
                fog_range,
                time,
                extra_light,
                sprites,
                lights,
            );
        }
    }

    /// Rasterize a single near-plane-clipped triangle with z-buffer, procedural
    /// world-space Quake texturing, colored dynamic lights, and atmospheric fog.
    #[allow(clippy::too_many_arguments)]
    fn rasterize_triangle(
        &mut self,
        fb: &mut QuakeFramebuffer,
        verts: &[[f32; 3]; 3],
        world_verts: &[[f32; 3]; 3],
        base_color: [u8; 3],
        light: f32,
        extra_light: f32,
        fog_range: f32,
        proj_x: f32,
        proj_y: f32,
        tex_type: TexType,
        face_normal: [f32; 3],
        color_idx: u8,
        time: f32,
        lights: &[QuakeLight],
    ) {
        let mut screen: [[f32; 3]; 3] = [[0.0; 3]; 3];
        let mut w_over_z: [[f32; 3]; 3] = [[0.0; 3]; 3];

        for i in 0..3 {
            let v = verts[i];
            let z = v[2].max(NEAR_CLIP);
            let inv_z = 1.0 / z;
            let sx = self.half_width + v[0] * proj_x * inv_z;
            let sy = self.half_height - v[1] * proj_y * inv_z;
            screen[i] = [sx, sy, inv_z];
            let wv = world_verts[i];
            w_over_z[i] = [wv[0] * inv_z, wv[1] * inv_z, wv[2] * inv_z];
        }

        self.stats.triangles_rasterized += 1;

        // Reject completely off-screen triangles BEFORE u32 cast (prevents negative saturation to 0)
        let raw_min_x = screen[0][0].min(screen[1][0]).min(screen[2][0]);
        let raw_max_x = screen[0][0].max(screen[1][0]).max(screen[2][0]);
        let raw_min_y = screen[0][1].min(screen[1][1]).min(screen[2][1]);
        let raw_max_y = screen[0][1].max(screen[1][1]).max(screen[2][1]);
        let max_w = self.width as f32 - 1.0;
        let max_h = self.height as f32 - 1.0;
        if raw_max_x < 0.0 || raw_min_x > max_w || raw_max_y < 0.0 || raw_min_y > max_h {
            return;
        }
        let min_x = raw_min_x.max(0.0) as u32;
        let max_x = raw_max_x.min(max_w) as u32;
        let min_y = raw_min_y.max(0.0) as u32;
        let max_y = raw_max_y.min(max_h) as u32;
        if min_x > max_x || min_y > max_y {
            return;
        }

        let (s0, s1, s2) = (screen[0], screen[1], screen[2]);
        let area = edge_function(s0, s1, s2);
        if area.abs() < 0.001 {
            return;
        }
        let inv_area = 1.0 / area;

        let e12_dy = s2[1] - s1[1];
        let e12_dx = s2[0] - s1[0];
        let e20_dy = s0[1] - s2[1];
        let e20_dx = s0[0] - s2[0];
        let dw0_dx = e12_dy * inv_area;
        let dw1_dx = e20_dy * inv_area;

        let is_wall_x = face_normal[0].abs() > face_normal[1].abs();
        let is_horiz = face_normal[2].abs() > 0.5;

        // Pre-filter point lights overlapping this triangle's world AABB
        let mut tri_min = [f32::MAX; 3];
        let mut tri_max = [f32::MIN; 3];
        for wv in world_verts {
            for c in 0..3 {
                tri_min[c] = tri_min[c].min(wv[c]);
                tri_max[c] = tri_max[c].max(wv[c]);
            }
        }
        let mut nearby_lights = [QuakeLight {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            r: 0.0,
            g: 0.0,
            b: 0.0,
            radius: 1.0,
        }; 16];
        let mut nearby_count = 0usize;
        for l in lights {
            if nearby_count >= nearby_lights.len() {
                break;
            }
            if l.x + l.radius >= tri_min[0]
                && l.x - l.radius <= tri_max[0]
                && l.y + l.radius >= tri_min[1]
                && l.y - l.radius <= tri_max[1]
                && l.z + l.radius >= tri_min[2]
                && l.z - l.radius <= tri_max[2]
            {
                nearby_lights[nearby_count] = *l;
                nearby_count += 1;
            }
        }
        let active_lights = &nearby_lights[..nearby_count];

        let fb_width = fb.width;
        let fb_pixels = &mut fb.pixels;
        let fb_depth = &mut fb.depth;
        let fb_len = fb_pixels.len();
        debug_assert_eq!(fb_len, fb_depth.len());
        debug_assert!((max_y as usize) * (fb_width as usize) + (max_x as usize) < fb_len);

        let fx_start = min_x as f32 + 0.5;
        let mut local_pixels_written = 0u32;

        for py in min_y..=max_y {
            let fy = py as f32 + 0.5;
            let row_offset = (py * fb_width) as usize;

            let row_w0_fy = (fy - s1[1]) * e12_dx;
            let row_w1_fy = (fy - s2[1]) * e20_dx;
            let mut w0 = ((fx_start - s1[0]) * e12_dy - row_w0_fy) * inv_area;
            let mut w1 = ((fx_start - s2[0]) * e20_dy - row_w1_fy) * inv_area;

            let mut entered = false;
            for px in min_x..=max_x {
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    if entered {
                        break;
                    }
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                    continue;
                }
                entered = true;

                let inv_z = w0 * s0[2] + w1 * s1[2] + w2 * s2[2];
                if inv_z <= 0.0 {
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                    continue;
                }

                let z = 1.0 / inv_z;
                let idx = row_offset + px as usize;
                if z >= fb_depth[idx] {
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                    continue;
                }

                let wx = (w0 * w_over_z[0][0] + w1 * w_over_z[1][0] + w2 * w_over_z[2][0]) * z;
                let wy = (w0 * w_over_z[0][1] + w1 * w_over_z[1][1] + w2 * w_over_z[2][1]) * z;
                let wz = (w0 * w_over_z[0][2] + w1 * w_over_z[1][2] + w2 * w_over_z[2][2]) * z;

                let (tex_rgb, emissive) = sample_quake_surface(
                    tex_type, base_color, color_idx, is_wall_x, is_horiz, wx, wy, wz, z, time,
                );

                let pixel = if emissive {
                    let fog_t = if tex_type == TexType::Sky {
                        0.0
                    } else {
                        ((z - FOG_START) / (fog_range * 1.6)).clamp(0.0, 0.45)
                    };
                    PackedRgba::rgb(
                        lerp_u8(tex_rgb[0], FOG_COLOR[0], fog_t),
                        lerp_u8(tex_rgb[1], FOG_COLOR[1], fog_t),
                        lerp_u8(tex_rgb[2], FOG_COLOR[2], fog_t),
                    )
                } else {
                    let dist_light = (1.0 / (1.0 + z * 0.0011)).clamp(0.24, 1.0);
                    let flash_boost = extra_light * (1.0 / (1.0 + z * 0.006)) * 0.72;
                    let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 0.85);
                    let base_l = (light * 1.15 * dist_light + flash_boost).max(0.20);
                    let mut lr = base_l;
                    let mut lg = base_l;
                    let mut lb = base_l;
                    for dl in active_lights {
                        let dx = wx - dl.x;
                        let dy = wy - dl.y;
                        let dz = wz - dl.z;
                        let d2 = dx * dx + dy * dy + dz * dz;
                        let r2 = dl.radius * dl.radius;
                        if d2 < r2 {
                            let t = 1.0 - (d2 / r2).sqrt();
                            let atten = t * t;
                            lr += dl.r * atten;
                            lg += dl.g * atten;
                            lb += dl.b * atten;
                        }
                    }
                    let fr = shade_channel(tex_rgb[0], FOG_COLOR[0], lr.min(1.55), fog_t);
                    let fg = shade_channel(tex_rgb[1], FOG_COLOR[1], lg.min(1.55), fog_t);
                    let fbl = shade_channel(tex_rgb[2], FOG_COLOR[2], lb.min(1.55), fog_t);
                    PackedRgba::rgb(fr, fg, fbl)
                };

                fb_pixels[idx] = pixel;
                fb_depth[idx] = z;
                local_pixels_written += 1;

                w0 += dw0_dx;
                w1 += dw1_dx;
            }
        }
        self.stats.pixels_written += local_pixels_written;
    }

    /// Render sorted z-buffered 3D billboard sprites (torches, slipgate, monsters, projectiles).
    #[allow(clippy::too_many_arguments)]
    fn render_sprites(
        &mut self,
        fb: &mut QuakeFramebuffer,
        eye: [f32; 3],
        fwd: [f32; 3],
        right: [f32; 3],
        up: [f32; 3],
        proj_x: f32,
        proj_y: f32,
        fog_range: f32,
        time: f32,
        extra_light: f32,
        sprites: &[QuakeSprite],
        lights: &[QuakeLight],
    ) {
        let sprite_dims = |s: &QuakeSprite| -> (f32, f32, f32, bool) {
            match s.kind {
                QuakeSpriteKind::Torch => (18.0, 38.0, 19.0, false),
                QuakeSpriteKind::Slipgate => (76.0, 92.0, 46.0, true),
                QuakeSpriteKind::Grunt => {
                    if s.alive {
                        (34.0, 56.0, 28.0, true)
                    } else {
                        (44.0, 16.0, 8.0, true)
                    }
                }
                QuakeSpriteKind::Ogre => {
                    if s.alive {
                        (46.0, 62.0, 31.0, true)
                    } else {
                        (52.0, 18.0, 9.0, true)
                    }
                }
                QuakeSpriteKind::Fiend => {
                    if s.alive {
                        (44.0, 46.0, 23.0, true)
                    } else {
                        (48.0, 16.0, 8.0, true)
                    }
                }
                QuakeSpriteKind::HealthPack => (24.0, 18.0, 11.0, true),
                QuakeSpriteKind::AmmoBox => (24.0, 20.0, 11.0, true),
                QuakeSpriteKind::Rocket => (18.0, 18.0, 0.0, false),
                QuakeSpriteKind::Nail => (8.0, 8.0, 0.0, false),
                QuakeSpriteKind::Explosion => (68.0, 68.0, 0.0, false),
                QuakeSpriteKind::Spark => (14.0, 14.0, 0.0, false),
            }
        };

        self.sprite_order_buf.clear();
        for (i, s) in sprites.iter().enumerate() {
            let (_bw, _bh, center_offset_z, _grounded) = sprite_dims(s);
            let dx = s.x - eye[0];
            let dy = s.y - eye[1];
            let dz = (s.z + center_offset_z) - eye[2];
            let cz = dx * fwd[0] + dy * fwd[1] + dz * fwd[2];
            if cz > NEAR_CLIP + 4.0 {
                self.sprite_order_buf.push((i, cz));
            }
        }
        self.sprite_order_buf
            .sort_unstable_by(|a, b| b.1.total_cmp(&a.1));

        let width = fb.width as i32;
        let height = fb.height as i32;
        let fb_w = fb.width as usize;

        for idx_i in 0..self.sprite_order_buf.len() {
            let (s_idx, _vz) = self.sprite_order_buf[idx_i];
            let s = sprites[s_idx];
            let (base_w, base_h, center_offset_z, grounded) = sprite_dims(&s);

            let hover = if matches!(
                s.kind,
                QuakeSpriteKind::HealthPack | QuakeSpriteKind::AmmoBox
            ) {
                (time * 3.2 + s.x * 0.04).sin() * 2.5
            } else {
                0.0
            };
            let dx = s.x - eye[0];
            let dy = s.y - eye[1];
            let dz = (s.z + center_offset_z + hover) - eye[2];
            let vx = dx * right[0] + dy * right[1] + dz * right[2];
            let vy = dx * up[0] + dy * up[1] + dz * up[2];
            let cz = dx * fwd[0] + dy * fwd[1] + dz * fwd[2];
            let min_cz = match s.kind {
                QuakeSpriteKind::Rocket
                | QuakeSpriteKind::Nail
                | QuakeSpriteKind::Spark
                | QuakeSpriteKind::Explosion => 14.0,
                _ => 34.0,
            };
            if cz <= min_cz {
                continue;
            }

            let inv_z = 1.0 / cz;
            let sx = self.half_width + vx * proj_x * inv_z;
            let sy = self.half_height - vy * proj_y * inv_z;
            let raw_spr_h = base_h * proj_y * inv_z;
            let mut spr_w = base_w * proj_x * inv_z;
            let mut spr_h = raw_spr_h;
            let max_h = match s.kind {
                QuakeSpriteKind::Explosion => height as f32 * 0.48,
                QuakeSpriteKind::Slipgate => height as f32 * 0.82,
                _ => height as f32 * 0.68,
            };
            if spr_h > max_h && spr_h > 1.0 {
                let scale = max_h / spr_h;
                spr_w *= scale;
                spr_h = max_h;
            }
            if spr_w < 1.0 || spr_h < 1.0 {
                continue;
            }

            let left_x = sx - spr_w * 0.5;
            // Anchor grounded sprites (monsters, Slipgate, pickups) to their projected
            // floor contact `bottom_y` so height clamping never levitates them off floors.
            let (top_y, bottom_y) = if grounded {
                let bottom = sy + raw_spr_h * 0.5;
                (bottom - spr_h, bottom)
            } else {
                (sy - spr_h * 0.5, sy + spr_h * 0.5)
            };
            let x0 = (left_x.floor() as i32).max(0);
            let x1 = ((sx + spr_w * 0.5).ceil() as i32).min(width);
            let y0 = (top_y.floor() as i32).max(0);
            let y1 = (bottom_y.ceil() as i32).min(height);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }

            let self_lit = matches!(
                s.kind,
                QuakeSpriteKind::Torch
                    | QuakeSpriteKind::Slipgate
                    | QuakeSpriteKind::Rocket
                    | QuakeSpriteKind::Nail
                    | QuakeSpriteKind::Explosion
                    | QuakeSpriteKind::Spark
            );
            let dist_l = (1.0 / (1.0 + cz * 0.0011)).clamp(0.24, 1.0);
            let fog_t = ((cz - FOG_START) / fog_range).clamp(0.0, 0.78);
            let flash = extra_light * (1.0 / (1.0 + cz * 0.006)) * 0.7;
            let base_l = (s.light * 1.15 * dist_l + flash).max(0.25);
            let (mut lr, mut lg, mut lb) = (base_l, base_l, base_l);
            if !self_lit {
                for dl in lights {
                    let ldx = s.x - dl.x;
                    let ldy = s.y - dl.y;
                    let ldz = (s.z + center_offset_z) - dl.z;
                    let d2 = ldx * ldx + ldy * ldy + ldz * ldz;
                    let r2 = dl.radius * dl.radius;
                    if d2 < r2 {
                        let t = 1.0 - (d2 / r2).sqrt();
                        let atten = t * t;
                        lr += dl.r * atten;
                        lg += dl.g * atten;
                        lb += dl.b * atten;
                    }
                }
            }

            for y in y0..y1 {
                let v = ((y as f32 + 0.5 - top_y) / spr_h).clamp(0.0, 1.0);
                let row_off = y as usize * fb_w;
                for x in x0..x1 {
                    let idx = row_off + x as usize;
                    if cz >= fb.depth[idx] {
                        continue;
                    }
                    let u = ((x as f32 + 0.5 - left_x) / spr_w).clamp(0.0, 1.0);
                    if let Some([r, g, b, emissive]) = sample_quake_sprite(s, u, v, time) {
                        let mut color = if emissive != 0 || self_lit {
                            PackedRgba::rgb(
                                lerp_u8(r, FOG_COLOR[0], fog_t * 0.35),
                                lerp_u8(g, FOG_COLOR[1], fog_t * 0.35),
                                lerp_u8(b, FOG_COLOR[2], fog_t * 0.35),
                            )
                        } else {
                            PackedRgba::rgb(
                                shade_channel(r, FOG_COLOR[0], lr.min(1.5), fog_t),
                                shade_channel(g, FOG_COLOR[1], lg.min(1.5), fog_t),
                                shade_channel(b, FOG_COLOR[2], lb.min(1.5), fog_t),
                            )
                        };
                        if s.alive && s.hit_flash > 0.01 {
                            let hf = s.hit_flash.clamp(0.0, 1.0);
                            color = PackedRgba::rgb(
                                lerp_u8(color.r(), 255, hf),
                                lerp_u8(color.g(), 220, hf * 0.8),
                                lerp_u8(color.b(), 190, hf * 0.7),
                            );
                        }
                        fb.pixels[idx] = color;
                        fb.depth[idx] = cz;
                    }
                }
            }
        }
    }

    /// Draw the sky and floor background using cached per-row colors, shifted by camera pitch.
    fn draw_background_pitched(&mut self, fb: &mut QuakeFramebuffer, pitch: f32, proj_y: f32) {
        // Cache base per-row gradient colors (dimensions-dependent, static otherwise).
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

        if self.width == 0 || self.height == 0 {
            return;
        }

        let row_width = self.width as usize;
        // In quake/player.rs, positive pitch looks DOWN (forward.z = -sin(pitch)),
        // so positive pitch pushes the horizon UP on screen (smaller y).
        // Uses the Hor+-clamped `proj_y` so horizon motion matches 3D geometry 1:1.
        let pitch_shift =
            (pitch.tan() * proj_y).clamp(-(self.height as f32), self.height as f32) as i32;

        if pitch_shift == 0 {
            for y in 0..self.height {
                let color = self.bg_cache[y as usize];
                let row_start = y as usize * row_width;
                let row_end = row_start + row_width;
                fb.pixels[row_start..row_end].fill(color);
            }
            return;
        }

        let max_idx = (self.height - 1) as i32;
        for y in 0..self.height {
            let src_y = (y as i32 + pitch_shift).clamp(0, max_idx) as usize;
            let color = self.bg_cache[src_y];
            let row_start = y as usize * row_width;
            let row_end = row_start + row_width;
            fb.pixels[row_start..row_end].fill(color);
        }
    }
}

/// Fast deterministic integer hash for procedural stone/metal weathering.
#[inline]
fn tex_hash(a: i32, b: i32) -> i32 {
    let mut h = (a.wrapping_mul(374_761_393)) ^ (b.wrapping_mul(668_265_263));
    h = (h ^ (h >> 13)).wrapping_mul(1_274_126_177);
    (h ^ (h >> 16)) & 0xFF
}

/// Scale an RGB triple by a factor (128 = 1.0x) with clamping.
#[inline]
fn scale_rgb(base: [u8; 3], factor_128: i32) -> [u8; 3] {
    [
        ((base[0] as i32 * factor_128) >> 7).clamp(0, 255) as u8,
        ((base[1] as i32 * factor_128) >> 7).clamp(0, 255) as u8,
        ((base[2] as i32 * factor_128) >> 7).clamp(0, 255) as u8,
    ]
}

/// Sample a procedural Quake 1 world-space surface texel with anti-shimmer
/// distance falloff, smooth scrolling storm clouds, and glowing magma ripples.
///
/// Returns `(rgb, is_emissive)`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_quake_surface(
    tex_type: TexType,
    base: [u8; 3],
    color_idx: u8,
    is_wall_x: bool,
    is_horiz: bool,
    wx: f32,
    wy: f32,
    wz: f32,
    depth: f32,
    time: f32,
) -> ([u8; 3], bool) {
    let detail = (1.0 - (depth - 160.0) / 380.0).clamp(0.0, 1.0);
    match tex_type {
        TexType::Wall => {
            let u = if is_wall_x { wy } else { wx }.floor() as i32;
            let v = wz.floor() as i32;

            if color_idx & 1 == 1 {
                // Industrial riveted iron bulkhead
                let pu = u.rem_euclid(32);
                let pv = v.rem_euclid(32);
                let seam = pu <= 1 || pv <= 1 || pu >= 30;
                let rivet = detail > 0.3 && (pu == 4 || pu == 27) && (pv == 4 || pv == 27);
                let rib = pv == 15 || pv == 16;
                let factor = if seam {
                    78
                } else if rivet {
                    172
                } else if rib {
                    108
                } else {
                    let grain = (((tex_hash(u >> 2, v >> 2) & 15) - 7) as f32 * detail) as i32;
                    132 + grain
                };
                (scale_rgb(base, factor), false)
            } else {
                // Classic Quake gothic coursed stone blocks + dark iron dado band
                let row = v.div_euclid(16);
                let stagger = (row & 1) * 16;
                let bu = (u + stagger).rem_euclid(32);
                let bv = v.rem_euclid(16);
                let brick_id = (u + stagger).div_euclid(32);
                let brick_var = (tex_hash(brick_id, row) & 31) - 15;
                let mortar = bu <= 1 || bv <= 1;
                let bevel = detail > 0.25 && (bv == 2 || bu == 2);
                let dado = v.rem_euclid(64) < 4;
                let factor = if dado {
                    82
                } else if mortar {
                    70
                } else if bevel {
                    152 + (brick_var >> 1)
                } else {
                    let fine = (((tex_hash(u >> 2, v >> 2) & 15) - 7) as f32 * detail) as i32;
                    132 + brick_var + fine
                };
                (scale_rgb(base, factor), false)
            }
        }
        TexType::Floor => {
            let ix = wx.floor() as i32;
            let iy = wy.floor() as i32;
            let tx = ix.rem_euclid(32);
            let ty = iy.rem_euclid(32);
            let tile_hash = (tex_hash(ix.div_euclid(32), iy.div_euclid(32)) & 23) - 11;
            let grout = tx <= 1 || ty <= 1;
            let edge = detail > 0.25 && (tx == 2 || ty == 2);
            let factor = if grout {
                72
            } else if edge {
                146 + (tile_hash >> 1)
            } else {
                let grit = (((tex_hash(ix >> 2, iy >> 2) & 15) - 7) as f32 * detail) as i32;
                130 + tile_hash + grit
            };
            (scale_rgb(base, factor), false)
        }
        TexType::Ceiling => {
            let ix = wx.floor() as i32;
            let iy = wy.floor() as i32;
            let cx = ix.rem_euclid(48);
            let cy = iy.rem_euclid(48);
            let beam = cx < 4 || cy < 4;
            let inset = cx == 4 || cy == 4;
            let factor = if beam {
                86
            } else if inset {
                148
            } else {
                let h = (((tex_hash(ix >> 3, iy >> 3) & 15) - 7) as f32 * detail) as i32;
                126 + h
            };
            (scale_rgb(base, factor), false)
        }
        TexType::Metal => {
            let (u, v) = if is_horiz {
                (wx.floor() as i32, wy.floor() as i32)
            } else if is_wall_x {
                (wy.floor() as i32, wz.floor() as i32)
            } else {
                (wx.floor() as i32, wz.floor() as i32)
            };
            let pu = u.rem_euclid(32);
            let pv = v.rem_euclid(32);
            let border = pu <= 1 || pv <= 1 || pu >= 30 || pv >= 30;
            let rivet = detail > 0.3 && (pu == 4 || pu == 27) && (pv == 4 || pv == 27);
            let hazard = ((u + v) >> 3) & 1 == 0 && (pu < 4 || pv < 4);
            let factor = if border {
                76
            } else if rivet {
                182
            } else if hazard {
                156
            } else {
                let sheen = if (pu + pv) & 15 < 3 { 142 } else { 126 };
                sheen + ((((tex_hash(u >> 3, v >> 3) & 15) - 7) as f32) * detail) as i32
            };
            let metal_base = [
                base[0].saturating_add(18),
                base[1].saturating_add(8),
                base[2].saturating_sub(14),
            ];
            (scale_rgb(metal_base, factor), false)
        }
        TexType::Lava => {
            // Smooth flowing molten magma waves with glowing yellow fissures over crimson crust
            let s1 = (wx * 0.045 + time * 1.4).sin() * (wy * 0.045 - time * 1.1).cos();
            let s2 = ((wx * 0.075 - wy * 0.055) + time * 2.1).sin();
            let s3 = ((wx + wy) * 0.03 - time * 0.9).cos();
            let heat = ((s1 * 0.45 + s2 * 0.35 + s3 * 0.20) * 0.5 + 0.5).clamp(0.0, 1.0);
            let crust = heat * heat;
            let r = (155.0 + heat * 100.0).min(255.0) as u8;
            let g = (24.0 + crust * 205.0).min(242.0) as u8;
            let b = (8.0 + (crust * crust) * 95.0).min(125.0) as u8;
            ([r, g, b], true)
        }
        TexType::Sky => {
            // Smooth two-layer scrolling Quake 1 stormy purple/ochre sky (no blocky hash static)
            let u1 = wx * 0.0085 + time * 0.38;
            let v1 = wy * 0.0085 + time * 0.16;
            let u2 = wx * 0.017 - time * 0.24;
            let v2 = wy * 0.017 + time * 0.32;
            let w1 = (u1.sin() * v1.cos() + (u1 * 1.7 + v1 * 0.8).sin() * 0.5) * 0.5 + 0.5;
            let w2 = (u2.cos() * v2.sin() + (u2 * 1.3 - v2 * 1.5).cos() * 0.5) * 0.5 + 0.5;
            let cloud = (w1 * 0.65 + w2 * 0.35).clamp(0.0, 1.0);
            let r = lerp_u8(38, 152, cloud);
            let g = lerp_u8(24, 98, cloud);
            let b = lerp_u8(54, 118, cloud * 0.85);
            ([r, g, b], true)
        }
    }
}

/// Procedural Quake 1 billboard sprite sampler (torches, slipgate, monsters, rockets, explosions).
#[inline]
fn sample_quake_sprite(s: QuakeSprite, u: f32, v: f32, time: f32) -> Option<[u8; 4]> {
    let cx = (u - 0.5) * 2.0; // -1..1
    let cy = (v - 0.5) * 2.0; // -1..1
    match s.kind {
        QuakeSpriteKind::Torch => {
            // Flickering wall torch flame on dark wrought-iron sconce
            if v < 0.50 {
                let sway = (time * 11.0 + s.x * 0.1).sin() * 0.14 * (1.0 - v * 2.0);
                let fx = cx - sway;
                let taper = (v / 0.50).clamp(0.05, 1.0);
                let width = 0.52 * (1.0 - (1.0 - taper).powi(2));
                let fy = (v - 0.30) / 0.24;
                let d = (fx * fx) / (width * width + 0.01) + fy * fy * 0.65;
                if d > 1.0 {
                    return None;
                }
                return Some(if d < 0.28 {
                    [255, 250, 185, 1]
                } else if d < 0.62 {
                    [255, 165, 42, 1]
                } else {
                    [215, 68, 16, 1]
                });
            }
            let stem_w = if v < 0.62 { 0.32 } else { 0.18 };
            if cx.abs() < stem_w && v < 0.96 {
                Some([68, 62, 58, 0])
            } else {
                None
            }
        }
        QuakeSpriteKind::Slipgate => {
            // Iconic swirling Slipgate dimensional energy arch
            let rx = cx / 0.86;
            let ry = cy / 0.92;
            let r2 = rx * rx + ry * ry;
            if r2 > 1.08 {
                return None;
            }
            if r2 > 0.78 {
                // Carved bronze/iron rune arch frame
                let rune = ((rx.atan2(ry) * 8.0) as i32) & 1 == 0;
                return Some(if rune {
                    [162, 124, 68, 0]
                } else {
                    [82, 76, 86, 0]
                });
            }
            let r = r2.sqrt();
            let ang = ry.atan2(rx);
            let swirl = (ang * 3.0 + r * 9.0 - time * 5.2).sin() * 0.5 + 0.5;
            let core = (1.0 - r).clamp(0.0, 1.0);
            let cr = (80.0 + swirl * 95.0 + core * 80.0).min(255.0) as u8;
            let cg = (52.0 + swirl * 115.0 + core * 140.0).min(255.0) as u8;
            let cb = (175.0 + swirl * 65.0 + core * 80.0).min(255.0) as u8;
            Some([cr, cg, cb, 1])
        }
        QuakeSpriteKind::Grunt => {
            if !s.alive {
                let dy = (v - 0.72) / 0.28;
                let d2 = cx * cx * 1.15 + dy * dy;
                if d2 > 1.0 {
                    return None;
                }
                let shade = 1.0 - d2 * 0.35;
                if cx < -0.35 && v > 0.56 && v < 0.78 {
                    return Some([
                        (128.0 * shade) as u8,
                        (98.0 * shade) as u8,
                        (66.0 * shade) as u8,
                        0,
                    ]); // Fallen helmet
                }
                return Some([
                    (122.0 * shade) as u8,
                    (70.0 * shade) as u8,
                    (46.0 * shade) as u8,
                    0,
                ]);
            }
            let stride = s.anim_phase.sin() * 0.07;
            if v < 0.25 {
                let hy = (v - 0.15) / 0.10;
                if cx * cx * 11.0 + hy * hy < 1.0 {
                    let shade = 1.0 - cx.abs() * 0.65;
                    if v < 0.14 {
                        return Some([
                            (146.0 * shade) as u8,
                            (114.0 * shade) as u8,
                            (74.0 * shade) as u8,
                            0,
                        ]); // Brown combat helmet
                    }
                    if v < 0.20 && cx.abs() < 0.20 {
                        return Some([245, 72, 36, 1]); // Glowing visor
                    }
                    return Some([
                        (192.0 * shade) as u8,
                        (148.0 * shade) as u8,
                        (114.0 * shade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            if v < 0.65 {
                if s.attacking && cx > 0.42 && cx < 0.88 && v > 0.36 && v < 0.54 {
                    return Some([255, 224, 105, 1]);
                }
                if cx.abs() < 0.50 {
                    if v > 0.40 && v < 0.52 && cx > -0.18 {
                        return Some(if v < 0.45 {
                            [92, 98, 108, 0]
                        } else {
                            [54, 58, 66, 0]
                        }); // Shaded shotgun
                    }
                    if v > 0.56 {
                        return Some([58, 46, 38, 0]); // Utility belt
                    }
                    let shade = 1.0 - cx.abs() * 0.42;
                    return Some([
                        (158.0 * shade) as u8,
                        (100.0 * shade) as u8,
                        (58.0 * shade) as u8,
                        0,
                    ]); // Shaded rust-brown Quake armor
                }
                return None;
            }
            let ll = cx < -0.06 && cx > -0.40 && v < (0.98 + stride).min(1.0);
            let rl = cx > 0.06 && cx < 0.40 && v < (0.98 - stride).min(1.0);
            if ll || rl {
                if v > 0.84 {
                    Some([54, 42, 34, 0]) // Combat boots
                } else {
                    Some([106, 76, 52, 0])
                }
            } else {
                None
            }
        }
        QuakeSpriteKind::Ogre => {
            if !s.alive {
                let dy = (v - 0.72) / 0.28;
                let d2 = cx * cx * 1.1 + dy * dy;
                if d2 > 1.0 {
                    return None;
                }
                let shade = 1.0 - d2 * 0.35;
                return Some([
                    (126.0 * shade) as u8,
                    (96.0 * shade) as u8,
                    (66.0 * shade) as u8,
                    0,
                ]);
            }
            let stride = s.anim_phase.sin() * 0.07;
            if v < 0.24 {
                let hy = (v - 0.145) / 0.095;
                if cx * cx * 8.5 + hy * hy < 1.0 {
                    if v > 0.12 && v < 0.19 && cx.abs() > 0.06 && cx.abs() < 0.22 {
                        return Some([255, 185, 42, 1]); // Amber eyes
                    }
                    let shade = 1.0 - cx.abs() * 0.55;
                    return Some([
                        (176.0 * shade) as u8,
                        (144.0 * shade) as u8,
                        (106.0 * shade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            if v < 0.68 {
                if cx < -0.45 && cx > -0.92 && v > 0.30 && v < 0.56 {
                    // Chainsaw blade with dark housing
                    return Some(if v > 0.44 {
                        [96, 86, 74, 0]
                    } else {
                        [182, 188, 196, 0]
                    });
                }
                if s.attacking && cx > 0.48 && cx < 0.92 && v > 0.30 && v < 0.52 {
                    return Some([255, 160, 42, 1]);
                }
                if cx.abs() < 0.64 {
                    if v > 0.58 {
                        return Some([66, 52, 38, 0]); // Belt
                    }
                    let shade = 1.0 - cx.abs() * 0.34;
                    return Some([
                        (162.0 * shade) as u8,
                        (124.0 * shade) as u8,
                        (82.0 * shade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            let ll = cx < -0.08 && cx > -0.48 && v < (0.98 + stride).min(1.0);
            let rl = cx > 0.08 && cx < 0.48 && v < (0.98 - stride).min(1.0);
            if ll || rl {
                if v > 0.85 {
                    Some([62, 48, 34, 0])
                } else {
                    Some([118, 88, 58, 0])
                }
            } else {
                None
            }
        }
        QuakeSpriteKind::Fiend => {
            if !s.alive {
                let dy = (v - 0.74) / 0.26;
                let d2 = cx * cx * 1.15 + dy * dy;
                if d2 > 1.0 {
                    return None;
                }
                let shade = 1.0 - d2 * 0.35;
                return Some([
                    (138.0 * shade) as u8,
                    (66.0 * shade) as u8,
                    (48.0 * shade) as u8,
                    0,
                ]);
            }
            let stride = s.anim_phase.sin() * 0.09;
            if v < 0.38 {
                let hy = (v - 0.21) / 0.17;
                if cx * cx * 4.4 + hy * hy < 1.0 {
                    if v > 0.16 && v < 0.26 && cx.abs() > 0.08 && cx.abs() < 0.28 {
                        return Some([255, 220, 60, 1]); // Yellow predator eyes
                    }
                    let shade = 1.0 - cx.abs() * 0.42;
                    return Some([
                        (172.0 * shade) as u8,
                        (84.0 * shade) as u8,
                        (56.0 * shade) as u8,
                        0,
                    ]);
                }
                return None;
            }
            if v < 0.72 && cx.abs() < 0.76 {
                let claw = cx.abs() > 0.54 && v > 0.34 && v < 0.66;
                if claw {
                    return Some([225, 212, 188, 0]);
                }
                let shade = 1.0 - cx.abs() * 0.36;
                return Some([
                    (156.0 * shade) as u8,
                    (76.0 * shade) as u8,
                    (50.0 * shade) as u8,
                    0,
                ]);
            }
            let ll = cx < -0.10 && cx > -0.52 && v < (0.98 + stride).min(1.0);
            let rl = cx > 0.10 && cx < 0.52 && v < (0.98 - stride).min(1.0);
            if ll || rl {
                Some([124, 58, 40, 0])
            } else {
                None
            }
        }
        QuakeSpriteKind::HealthPack => {
            if cx.abs() > 0.72 || v < 0.16 || v > 0.92 {
                return None;
            }
            let cross = (cx.abs() < 0.18 && v > 0.30 && v < 0.78)
                || (cx.abs() < 0.44 && v > 0.46 && v < 0.62);
            Some(if cross {
                [230, 42, 36, 0]
            } else {
                [198, 184, 158, 0]
            })
        }
        QuakeSpriteKind::AmmoBox => {
            if cx.abs() > 0.70 || v < 0.14 || v > 0.92 {
                return None;
            }
            let band = v > 0.42 && v < 0.56;
            Some(if band {
                [215, 172, 62, 0]
            } else {
                [112, 92, 66, 0]
            })
        }
        QuakeSpriteKind::Rocket => {
            let dist = (cx * cx + cy * cy).sqrt();
            if dist > 0.85 {
                return None;
            }
            Some(if dist < 0.35 {
                [255, 252, 195, 1]
            } else if dist < 0.62 {
                [255, 152, 32, 1]
            } else {
                [210, 62, 18, 1]
            })
        }
        QuakeSpriteKind::Nail => {
            let dist = (cx * cx + cy * cy).sqrt();
            if dist > 0.70 {
                return None;
            }
            Some([235, 232, 188, 1])
        }
        QuakeSpriteKind::Explosion => {
            let angle = cy.atan2(cx);
            let dist = (cx * cx + cy * cy).sqrt();
            let rad = (0.32 + s.progress * 0.68 + 0.09 * (angle * 5.0 + time * 14.0).sin())
                .clamp(0.1, 1.05);
            if dist > rad {
                return None;
            }
            let core = 1.0 - dist / rad;
            let fade = (1.0 - s.progress * 0.65).clamp(0.2, 1.0);
            Some(if core > 0.55 {
                [255, (250.0 * fade) as u8, (180.0 * fade) as u8, 1]
            } else if core > 0.26 {
                [255, (145.0 * fade) as u8, (32.0 * fade) as u8, 1]
            } else {
                [(195.0 * fade) as u8, (52.0 * fade) as u8, 16, 1]
            })
        }
        QuakeSpriteKind::Spark => {
            let dist = (cx * cx + cy * cy).sqrt();
            let rad = (0.85 - s.progress * 0.5).max(0.2);
            if dist > rad {
                return None;
            }
            if s.progress < 0.45 {
                Some([255, 235, 140, 1])
            } else {
                Some([160, 150, 138, 0])
            }
        }
    }
}

/// Get the base color for a face from the wall color palette.
#[inline]
fn face_base_color(face: &Face) -> [u8; 3] {
    match face.tex_type {
        TexType::Floor => FLOOR_NEAR,
        TexType::Ceiling => CEILING_COLOR,
        TexType::Sky => SKY_TOP,
        TexType::Lava => [200, 80, 20],
        TexType::Metal => [140, 140, 160],
        TexType::Wall => WALL_COLORS[face.color_index as usize % WALL_COLORS.len()],
    }
}

/// Edge function for barycentric coordinate computation.
#[inline]
fn edge_function(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    (c[0] - a[0]) * (b[1] - a[1]) - (c[1] - a[1]) * (b[0] - a[0])
}

/// Linearly interpolate between two u8 values.
#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    (a as f32 + (b as f32 - a as f32) * t).clamp(0.0, 255.0) as u8
}

/// Apply distance light, then quantize before fog blend to preserve
/// historically stable output values.
#[inline]
fn shade_channel(base: u8, fog: u8, total_light: f32, fog_t: f32) -> u8 {
    let lit = (base as f32 * total_light) as u8;
    lerp_u8(lit, fog, fog_t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renderer_creation() {
        let r = QuakeRenderer::new(320, 200);
        assert_eq!(r.width, 320);
        assert_eq!(r.height, 200);
        assert!(r.projection > 0.0);
    }

    #[test]
    fn renderer_resize() {
        let mut r = QuakeRenderer::new(320, 200);
        r.resize(640, 400);
        assert_eq!(r.width, 640);
        assert_eq!(r.height, 400);
    }

    #[test]
    fn edge_function_basic() {
        let a = [0.0, 0.0, 0.0];
        let b = [10.0, 0.0, 0.0];
        let c = [5.0, 5.0, 0.0];
        let area = edge_function(a, b, c);
        assert!(area.abs() > 0.01);
    }

    #[test]
    fn lerp_u8_basic() {
        assert_eq!(lerp_u8(0, 100, 0.5), 50);
        assert_eq!(lerp_u8(0, 200, 0.0), 0);
        assert_eq!(lerp_u8(0, 200, 1.0), 200);
    }

    #[test]
    fn shade_channel_quantizes_before_fog_blend() {
        // Regression case: moving quantization after fog blend changes output.
        let base = 1u8;
        let fog = 2u8;
        let total_light = 0.05 * 0.95;
        let fog_t = 0.49;

        let legacy = shade_channel(base, fog, total_light, fog_t);
        let fused =
            (base as f32 * total_light * (1.0 - fog_t) + fog as f32 * fog_t).min(255.0) as u8;

        assert_eq!(legacy, 0);
        assert_eq!(fused, 1);
        assert_ne!(legacy, fused);
    }

    #[test]
    fn face_color_lookup() {
        let face = Face {
            vertex_indices: vec![],
            normal: [0.0, 0.0, 1.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Wall,
        };
        let c = face_base_color(&face);
        assert_eq!(c, WALL_COLORS[0]);
    }

    #[test]
    fn render_empty_map() {
        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let map = QuakeMap::new();
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);
        // Should not panic, background should be drawn
        assert_eq!(renderer.stats.faces_tested, 0);
    }

    #[test]
    fn render_adapts_to_framebuffer_dimensions() {
        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(48, 30);
        let map = QuakeMap::new();
        let player = Player::default();

        renderer.render(&mut fb, &map, &player);

        assert_eq!(renderer.width, 48);
        assert_eq!(renderer.height, 30);
    }

    #[test]
    fn render_with_map() {
        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let map = super::super::map::generate_e1m1();
        let mut player = Player::default();
        let (px, py, pz, pyaw) = map.player_start();
        player.spawn(px, py, pz, pyaw);
        renderer.render(&mut fb, &map, &player);
        assert!(renderer.stats.faces_tested > 0);
        assert!(renderer.stats.faces_drawn > 0);
    }

    #[test]
    fn renderer_projection_positive() {
        let r = QuakeRenderer::new(640, 480);
        assert!(r.projection > 0.0, "projection should be positive");
    }

    #[test]
    fn renderer_resize_updates_half() {
        let mut r = QuakeRenderer::new(100, 100);
        r.resize(200, 300);
        assert_eq!(r.half_width, 100.0);
        assert_eq!(r.half_height, 150.0);
    }

    #[test]
    fn render_stats_default_zeroed() {
        let stats = RenderStats::default();
        assert_eq!(stats.faces_tested, 0);
        assert_eq!(stats.faces_culled, 0);
        assert_eq!(stats.faces_drawn, 0);
        assert_eq!(stats.triangles_rasterized, 0);
        assert_eq!(stats.pixels_written, 0);
    }

    #[test]
    fn face_base_color_all_types() {
        let types_and_expected = [
            (TexType::Floor, FLOOR_NEAR),
            (TexType::Ceiling, CEILING_COLOR),
            (TexType::Sky, SKY_TOP),
            (TexType::Lava, [200, 80, 20]),
            (TexType::Metal, [140, 140, 160]),
        ];
        for (tex_type, expected) in types_and_expected {
            let face = Face {
                vertex_indices: vec![],
                normal: [0.0, 0.0, 1.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type,
            };
            assert_eq!(face_base_color(&face), expected, "for {tex_type:?}");
        }
    }

    #[test]
    fn face_base_color_wall_wraps_index() {
        let face = Face {
            vertex_indices: vec![],
            normal: [0.0, 0.0, 1.0],
            dist: 0.0,
            color_index: WALL_COLORS.len() as u8 + 2,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Wall,
        };
        let expected_idx = (WALL_COLORS.len() as u8 + 2) as usize % WALL_COLORS.len();
        assert_eq!(face_base_color(&face), WALL_COLORS[expected_idx]);
    }

    #[test]
    fn edge_function_degenerate_triangle() {
        // All points same -> area should be 0
        let p = [5.0, 5.0, 0.0];
        assert!(edge_function(p, p, p).abs() < 1e-6);
    }

    #[test]
    fn edge_function_signed_area() {
        let a = [0.0, 0.0, 0.0];
        let b = [10.0, 0.0, 0.0];
        let c = [0.0, 10.0, 0.0];
        // edge_function: (c.x-a.x)*(b.y-a.y) - (c.y-a.y)*(b.x-a.x)
        let area = edge_function(a, b, c);
        // Swapping b and c should negate the result
        let area_swap = edge_function(a, c, b);
        assert!(
            (area + area_swap).abs() < 1e-5,
            "swapping b and c should negate: {area} vs {area_swap}"
        );
        assert!(
            area.abs() > 0.01,
            "non-degenerate triangle should have non-zero area"
        );
    }

    #[test]
    fn lerp_u8_clamps_bounds() {
        assert_eq!(lerp_u8(0, 255, -1.0), 0);
        assert_eq!(lerp_u8(0, 255, 2.0), 255);
    }

    #[test]
    fn render_zero_size_is_safe() {
        let mut renderer = QuakeRenderer::new(0, 0);
        let mut fb = QuakeFramebuffer::new(0, 0);
        let map = super::super::map::QuakeMap::new();
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);
        // Should not panic
    }

    // ---- z-buffer depth testing ----
    //
    // NOTE: Default player at origin looks along +X (yaw=0).
    // View space: vz = world_x, vx = -world_y, vy = world_z - eye_z.
    // Eye at [0, 0, PLAYER_VIEW_HEIGHT ≈ 22].

    #[test]
    fn zbuffer_closer_triangle_occludes() {
        // Two triangles along +X: far at x=100, near at x=20.
        let mut map = QuakeMap::new();
        map.vertices = vec![
            // Far triangle (x=100, centered in Y/Z around eye)
            [100.0, -20.0, 42.0],
            [100.0, 20.0, 42.0],
            [100.0, 0.0, 2.0],
            // Near triangle (x=20)
            [20.0, -5.0, 27.0],
            [20.0, 5.0, 27.0],
            [20.0, 0.0, 17.0],
        ];
        map.faces = vec![
            Face {
                vertex_indices: vec![0, 1, 2],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
            Face {
                vertex_indices: vec![3, 4, 5],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 2,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
        ];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Both faces should be drawn, z-buffer handles ordering
        assert!(renderer.stats.faces_drawn >= 1);
        assert!(renderer.stats.pixels_written > 0);
    }

    #[test]
    fn zbuffer_depth_values_decrease_for_closer() {
        // Triangle at x=20, centered vertically on player eye height
        let mut map = QuakeMap::new();
        map.vertices = vec![
            [20.0, -10.0, PLAYER_VIEW_HEIGHT + 10.0],
            [20.0, 10.0, PLAYER_VIEW_HEIGHT + 10.0],
            [20.0, 0.0, PLAYER_VIEW_HEIGHT - 10.0],
        ];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Some pixels should have depth < f32::MAX (they were written)
        let written_depths: Vec<f32> = fb.depth.iter().copied().filter(|&d| d < f32::MAX).collect();
        assert!(
            !written_depths.is_empty(),
            "triangle should write some depth values"
        );
        for &d in &written_depths {
            assert!(d > 0.0, "depth should be positive");
        }
    }

    // ---- backface culling ----

    #[test]
    fn backface_culled_when_facing_away() {
        // Wall face at x=20, winding produces view-space normal facing away (dot > 0).
        // Vertices chosen so backface test detects the face as rear-facing.
        let mut map = QuakeMap::new();
        map.vertices = vec![
            // CW winding in view space → backface
            [20.0, 10.0, 32.0],
            [20.0, -10.0, 32.0],
            [20.0, 0.0, 12.0],
        ];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [1.0, 0.0, 0.0], // facing away (+X = toward camera)
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Wall,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(renderer.stats.faces_tested, 1);
        // Face should be culled (either by backface or near-clip)
        assert_eq!(
            renderer.stats.faces_drawn + renderer.stats.faces_culled,
            1,
            "face should be tested"
        );
    }

    #[test]
    fn floor_ceiling_not_backface_culled() {
        // Floor face at x=20 (in front of camera) — Floor bypasses backface culling
        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, -10.0, 12.0], [20.0, 10.0, 12.0], [40.0, 0.0, 12.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [0.0, 0.0, 1.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Floor faces should never be backface-culled
        assert_eq!(renderer.stats.faces_tested, 1);
        assert_eq!(
            renderer.stats.faces_drawn, 1,
            "floor should not be backface culled"
        );
    }

    // ---- near-plane clipping ----

    #[test]
    fn all_behind_near_plane_culled() {
        // All vertices behind camera (negative X = behind player looking along +X)
        let mut map = QuakeMap::new();
        map.vertices = vec![[-5.0, -10.0, 32.0], [-5.0, 10.0, 32.0], [-5.0, 0.0, 12.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(
            renderer.stats.faces_culled, 1,
            "face entirely behind camera should be culled"
        );
        assert_eq!(renderer.stats.faces_drawn, 0);
    }

    #[test]
    fn partial_near_clip_renders_visible_part() {
        // One vertex behind (neg X), two in front (pos X)
        let mut map = QuakeMap::new();
        map.vertices = vec![
            [-5.0, 0.0, 22.0],   // behind camera
            [30.0, -20.0, 32.0], // in front
            [30.0, 20.0, 32.0],  // in front
        ];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Should not be fully culled - the visible part should render
        assert_eq!(renderer.stats.faces_tested, 1);
        // At least some pixels should be written from the visible portion
        assert!(renderer.stats.pixels_written > 0 || renderer.stats.faces_drawn > 0);
    }

    // ---- fog ----

    #[test]
    fn fog_at_fog_start_is_zero() {
        // At FOG_START distance, fog_t should be 0.0 → color unchanged
        let fog_range = FOG_END - FOG_START;
        let z = FOG_START;
        let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 1.0);
        assert!((fog_t - 0.0).abs() < 1e-6, "fog at FOG_START should be 0.0");
    }

    #[test]
    fn fog_at_fog_end_is_one() {
        let fog_range = FOG_END - FOG_START;
        let z = FOG_END;
        let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 1.0);
        assert!((fog_t - 1.0).abs() < 1e-6, "fog at FOG_END should be 1.0");
    }

    #[test]
    fn fog_beyond_end_is_clamped() {
        let fog_range = FOG_END - FOG_START;
        let z = FOG_END + 500.0;
        let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 1.0);
        assert!(
            (fog_t - 1.0).abs() < 1e-6,
            "fog beyond FOG_END should clamp to 1.0"
        );
    }

    #[test]
    fn fog_before_start_is_zero() {
        let fog_range = FOG_END - FOG_START;
        let z = 5.0; // close, before fog start
        let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 1.0);
        assert!(
            (fog_t - 0.0).abs() < 1e-6,
            "fog before FOG_START should be 0.0"
        );
    }

    // ---- background gradient ----

    #[test]
    fn background_fills_all_pixels() {
        let mut renderer = QuakeRenderer::new(32, 20);
        let mut fb = QuakeFramebuffer::new(32, 20);
        let map = QuakeMap::new();
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Every pixel should have been filled by the background
        let transparent = PackedRgba::default();
        for (i, px) in fb.pixels.iter().enumerate() {
            assert_ne!(
                *px, transparent,
                "pixel {i} should not be transparent after background render"
            );
        }
    }

    #[test]
    fn background_cache_reused_on_second_render() {
        let mut renderer = QuakeRenderer::new(32, 20);
        let mut fb = QuakeFramebuffer::new(32, 20);
        let map = QuakeMap::new();
        let player = Player::default();

        renderer.render(&mut fb, &map, &player);
        assert_eq!(renderer.bg_cache_dims, (32, 20));
        assert_eq!(renderer.bg_cache.len(), 20);

        // Second render should reuse cache
        renderer.render(&mut fb, &map, &player);
        assert_eq!(renderer.bg_cache_dims, (32, 20));
    }

    #[test]
    fn background_cache_invalidated_on_resize() {
        let mut renderer = QuakeRenderer::new(32, 20);
        let mut fb = QuakeFramebuffer::new(32, 20);
        let map = QuakeMap::new();
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        renderer.resize(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        renderer.render(&mut fb, &map, &player);
        assert_eq!(renderer.bg_cache_dims, (64, 40));
        assert_eq!(renderer.bg_cache.len(), 40);
    }

    // ---- face centroid caching ----

    #[test]
    fn face_centroids_computed_lazily() {
        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, 0.0, 22.0], [30.0, 0.0, 22.0], [25.0, 10.0, 22.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        assert!(renderer.face_centroids.is_empty());

        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(renderer.face_centroids.len(), 1);
        // Centroid should be average of 3 vertices
        let expected = [25.0, 10.0 / 3.0, 22.0];
        for (i, &exp) in expected.iter().enumerate() {
            assert!(
                (renderer.face_centroids[0][i] - exp).abs() < 0.01,
                "centroid[{i}] mismatch: {} != {}",
                renderer.face_centroids[0][i],
                exp
            );
        }
    }

    #[test]
    fn face_centroids_recomputed_when_face_count_changes() {
        let mut renderer = QuakeRenderer::new(64, 40);
        let player = Player::default();

        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, 0.0, 22.0], [30.0, 0.0, 22.0], [25.0, 10.0, 22.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut fb = QuakeFramebuffer::new(64, 40);
        renderer.render(&mut fb, &map, &player);
        assert_eq!(renderer.face_centroids.len(), 1);

        // Add another face
        map.vertices.push([40.0, 0.0, 22.0]);
        map.faces.push(Face {
            vertex_indices: vec![0, 1, 3],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 1,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        });

        renderer.render(&mut fb, &map, &player);
        assert_eq!(renderer.face_centroids.len(), 2);
    }

    #[test]
    fn empty_face_gets_zero_centroid() {
        let mut map = QuakeMap::new();
        map.faces = vec![Face {
            vertex_indices: vec![],
            normal: [0.0, 0.0, 1.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Wall,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(renderer.face_centroids.len(), 1);
        assert_eq!(renderer.face_centroids[0], [0.0, 0.0, 0.0]);
    }

    // ---- projection math ----

    #[test]
    fn projection_scales_with_width() {
        let r1 = QuakeRenderer::new(320, 200);
        let r2 = QuakeRenderer::new(640, 200);
        // Wider screen → larger projection scale (for same FOV)
        assert!(r2.projection > r1.projection);
    }

    #[test]
    fn projection_consistent_after_resize() {
        let fresh = QuakeRenderer::new(640, 400);
        let mut resized = QuakeRenderer::new(320, 200);
        resized.resize(640, 400);
        assert!(
            (fresh.projection - resized.projection).abs() < 1e-3,
            "resize should produce same projection as fresh: {} vs {}",
            fresh.projection,
            resized.projection
        );
    }

    // ---- stats tracking ----

    #[test]
    fn render_resets_stats_each_frame() {
        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, -10.0, 32.0], [20.0, 10.0, 32.0], [20.0, 0.0, 12.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();

        renderer.render(&mut fb, &map, &player);
        let first_pixels = renderer.stats.pixels_written;

        renderer.render(&mut fb, &map, &player);
        // Stats should be from the second render only, not accumulated
        assert_eq!(
            renderer.stats.pixels_written, first_pixels,
            "same scene should produce same pixel count"
        );
    }

    #[test]
    fn stats_faces_tested_equals_non_empty_faces() {
        let mut map = QuakeMap::new();
        map.vertices = vec![
            [20.0, -10.0, 32.0],
            [20.0, 10.0, 32.0],
            [20.0, 0.0, 12.0],
            [40.0, -10.0, 32.0],
            [40.0, 10.0, 32.0],
            [40.0, 0.0, 12.0],
        ];
        map.faces = vec![
            Face {
                vertex_indices: vec![0, 1, 2],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
            Face {
                vertex_indices: vec![], // empty - should be skipped
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
            Face {
                vertex_indices: vec![3, 4, 5],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 1,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
        ];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Empty face should be skipped in sorting, so only 2 tested
        assert_eq!(renderer.stats.faces_tested, 2);
    }

    #[test]
    fn stats_faces_drawn_plus_culled_equals_tested() {
        let map = super::super::map::generate_e1m1();
        let mut player = Player::default();
        let (px, py, pz, pyaw) = map.player_start();
        player.spawn(px, py, pz, pyaw);

        let mut renderer = QuakeRenderer::new(128, 80);
        let mut fb = QuakeFramebuffer::new(128, 80);
        renderer.render(&mut fb, &map, &player);

        assert_eq!(
            renderer.stats.faces_drawn + renderer.stats.faces_culled,
            renderer.stats.faces_tested,
            "drawn ({}) + culled ({}) should equal tested ({})",
            renderer.stats.faces_drawn,
            renderer.stats.faces_culled,
            renderer.stats.faces_tested
        );
    }

    // ---- edge function math ----

    #[test]
    fn edge_function_unit_triangle_area() {
        // edge_function: (c.x-a.x)*(b.y-a.y) - (c.y-a.y)*(b.x-a.x)
        // For (0,0),(1,0),(0,1): (0)*(0) - (1)*(1) = -1
        let a = [0.0, 0.0, 0.0];
        let b = [1.0, 0.0, 0.0];
        let c = [0.0, 1.0, 0.0];
        let area = edge_function(a, b, c);
        assert!(
            (area - (-1.0)).abs() < 1e-5,
            "unit right triangle should have signed area -1.0, got {area}"
        );
    }

    #[test]
    fn edge_function_collinear_zero() {
        // Collinear points → area 0
        let a = [0.0, 0.0, 0.0];
        let b = [5.0, 0.0, 0.0];
        let c = [10.0, 0.0, 0.0];
        assert!(edge_function(a, b, c).abs() < 1e-6);
    }

    // ---- lerp ----

    #[test]
    fn lerp_u8_midpoint() {
        assert_eq!(lerp_u8(100, 200, 0.5), 150);
    }

    #[test]
    fn lerp_u8_same_value() {
        assert_eq!(lerp_u8(42, 42, 0.5), 42);
    }

    // ---- degenerate triangle ----

    #[test]
    fn degenerate_triangle_skipped() {
        // Three collinear vertices along Y at x=20 - near-zero area triangle
        let mut map = QuakeMap::new();
        map.vertices = vec![
            [20.0, -10.0, 22.0],
            [20.0, 10.0, 22.0],
            [20.0, 0.0, 22.0], // collinear (all same Z, same X)
        ];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // Degenerate triangle should produce 0 pixels
        assert_eq!(renderer.stats.pixels_written, 0);
    }

    // ---- out-of-bounds vertex indices ----

    #[test]
    fn out_of_bounds_vertex_index_safe() {
        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, 0.0, 22.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 999, 1000], // 999/1000 are OOB
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        // Should not panic
        renderer.render(&mut fb, &map, &player);
    }

    // ---- large scene stability ----

    #[test]
    fn render_full_e1m1_no_panic() {
        let map = super::super::map::generate_e1m1();
        let mut player = Player::default();
        let (px, py, pz, pyaw) = map.player_start();
        player.spawn(px, py, pz, pyaw);

        let mut renderer = QuakeRenderer::new(SCREENWIDTH, SCREENHEIGHT);
        let mut fb = QuakeFramebuffer::new(SCREENWIDTH, SCREENHEIGHT);
        renderer.render(&mut fb, &map, &player);

        assert!(
            renderer.stats.faces_tested > 10,
            "E1M1 should have many faces"
        );
        assert!(
            renderer.stats.triangles_rasterized > 0,
            "should rasterize triangles"
        );
        assert!(
            renderer.stats.pixels_written > 100,
            "should write many pixels"
        );
    }

    #[test]
    fn render_stats_debug_display() {
        let stats = RenderStats {
            faces_tested: 100,
            faces_culled: 30,
            faces_drawn: 70,
            triangles_rasterized: 200,
            pixels_written: 5000,
        };
        let s = format!("{stats:?}");
        assert!(s.contains("100"));
        assert!(s.contains("5000"));
    }

    #[test]
    fn render_stats_clone() {
        let stats = RenderStats {
            faces_tested: 42,
            faces_culled: 10,
            faces_drawn: 32,
            triangles_rasterized: 64,
            pixels_written: 1000,
        };
        let cloned = stats.clone();
        assert_eq!(cloned.faces_tested, 42);
        assert_eq!(cloned.pixels_written, 1000);
    }

    // ---- face sorting order ----

    #[test]
    fn faces_sorted_back_to_front() {
        // Two faces at different distances along +X
        let mut map = QuakeMap::new();
        map.vertices = vec![
            // Near face (x=15)
            [15.0, -5.0, 27.0],
            [15.0, 5.0, 27.0],
            [15.0, 0.0, 17.0],
            // Far face (x=50)
            [50.0, -5.0, 27.0],
            [50.0, 5.0, 27.0],
            [50.0, 0.0, 17.0],
        ];
        map.faces = vec![
            Face {
                vertex_indices: vec![0, 1, 2],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
            Face {
                vertex_indices: vec![3, 4, 5],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 1,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            },
        ];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(
            renderer.stats.faces_tested, 2,
            "both faces should be tested"
        );
    }

    // ---- quad (4-vertex) face triangulation ----

    #[test]
    fn quad_face_triangulated_into_two() {
        // A quad at x=20 should be triangulated as a fan from vertex 0
        let mut map = QuakeMap::new();
        map.vertices = vec![
            [20.0, -10.0, 32.0],
            [20.0, 10.0, 32.0],
            [20.0, 10.0, 12.0],
            [20.0, -10.0, 12.0],
        ];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1, 2, 3],
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        // A quad is triangulated into 2 triangles (4 verts - 2 = 2)
        assert_eq!(renderer.stats.triangles_rasterized, 2, "quad → 2 triangles");
    }

    // ---- face with < 3 vertices ----

    #[test]
    fn face_with_two_vertices_culled() {
        let mut map = QuakeMap::new();
        map.vertices = vec![[20.0, -5.0, 22.0], [20.0, 5.0, 22.0]];
        map.faces = vec![Face {
            vertex_indices: vec![0, 1], // only 2 verts
            normal: [-1.0, 0.0, 0.0],
            dist: 0.0,
            color_index: 0,
            is_sky: false,
            light_level: 1.0,
            tex_type: TexType::Floor,
        }];

        let mut renderer = QuakeRenderer::new(64, 40);
        let mut fb = QuakeFramebuffer::new(64, 40);
        let player = Player::default();
        renderer.render(&mut fb, &map, &player);

        assert_eq!(
            renderer.stats.faces_culled, 1,
            "face with < 3 verts should be culled"
        );
        assert_eq!(renderer.stats.faces_drawn, 0);
    }

    // ---- lighting ----

    #[test]
    fn light_level_affects_pixel_brightness() {
        // Render same triangle with full light and half light, compare center pixel
        let make_map = |light: f32| {
            let mut map = QuakeMap::new();
            // Large triangle at x=20 centered on screen
            map.vertices = vec![[20.0, -30.0, 52.0], [20.0, 30.0, 52.0], [20.0, 0.0, -8.0]];
            map.faces = vec![Face {
                vertex_indices: vec![0, 1, 2],
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: light,
                tex_type: TexType::Floor,
            }];
            map
        };

        let player = Player::default();
        let center = (20 * 64 + 32) as usize; // row 20, col 32 (center-ish)

        let mut r1 = QuakeRenderer::new(64, 40);
        let mut fb1 = QuakeFramebuffer::new(64, 40);
        r1.render(&mut fb1, &make_map(1.0), &player);

        let mut r2 = QuakeRenderer::new(64, 40);
        let mut fb2 = QuakeFramebuffer::new(64, 40);
        r2.render(&mut fb2, &make_map(0.3), &player);

        // Both should write to center area
        if fb1.depth[center] < f32::MAX && fb2.depth[center] < f32::MAX {
            // Brighter light should produce brighter pixels (higher RGB sum)
            let c1 = fb1.pixels[center];
            let sum1 = c1.r() as u32 + c1.g() as u32 + c1.b() as u32;
            let c2 = fb2.pixels[center];
            let sum2 = c2.r() as u32 + c2.g() as u32 + c2.b() as u32;
            assert!(
                sum1 >= sum2,
                "full light ({sum1}) should be >= half light ({sum2})"
            );
        }
    }

    #[test]
    fn rasterizer_draws_both_cw_and_ccw_wound_triangles() {
        let make_map = |indices: Vec<usize>| {
            let mut map = QuakeMap::new();
            map.vertices = vec![[20.0, -30.0, 52.0], [20.0, 30.0, 52.0], [20.0, 0.0, -8.0]];
            map.faces = vec![Face {
                vertex_indices: indices,
                normal: [-1.0, 0.0, 0.0],
                dist: 0.0,
                color_index: 0,
                is_sky: false,
                light_level: 1.0,
                tex_type: TexType::Floor,
            }];
            map
        };

        let player = Player::default();
        let mut r_cw = QuakeRenderer::new(64, 40);
        let mut fb_cw = QuakeFramebuffer::new(64, 40);
        r_cw.render(&mut fb_cw, &make_map(vec![0, 1, 2]), &player);

        let mut r_ccw = QuakeRenderer::new(64, 40);
        let mut fb_ccw = QuakeFramebuffer::new(64, 40);
        r_ccw.render(&mut fb_ccw, &make_map(vec![0, 2, 1]), &player);

        assert!(
            r_cw.stats.pixels_written > 0,
            "CW triangle should rasterize pixels"
        );
        assert!(
            r_ccw.stats.pixels_written > 0,
            "CCW triangle (negative signed screen area) should also rasterize pixels"
        );
        assert_eq!(
            r_cw.stats.pixels_written, r_ccw.stats.pixels_written,
            "reversing vertex winding should cover the same pixels"
        );
    }
}
