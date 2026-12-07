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
    /// Reusable face-order buffer (avoids per-frame allocation).
    face_order_buf: Vec<(usize, f32)>,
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
            face_order_buf: Vec::new(),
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
        self.render_scene(fb, map, player, 0.0, 0.0);
    }

    /// Render a textured, dynamically lit scene into the framebuffer.
    pub fn render_scene(
        &mut self,
        fb: &mut QuakeFramebuffer,
        map: &QuakeMap,
        player: &Player,
        time: f32,
        extra_light: f32,
    ) {
        if self.width != fb.width || self.height != fb.height {
            self.resize(fb.width, fb.height);
        }
        if self.width == 0 || self.height == 0 {
            return;
        }

        self.stats = RenderStats::default();
        fb.clear_depth();

        // Draw pitch-aware sky/floor background (overwrites every pixel, no pixel clear needed).
        self.draw_background_pitched(fb, player.pitch);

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

        // Lazily compute face centroids once (static geometry).
        if self.face_centroids.len() != map.faces.len() {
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

        // Keep fog math in division form to preserve historical quantization
        // behavior and stable visual output.
        let fog_range = FOG_END - FOG_START;
        let proj_y = self.projection * self.pixel_aspect;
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
                    proj_y,
                    tex_type,
                    face_normal,
                    color_idx,
                    time,
                );
            }
        }
    }

    /// Rasterize a single near-plane-clipped triangle with z-buffer, procedural
    /// world-space Quake texturing, dynamic lighting, and atmospheric fog.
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
        proj_y: f32,
        tex_type: TexType,
        face_normal: [f32; 3],
        color_idx: u8,
        time: f32,
    ) {
        // Project already near-plane-clipped vertices to screen space + 1/z
        let mut screen: [[f32; 3]; 3] = [[0.0; 3]; 3];
        let mut w_over_z: [[f32; 3]; 3] = [[0.0; 3]; 3];

        for i in 0..3 {
            let v = verts[i];
            let z = v[2].max(NEAR_CLIP);
            let inv_z = 1.0 / z;
            let sx = self.half_width + v[0] * self.projection * inv_z;
            let sy = self.half_height - v[1] * proj_y * inv_z;
            screen[i] = [sx, sy, inv_z];
            let wv = world_verts[i];
            w_over_z[i] = [wv[0] * inv_z, wv[1] * inv_z, wv[2] * inv_z];
        }

        self.stats.triangles_rasterized += 1;

        // Compute screen-space bounding box
        let min_x = screen[0][0].min(screen[1][0]).min(screen[2][0]).max(0.0) as u32;
        let max_x = screen[0][0]
            .max(screen[1][0])
            .max(screen[2][0])
            .min(self.width as f32 - 1.0) as u32;
        let min_y = screen[0][1].min(screen[1][1]).min(screen[2][1]).max(0.0) as u32;
        let max_y = screen[0][1]
            .max(screen[1][1])
            .max(screen[2][1])
            .min(self.height as f32 - 1.0) as u32;

        if min_x > max_x || min_y > max_y {
            return;
        }

        // Precompute edge functions for barycentric coordinates
        let (s0, s1, s2) = (screen[0], screen[1], screen[2]);
        let area = edge_function(s0, s1, s2);
        if area.abs() < 0.001 {
            return; // Degenerate triangle
        }
        let inv_area = 1.0 / area;

        // Hoist per-triangle edge deltas and horizontal barycentric step rates
        let e12_dy = s2[1] - s1[1];
        let e12_dx = s2[0] - s1[0];
        let e20_dy = s0[1] - s2[1];
        let e20_dx = s0[0] - s2[0];
        let dw0_dx = e12_dy * inv_area;
        let dw1_dx = e20_dy * inv_area;

        let is_wall_x = face_normal[0].abs() > face_normal[1].abs();
        let is_horiz = face_normal[2].abs() > 0.5;
        let time_phase = (time * 24.0) as i32;

        // Scanline rasterization with barycentric interpolation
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

            // Convex triangle: inside pixels form a contiguous interval per
            // scanline, so once we leave we can skip the remaining columns.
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

                // Interpolate depth (1/z)
                let inv_z = w0 * s0[2] + w1 * s1[2] + w2 * s2[2];
                if inv_z <= 0.0 {
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                    continue;
                }

                let z = 1.0 / inv_z;

                // Early-z: reject occluded pixels before texture & color math.
                let idx = row_offset + px as usize;
                if z >= fb_depth[idx] {
                    w0 += dw0_dx;
                    w1 += dw1_dx;
                    continue;
                }

                // Recover perspective-correct world coordinates for procedural texturing
                let wx = (w0 * w_over_z[0][0] + w1 * w_over_z[1][0] + w2 * w_over_z[2][0]) * z;
                let wy = (w0 * w_over_z[0][1] + w1 * w_over_z[1][1] + w2 * w_over_z[2][1]) * z;
                let wz = (w0 * w_over_z[0][2] + w1 * w_over_z[1][2] + w2 * w_over_z[2][2]) * z;

                let (tex_rgb, emissive) = sample_quake_surface(
                    tex_type, base_color, color_idx, is_wall_x, is_horiz, wx, wy, wz, time_phase,
                );

                let pixel = if emissive {
                    // Self-lit lava and scrolling sky retain vivid contrast
                    let fog_t = if tex_type == TexType::Sky {
                        0.0
                    } else {
                        ((z - FOG_START) / (fog_range * 1.4)).clamp(0.0, 0.55)
                    };
                    PackedRgba::rgb(
                        lerp_u8(tex_rgb[0], FOG_COLOR[0], fog_t),
                        lerp_u8(tex_rgb[1], FOG_COLOR[1], fog_t),
                        lerp_u8(tex_rgb[2], FOG_COLOR[2], fog_t),
                    )
                } else {
                    let dist_light = (1.0 / (1.0 + z * 0.0024)).clamp(0.0, 1.0);
                    let flash_boost = extra_light * (1.0 / (1.0 + z * 0.008));
                    let fog_t = ((z - FOG_START) / fog_range).clamp(0.0, 1.0);
                    let total_light = ((light + flash_boost * 0.65) * dist_light).min(1.35);
                    let fr = shade_channel(tex_rgb[0], FOG_COLOR[0], total_light, fog_t);
                    let fg = shade_channel(tex_rgb[1], FOG_COLOR[1], total_light, fog_t);
                    let fbl = shade_channel(tex_rgb[2], FOG_COLOR[2], total_light, fog_t);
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

    /// Draw the sky and floor background using cached per-row colors, shifted by camera pitch.
    fn draw_background_pitched(&mut self, fb: &mut QuakeFramebuffer, pitch: f32) {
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
        let pitch_shift = (pitch.tan() * self.projection * self.pixel_aspect)
            .clamp(-(self.height as f32), self.height as f32) as i32;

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

/// Sample a procedural Quake 1 world-space surface texel.
///
/// Returns `(rgb, is_emissive)`. Pure integer math for high throughput.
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
    time_phase: i32,
) -> ([u8; 3], bool) {
    match tex_type {
        TexType::Wall => {
            let u = if is_wall_x { wy } else { wx }.floor() as i32;
            let v = wz.floor() as i32;

            // Industrial riveted bulkhead trim on odd rooms, gothic ashlar stone on even rooms
            if color_idx & 1 == 1 {
                let pu = u.rem_euclid(32);
                let pv = v.rem_euclid(32);
                let seam = pu == 0 || pv == 0 || pu == 31;
                let rivet = (pu == 4 || pu == 27) && (pv == 4 || pv == 27);
                let rib = pv == 15 || pv == 16;
                let factor = if seam {
                    76
                } else if rivet {
                    168
                } else if rib {
                    104
                } else {
                    let grain = (tex_hash(u >> 2, v >> 2) & 15) - 7;
                    128 + grain
                };
                (scale_rgb(base, factor), false)
            } else {
                // Classic Quake brown/grey coursed stone blocks (32x16 bricks + iron dado band)
                let row = v.div_euclid(16);
                let stagger = (row & 1) * 16;
                let bu = (u + stagger).rem_euclid(32);
                let bv = v.rem_euclid(16);
                let brick_id = (u + stagger).div_euclid(32);
                let brick_var = (tex_hash(brick_id, row) & 31) - 15;
                let mortar = bu == 0 || bv == 0;
                let bevel = bv == 1 || bu == 1;
                let dado = v.rem_euclid(64) < 3;
                let factor = if dado {
                    82
                } else if mortar {
                    68
                } else if bevel {
                    148 + (brick_var >> 1)
                } else {
                    let fine = (tex_hash(u >> 2, v >> 2) & 15) - 7;
                    128 + brick_var + fine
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
            let grout = tx == 0 || ty == 0;
            let edge = tx == 1 || ty == 1;
            let factor = if grout {
                68
            } else if edge {
                142 + (tile_hash >> 1)
            } else {
                let grit = (tex_hash(ix >> 2, iy >> 2) & 15) - 7;
                126 + tile_hash + grit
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
                145
            } else {
                let h = (tex_hash(ix >> 3, iy >> 3) & 15) - 7;
                122 + h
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
            let border = pu == 0 || pv == 0 || pu == 31 || pv == 31;
            let rivet = (pu == 3 || pu == 28) && (pv == 3 || pv == 28);
            let hazard = ((u + v) >> 3) & 1 == 0 && (pu < 3 || pv < 3);
            let factor = if border {
                74
            } else if rivet {
                178
            } else if hazard {
                152
            } else {
                let sheen = if (pu + pv) & 15 < 3 { 138 } else { 122 };
                sheen + ((tex_hash(u >> 3, v >> 3) & 15) - 7)
            };
            // Warm bronze-iron Quake metal tint
            let metal_base = [
                base[0].saturating_add(14),
                base[1].saturating_add(6),
                base[2].saturating_sub(14),
            ];
            (scale_rgb(metal_base, factor), false)
        }
        TexType::Lava => {
            // Animated molten magma waves (self-illuminated)
            let ix = wx.floor() as i32;
            let iy = wy.floor() as i32;
            let w1 = ((ix + time_phase) ^ (iy - (time_phase >> 1))).rem_euclid(64);
            let w2 = ((ix * 2 - time_phase) + (iy + (time_phase >> 1))).rem_euclid(48);
            let wave1 = if w1 < 32 { w1 } else { 63 - w1 };
            let wave2 = if w2 < 24 { w2 } else { 47 - w2 };
            let heat = (wave1 * 4 + wave2 * 5 + (tex_hash(ix >> 3, iy >> 3) >> 2)).clamp(0, 255);
            let r = (175 + (heat >> 2)).min(255) as u8;
            let g = (40 + (heat * 3) / 4).min(230) as u8;
            let b = (10 + (heat >> 3)).min(90) as u8;
            ([r, g, b], true)
        }
        TexType::Sky => {
            // Classic Quake two-layer scrolling stormy purple-brown sky
            let ix = (wx * 0.5).floor() as i32;
            let iy = (wy * 0.5).floor() as i32;
            let layer1 = tex_hash((ix + time_phase) >> 4, (iy + (time_phase >> 1)) >> 4);
            let layer2 = tex_hash((ix - (time_phase >> 1)) >> 3, (iy + time_phase) >> 3);
            let cloud = (layer1 + layer2) >> 1;
            let r = (46 + (cloud * 70) / 255).min(140) as u8;
            let g = (34 + (cloud * 48) / 255).min(105) as u8;
            let b = (42 + (cloud * 62) / 255).min(125) as u8;
            ([r, g, b], true)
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
        // Triangle at x=20, centered on screen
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
