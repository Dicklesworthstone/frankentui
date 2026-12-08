//! Quake map representation and procedural level generator.
//!
//! Provides both BSP file loading and a procedural map generator for the
//! Quake E1M1-style demo level. The procedural generator creates rooms,
//! corridors, ramps, and platforms with proper collision geometry.

use super::constants::*;

/// A face (polygon) in the map.
#[derive(Debug, Clone)]
pub struct Face {
    /// Indices into the vertex array forming this polygon.
    pub vertex_indices: Vec<usize>,
    /// Face normal.
    pub normal: [f32; 3],
    /// Distance from origin along normal.
    pub dist: f32,
    /// Surface color index (into WALL_COLORS).
    pub color_index: u8,
    /// Whether this is a sky surface.
    pub is_sky: bool,
    /// Light level (0.0-1.0).
    pub light_level: f32,
    /// Texture type for pattern generation.
    pub tex_type: TexType,
}

/// Texture type for procedural texturing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexType {
    Floor,
    Ceiling,
    Wall,
    Sky,
    Metal,
    Lava,
}

/// A wall segment for collision detection (2D).
#[derive(Debug, Clone, Copy)]
pub struct WallSeg {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    pub floor_z: f32,
    pub ceil_z: f32,
}

/// A room in the procedural map.
#[derive(Debug, Clone)]
pub struct Room {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub floor_z: f32,
    pub ceil_z: f32,
    pub light: f32,
}

/// The Quake map containing all geometry for rendering and collision.
#[derive(Debug, Clone)]
pub struct QuakeMap {
    /// 3D vertices.
    pub vertices: Vec<[f32; 3]>,
    /// Faces (polygons).
    pub faces: Vec<Face>,
    /// Wall segments for collision.
    pub walls: Vec<WallSeg>,
    /// Rooms for floor/ceiling height queries.
    pub rooms: Vec<Room>,
    /// Player start position.
    pub player_start: [f32; 4], // x, y, z, angle
}

impl Default for QuakeMap {
    fn default() -> Self {
        Self {
            vertices: Vec::new(),
            faces: Vec::new(),
            walls: Vec::new(),
            rooms: Vec::new(),
            player_start: [0.0, 0.0, 0.0, 0.0],
        }
    }
}

impl QuakeMap {
    /// Create an empty map.
    pub fn new() -> Self {
        Self::default()
    }

    /// Get floor height at a 2D position by finding which room contains it.
    ///
    /// When multiple rooms overlap (e.g. a platform inside a hub), returns the
    /// highest floor — the surface the player would actually stand on.
    pub fn floor_height_at(&self, x: f32, y: f32) -> f32 {
        let mut best = None;
        for room in &self.rooms {
            if x >= room.x && x <= room.x + room.width && y >= room.y && y <= room.y + room.height {
                best = Some(match best {
                    Some(prev) => f32::max(prev, room.floor_z),
                    None => room.floor_z,
                });
            }
        }
        best.unwrap_or_else(|| {
            // Default: lowest floor
            self.rooms
                .iter()
                .map(|r| r.floor_z)
                .fold(f32::MAX, f32::min)
        })
    }

    /// Get ceiling height at a 2D position.
    ///
    /// When multiple rooms overlap, returns the lowest ceiling — the surface
    /// that would actually block the player's head.
    pub fn ceiling_height_at(&self, x: f32, y: f32) -> f32 {
        let mut best = None;
        for room in &self.rooms {
            if x >= room.x && x <= room.x + room.width && y >= room.y && y <= room.y + room.height {
                best = Some(match best {
                    Some(prev) => f32::min(prev, room.ceil_z),
                    None => room.ceil_z,
                });
            }
        }
        best.unwrap_or(1000.0)
    }

    /// Check if a point (with radius) is inside solid geometry.
    ///
    /// Only checks walls whose vertical extent overlaps the player's Z range.
    /// This prevents collisions with walls that are above or below the player
    /// (e.g. step edges of platforms the player is standing on top of).
    pub fn point_in_solid(&self, x: f32, y: f32, z: f32, radius: f32) -> bool {
        // Player occupies roughly z..z+PLAYER_HEIGHT; a wall blocks if its
        // vertical extent overlaps that range.
        let player_top = z + super::constants::PLAYER_HEIGHT;
        for wall in &self.walls {
            if wall.ceil_z <= z || wall.floor_z >= player_top {
                // Wall is entirely above or below the player — skip.
                continue;
            }
            if circle_intersects_segment(x, y, radius, wall.x1, wall.y1, wall.x2, wall.y2) {
                return true;
            }
        }
        false
    }

    /// Get the floor height the player is standing on, considering their Z.
    ///
    /// Returns the highest floor_z among overlapping rooms where the floor is
    /// at or below the player (within step-up tolerance). Falls back to
    /// the lowest matching floor if the player is below all floors (recovery).
    pub fn supportive_floor_at(&self, x: f32, y: f32, z: f32) -> f32 {
        // Use STEPSIZE as the upward tolerance so the ground check never snaps
        // the player higher than try_move's step-up limit would allow.
        // Floors below the player are always included (the <= check is trivially
        // true), and the `lowest_match` fallback handles fast-fall overshoot.
        let fall_tolerance = super::constants::STEPSIZE;
        let mut best: Option<f32> = None;
        let mut lowest_match: Option<f32> = None;
        for room in &self.rooms {
            if x >= room.x && x <= room.x + room.width && y >= room.y && y <= room.y + room.height {
                lowest_match = Some(match lowest_match {
                    Some(prev) => f32::min(prev, room.floor_z),
                    None => room.floor_z,
                });
                if room.floor_z <= z + fall_tolerance {
                    best = Some(match best {
                        Some(prev) => f32::max(prev, room.floor_z),
                        None => room.floor_z,
                    });
                }
            }
        }
        best.or(lowest_match).unwrap_or_else(|| {
            self.rooms
                .iter()
                .map(|r| r.floor_z)
                .fold(f32::MAX, f32::min)
        })
    }

    /// Get the player start position and angle.
    pub fn player_start(&self) -> (f32, f32, f32, f32) {
        (
            self.player_start[0],
            self.player_start[1],
            self.player_start[2],
            self.player_start[3],
        )
    }

    /// Return `true` if `(x, y, z)` rests on a molten lava floor face.
    pub fn is_lava_at(&self, x: f32, y: f32, z: f32) -> bool {
        for face in &self.faces {
            if face.tex_type != TexType::Lava || face.vertex_indices.len() < 3 {
                continue;
            }
            let fz = face.dist;
            if (z - fz).abs() > 8.0 {
                continue;
            }
            let (mut min_x, mut min_y) = (f32::MAX, f32::MAX);
            let (mut max_x, mut max_y) = (f32::MIN, f32::MIN);
            for &vi in &face.vertex_indices {
                if let Some(v) = self.vertices.get(vi) {
                    min_x = min_x.min(v[0]);
                    min_y = min_y.min(v[1]);
                    max_x = max_x.max(v[0]);
                    max_y = max_y.max(v[1]);
                }
            }
            if x >= min_x && x <= max_x && y >= min_y && y <= max_y {
                return true;
            }
        }
        false
    }

    /// 3D raycast against wall segments and exact polygon faces (walls, steps,
    /// platforms, floors, and ceilings); returns closest hit distance in `(0.5, max_dist]`.
    pub fn raycast(&self, origin: [f32; 3], dir: [f32; 3], max_dist: f32) -> f32 {
        let mut best = max_dist;
        // 1. Test against vertical collision wall segments (covers synthetic maps without faces)
        let dx = dir[0];
        let dy = dir[1];
        for w in &self.walls {
            let sx = w.x2 - w.x1;
            let sy = w.y2 - w.y1;
            let denom = dx * sy - dy * sx;
            if denom.abs() < 1e-6 {
                continue;
            }
            let qpx = w.x1 - origin[0];
            let qpy = w.y1 - origin[1];
            let t = (qpx * sy - qpy * sx) / denom;
            let u = (qpx * dy - qpy * dx) / denom;
            if t > 0.5 && t < best && (0.0..=1.0).contains(&u) {
                let rz = origin[2] + dir[2] * t;
                if rz >= w.floor_z && rz <= w.ceil_z {
                    best = t;
                }
            }
        }

        // 2. Exact analytic ray-vs-polygon test against every map face (handles horizontal
        // step risers, raised platforms, floors, and ceilings with zero step-march tunneling).
        for face in &self.faces {
            if face.vertex_indices.len() < 3 {
                continue;
            }
            let i0 = face.vertex_indices[0];
            if i0 >= self.vertices.len() {
                continue;
            }
            let v0 = self.vertices[i0];
            for tri in 1..(face.vertex_indices.len() - 1) {
                let i1 = face.vertex_indices[tri];
                let i2 = face.vertex_indices[tri + 1];
                if i1 >= self.vertices.len() || i2 >= self.vertices.len() {
                    continue;
                }
                let v1 = self.vertices[i1];
                let v2 = self.vertices[i2];
                // Möller–Trumbore (double-sided) ray-triangle intersection
                let e1 = [v1[0] - v0[0], v1[1] - v0[1], v1[2] - v0[2]];
                let e2 = [v2[0] - v0[0], v2[1] - v0[1], v2[2] - v0[2]];
                let pvec = [
                    dir[1] * e2[2] - dir[2] * e2[1],
                    dir[2] * e2[0] - dir[0] * e2[2],
                    dir[0] * e2[1] - dir[1] * e2[0],
                ];
                let det = e1[0] * pvec[0] + e1[1] * pvec[1] + e1[2] * pvec[2];
                if det.abs() < 1e-6 {
                    continue;
                }
                let inv_det = 1.0 / det;
                let tvec = [origin[0] - v0[0], origin[1] - v0[1], origin[2] - v0[2]];
                let u = (tvec[0] * pvec[0] + tvec[1] * pvec[1] + tvec[2] * pvec[2]) * inv_det;
                if !(-1e-4..=1.0001).contains(&u) {
                    continue;
                }
                let qvec = [
                    tvec[1] * e1[2] - tvec[2] * e1[1],
                    tvec[2] * e1[0] - tvec[0] * e1[2],
                    tvec[0] * e1[1] - tvec[1] * e1[0],
                ];
                let v = (dir[0] * qvec[0] + dir[1] * qvec[1] + dir[2] * qvec[2]) * inv_det;
                if v < -1e-4 || u + v > 1.0001 {
                    continue;
                }
                let t = (e2[0] * qvec[0] + e2[1] * qvec[1] + e2[2] * qvec[2]) * inv_det;
                if t > 0.5 && t < best {
                    best = t;
                }
            }
        }

        // 3. Fallback for synthetic maps with rooms but no faces
        if self.faces.is_empty() && !self.rooms.is_empty() && dir[2].abs() > 1e-4 {
            let step_len = (best / 64.0).clamp(2.0, 12.0);
            let mut d = step_len;
            while d < best {
                let px = origin[0] + dir[0] * d;
                let py = origin[1] + dir[1] * d;
                let pz = origin[2] + dir[2] * d;
                let fz = self.supportive_floor_at(px, py, pz);
                let cz = self.ceiling_height_at(px, py);
                if pz <= fz || pz >= cz {
                    best = d;
                    break;
                }
                d += step_len;
            }
        }

        best
    }
}

/// Circle-segment intersection test for collision detection.
fn circle_intersects_segment(cx: f32, cy: f32, r: f32, x1: f32, y1: f32, x2: f32, y2: f32) -> bool {
    let dx = x2 - x1;
    let dy = y2 - y1;
    let len_sq = dx * dx + dy * dy;
    if len_sq < 1e-8 {
        let dist = ((cx - x1) * (cx - x1) + (cy - y1) * (cy - y1)).sqrt();
        return dist < r;
    }
    let t = ((cx - x1) * dx + (cy - y1) * dy) / len_sq;
    let t = t.clamp(0.0, 1.0);
    let nearest_x = x1 + t * dx;
    let nearest_y = y1 + t * dy;
    let dist = ((cx - nearest_x) * (cx - nearest_x) + (cy - nearest_y) * (cy - nearest_y)).sqrt();
    dist < r
}

/// Generate a procedural Quake E1M1-style level.
///
/// Creates interconnected rooms, corridors, height variations, stairs,
/// and platforms—styled after the Slipgate Complex (E1M1). Touching room
/// edges are automatically carved into open portals with proper upper
/// lintels, lower steps, and inward-facing wall geometry.
pub fn generate_e1m1() -> QuakeMap {
    let mut map = QuakeMap::new();

    // Room definitions: x, y, width, height, floor_z, ceil_z, light, floor_tex, ceil_tex
    let rooms_def: Vec<(f32, f32, f32, f32, f32, f32, f32, TexType, TexType)> = vec![
        // 0: Spawn room (Slipgate entry hall, brightly torchlit)
        (
            0.0,
            0.0,
            256.0,
            256.0,
            0.0,
            192.0,
            0.98,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 1: First corridor leading east to central hub
        (
            256.0,
            64.0,
            192.0,
            128.0,
            0.0,
            128.0,
            0.84,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 2: Central hub (grand open-sky gothic courtyard with pillars & platform)
        (
            448.0,
            -128.0,
            384.0,
            384.0,
            -32.0,
            256.0,
            0.94,
            TexType::Floor,
            TexType::Sky,
        ),
        // 3: East corridor (elevated industrial overpass)
        (
            832.0,
            -32.0,
            192.0,
            128.0,
            32.0,
            160.0,
            0.82,
            TexType::Metal,
            TexType::Ceiling,
        ),
        // 4: East room (glowing lava chamber)
        (
            1024.0,
            -192.0,
            320.0,
            320.0,
            -64.0,
            224.0,
            0.92,
            TexType::Lava,
            TexType::Ceiling,
        ),
        // 5: North corridor from hub
        (
            544.0,
            256.0,
            128.0,
            192.0,
            0.0,
            128.0,
            0.76,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 6: North room (atmospheric gothic chamber)
        (
            480.0,
            448.0,
            256.0,
            256.0,
            -16.0,
            192.0,
            0.72,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 7: South corridor from hub
        (
            544.0,
            -320.0,
            128.0,
            192.0,
            -32.0,
            128.0,
            0.78,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 8: South room (elevated shrine)
        (
            480.0,
            -576.0,
            256.0,
            256.0,
            48.0,
            256.0,
            0.92,
            TexType::Metal,
            TexType::Sky,
        ),
        // 9: Secret passage (narrow, atmospheric)
        (
            0.0,
            256.0,
            64.0,
            256.0,
            0.0,
            96.0,
            0.68,
            TexType::Floor,
            TexType::Ceiling,
        ),
        // 10: Secret room
        (
            0.0,
            512.0,
            128.0,
            128.0,
            16.0,
            128.0,
            0.84,
            TexType::Metal,
            TexType::Ceiling,
        ),
    ];

    // Push base rooms first so portal carving knows all touching boundaries.
    for &(rx, ry, rw, rh, fz, cz, light, _, _) in &rooms_def {
        map.rooms.push(Room {
            x: rx,
            y: ry,
            width: rw,
            height: rh,
            floor_z: fz,
            ceil_z: cz,
            light,
        });
    }

    let base_rooms = map.rooms.clone();
    for (i, &(_, _, _, _, _, _, _, floor_tex, ceil_tex)) in rooms_def.iter().enumerate() {
        let color_idx = (i % WALL_COLORS.len()) as u8;
        add_connected_room_geometry(&mut map, &base_rooms, i, color_idx, floor_tex, ceil_tex);
    }

    // Player start in the spawn room center, facing east (+X) straight down the entry corridor!
    map.player_start = [112.0, 128.0, 0.0, 0.0];

    // Add 4 symmetrical riveted metal pillars framing the central courtyard (zero overlap!)
    add_pillar(&mut map, 528.0, -48.0, 32.0, -32.0, 256.0, 0.88, 2);
    add_pillar(&mut map, 720.0, -48.0, 32.0, -32.0, 256.0, 0.88, 2);
    add_pillar(&mut map, 528.0, 144.0, 32.0, -32.0, 256.0, 0.88, 2);
    add_pillar(&mut map, 720.0, 144.0, 32.0, -32.0, 256.0, 0.88, 2);

    // Central raised hub shrine platform (open sky ceiling = 256) with walkable west stairs!
    add_step_pad(
        &mut map, 600.0, 24.0, 80.0, 80.0, -32.0, 32.0, 256.0, 0.94, 4,
    );
    add_step_pad(
        &mut map, 540.0, 32.0, 20.0, 64.0, -32.0, -16.0, 256.0, 0.86, 4,
    );
    add_step_pad(
        &mut map, 560.0, 32.0, 20.0, 64.0, -32.0, 0.0, 256.0, 0.88, 4,
    );
    add_step_pad(
        &mut map, 580.0, 32.0, 20.0, 64.0, -32.0, 16.0, 256.0, 0.90, 4,
    );

    // Walkable stairs connecting the hub (-32) smoothly to:
    // - West entry corridor (0): single step at z = -16
    add_step_pad(
        &mut map, 448.0, 64.0, 36.0, 128.0, -32.0, -16.0, 256.0, 0.86, 1,
    );
    // - North corridor (0): single step at z = -16
    add_step_pad(
        &mut map, 544.0, 220.0, 128.0, 36.0, -32.0, -16.0, 256.0, 0.82, 1,
    );
    // - East elevated corridor (+32): 3 steps (-16, 0, +16)
    add_step_pad(
        &mut map, 748.0, -32.0, 28.0, 128.0, -32.0, -16.0, 256.0, 0.84, 3,
    );
    add_step_pad(
        &mut map, 776.0, -32.0, 28.0, 128.0, -32.0, 0.0, 256.0, 0.86, 3,
    );
    add_step_pad(
        &mut map, 804.0, -32.0, 28.0, 128.0, -32.0, 16.0, 256.0, 0.88, 3,
    );
    // - South elevated room (+48) from south corridor (-32): 4 steps (-16, 0, +16, +32)
    //   spanning y = -320..-236 so step 4 meets Room 8 flush at y = -320 with zero trench.
    add_step_pad(
        &mut map, 544.0, -257.0, 128.0, 21.0, -32.0, -16.0, 128.0, 0.78, 3,
    );
    add_step_pad(
        &mut map, 544.0, -278.0, 128.0, 21.0, -32.0, 0.0, 128.0, 0.80, 3,
    );
    add_step_pad(
        &mut map, 544.0, -299.0, 128.0, 21.0, -32.0, 16.0, 128.0, 0.82, 3,
    );
    add_step_pad(
        &mut map, 544.0, -320.0, 128.0, 21.0, -32.0, 32.0, 128.0, 0.86, 3,
    );
    // - Full-width metal bridge spanning the East lava chamber (flush with East doorway y=-32..96)
    add_step_pad(
        &mut map, 1024.0, -32.0, 256.0, 128.0, -64.0, 32.0, 224.0, 0.94, 4,
    );
    // - Walkable escape stairs out of the lava pit back onto the bridge (-64 -> -48 -> -32 -> -16 -> 0 -> +16 -> +32)
    for (i, step_z) in [-48.0f32, -32.0, -16.0, 0.0, 16.0].iter().enumerate() {
        let sy = -132.0 + i as f32 * 20.0;
        add_step_pad(
            &mut map, 1024.0, sy, 64.0, 20.0, -64.0, *step_z, 224.0, 0.86, 4,
        );
    }

    map
}

/// Emit a vertical quad wall face whose geometric normal points OUTWARD from
/// the room (so the renderer's left-handed view-space backface check renders
/// the face when viewed from inside the room and culls it from outside).
#[allow(clippy::too_many_arguments)]
fn push_wall_quad(
    map: &mut QuakeMap,
    p0: [f32; 3],
    p1: [f32; 3],
    z_bot: f32,
    z_top: f32,
    normal: [f32; 3],
    dist: f32,
    color_idx: u8,
    light: f32,
    tex_type: TexType,
) {
    if z_top - z_bot <= 0.01 {
        return;
    }
    let base = map.vertices.len();
    map.vertices.push([p0[0], p0[1], z_bot]);
    map.vertices.push([p1[0], p1[1], z_bot]);
    map.vertices.push([p1[0], p1[1], z_top]);
    map.vertices.push([p0[0], p0[1], z_top]);
    map.faces.push(Face {
        vertex_indices: vec![base, base + 1, base + 2, base + 3],
        normal,
        dist,
        color_index: color_idx,
        is_sky: tex_type == TexType::Sky,
        light_level: light,
        tex_type,
    });
}

/// Emit 4 outward-facing side quads for a solid block (visible from outside).
#[allow(clippy::too_many_arguments)]
fn add_solid_block_sides(
    map: &mut QuakeMap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    z_bot: f32,
    z_top: f32,
    light: f32,
    color_idx: u8,
    tex_type: TexType,
) {
    // Outward-facing solid block sides have reversed horizontal direction
    // relative to interior room walls so N_geom points INTO the solid block.
    push_wall_quad(
        map,
        [x + w, y, 0.0],
        [x, y, 0.0],
        z_bot,
        z_top,
        [0.0, -1.0, 0.0],
        -y,
        color_idx,
        light * 0.8,
        tex_type,
    );
    push_wall_quad(
        map,
        [x, y + h, 0.0],
        [x + w, y + h, 0.0],
        z_bot,
        z_top,
        [0.0, 1.0, 0.0],
        y + h,
        color_idx,
        light * 0.8,
        tex_type,
    );
    push_wall_quad(
        map,
        [x, y, 0.0],
        [x, y + h, 0.0],
        z_bot,
        z_top,
        [-1.0, 0.0, 0.0],
        -x,
        color_idx,
        light * 0.65,
        tex_type,
    );
    push_wall_quad(
        map,
        [x + w, y + h, 0.0],
        [x + w, y, 0.0],
        z_bot,
        z_top,
        [1.0, 0.0, 0.0],
        x + w,
        color_idx,
        light * 0.65,
        tex_type,
    );
}

/// Add a walkable raised step/bridge pad inside an existing room.
#[allow(clippy::too_many_arguments)]
fn add_step_pad(
    map: &mut QuakeMap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    z_bot: f32,
    z_top: f32,
    ceil_z: f32,
    light: f32,
    color_idx: u8,
) {
    let base = map.vertices.len();
    map.vertices.push([x, y, z_top]);
    map.vertices.push([x + w, y, z_top]);
    map.vertices.push([x + w, y + h, z_top]);
    map.vertices.push([x, y + h, z_top]);
    // Top face wound clockwise from above (geometric normal -Z) so the renderer's
    // left-handed view-space backface check keeps it visible from above and culls it from below.
    map.faces.push(Face {
        vertex_indices: vec![base + 3, base + 2, base + 1, base],
        normal: [0.0, 0.0, 1.0],
        dist: z_top,
        color_index: color_idx,
        is_sky: false,
        light_level: light,
        tex_type: TexType::Metal,
    });
    add_solid_block_sides(
        map,
        x,
        y,
        w,
        h,
        z_bot,
        z_top,
        light * 0.85,
        color_idx,
        TexType::Metal,
    );
    // Block walking into the sheer lower sides of tall step pads/bridges while
    // keeping the top STEPSIZE step-able from adjacent stairs/corridors.
    if z_top - z_bot > STEPSIZE {
        let wall_ceil = z_top - STEPSIZE;
        for (x1, y1, x2, y2) in [
            (x, y, x + w, y),
            (x + w, y, x + w, y + h),
            (x + w, y + h, x, y + h),
            (x, y + h, x, y),
        ] {
            map.walls.push(WallSeg {
                x1,
                y1,
                x2,
                y2,
                floor_z: z_bot,
                ceil_z: wall_ceil,
            });
        }
    }
    map.rooms.push(Room {
        x,
        y,
        width: w,
        height: h,
        floor_z: z_top,
        ceil_z,
        light,
    });
}

/// Build geometry and portal-carved collision walls for room `room_idx` against
/// all other base rooms in `rooms`.
fn add_connected_room_geometry(
    map: &mut QuakeMap,
    rooms: &[Room],
    room_idx: usize,
    color_idx: u8,
    floor_tex: TexType,
    ceil_tex: TexType,
) {
    let r = &rooms[room_idx];
    let (x, y, w, h, fz, cz, light) = (r.x, r.y, r.width, r.height, r.floor_z, r.ceil_z, r.light);

    // Floor & ceiling quads
    let base = map.vertices.len();
    map.vertices.push([x, y, fz]);
    map.vertices.push([x + w, y, fz]);
    map.vertices.push([x + w, y + h, fz]);
    map.vertices.push([x, y + h, fz]);
    map.vertices.push([x, y, cz]);
    map.vertices.push([x + w, y, cz]);
    map.vertices.push([x + w, y + h, cz]);
    map.vertices.push([x, y + h, cz]);

    map.faces.push(Face {
        vertex_indices: vec![base + 3, base + 2, base + 1, base],
        normal: [0.0, 0.0, 1.0],
        dist: fz,
        color_index: color_idx,
        is_sky: false,
        light_level: if floor_tex == TexType::Lava {
            1.0
        } else {
            light
        },
        tex_type: floor_tex,
    });

    map.faces.push(Face {
        vertex_indices: vec![base + 4, base + 5, base + 6, base + 7],
        normal: [0.0, 0.0, -1.0],
        dist: -cz,
        color_index: color_idx,
        is_sky: ceil_tex == TexType::Sky,
        light_level: if ceil_tex == TexType::Sky {
            1.0
        } else {
            light * 0.7
        },
        tex_type: ceil_tex,
    });

    const EPS: f32 = 0.01;

    // Helper: carve one edge into solid wall intervals and portal intervals.
    // `is_horizontal`: true => fixed Y (`fixed`), spans X `[a0, a1]`;
    //                  false => fixed X (`fixed`), spans Y `[a0, a1]`.
    // `side_sign`: -1.0 for South/West edge, +1.0 for North/East edge.
    let mut emit_edge = |is_horizontal: bool, fixed: f32, a0: f32, a1: f32, side_sign: f32| {
        // Collect touching neighbor intervals (start, end, neighbor_fz, neighbor_cz)
        let mut portals: Vec<(f32, f32, f32, f32)> = Vec::new();
        for (j, other) in rooms.iter().enumerate() {
            if j == room_idx {
                continue;
            }
            if is_horizontal {
                let touching = if side_sign < 0.0 {
                    ((other.y + other.height) - fixed).abs() < EPS
                } else {
                    (other.y - fixed).abs() < EPS
                };
                if !touching {
                    continue;
                }
                let s = a0.max(other.x);
                let e = a1.min(other.x + other.width);
                if e - s > EPS {
                    portals.push((s, e, other.floor_z, other.ceil_z));
                }
            } else {
                let touching = if side_sign < 0.0 {
                    ((other.x + other.width) - fixed).abs() < EPS
                } else {
                    (other.x - fixed).abs() < EPS
                };
                if !touching {
                    continue;
                }
                let s = a0.max(other.y);
                let e = a1.min(other.y + other.height);
                if e - s > EPS {
                    portals.push((s, e, other.floor_z, other.ceil_z));
                }
            }
        }
        portals.sort_by(|u, v| u.0.total_cmp(&v.0));

        // Build exact endpoint helper preserving inward-visible winding:
        // South (horiz, -1): (s, y) -> (e, y)
        // North (horiz, +1): (e, y) -> (s, y)
        // West  (vert,  -1): (x, e) -> (x, s)
        // East  (vert,  +1): (x, s) -> (x, e)
        let make_endpoints = |s: f32, e: f32| -> ([f32; 3], [f32; 3], [f32; 3], f32, f32) {
            if is_horizontal {
                if side_sign < 0.0 {
                    (
                        [s, fixed, 0.0],
                        [e, fixed, 0.0],
                        [0.0, -1.0, 0.0],
                        -fixed,
                        light * 0.82,
                    )
                } else {
                    (
                        [e, fixed, 0.0],
                        [s, fixed, 0.0],
                        [0.0, 1.0, 0.0],
                        fixed,
                        light * 0.82,
                    )
                }
            } else if side_sign < 0.0 {
                (
                    [fixed, e, 0.0],
                    [fixed, s, 0.0],
                    [-1.0, 0.0, 0.0],
                    -fixed,
                    light * 0.65,
                )
            } else {
                (
                    [fixed, s, 0.0],
                    [fixed, e, 0.0],
                    [1.0, 0.0, 0.0],
                    fixed,
                    light * 0.65,
                )
            }
        };

        let mut cursor = a0;
        for (ps, pe, nfz, ncz) in portals {
            if ps > cursor + EPS {
                let (p0, p1, normal, dist, wlight) = make_endpoints(cursor, ps);
                push_wall_quad(
                    map,
                    p0,
                    p1,
                    fz,
                    cz,
                    normal,
                    dist,
                    color_idx,
                    wlight,
                    TexType::Wall,
                );
                map.walls.push(WallSeg {
                    x1: p0[0],
                    y1: p0[1],
                    x2: p1[0],
                    y2: p1[1],
                    floor_z: fz,
                    ceil_z: cz,
                });
            }

            // Portal opening: emit upper lintel & lower riser faces where heights differ
            let (p0, p1, normal, dist, wlight) = make_endpoints(ps, pe);
            if cz > ncz + EPS {
                push_wall_quad(
                    map,
                    p0,
                    p1,
                    ncz,
                    cz,
                    normal,
                    dist,
                    color_idx,
                    wlight,
                    TexType::Wall,
                );
                // Upper lintel blocks jumps that hit the soffit
                map.walls.push(WallSeg {
                    x1: p0[0],
                    y1: p0[1],
                    x2: p1[0],
                    y2: p1[1],
                    floor_z: ncz,
                    ceil_z: cz,
                });
            }
            if nfz > fz + EPS {
                push_wall_quad(
                    map,
                    p0,
                    p1,
                    fz,
                    nfz,
                    normal,
                    dist,
                    color_idx,
                    wlight * 0.9,
                    TexType::Metal,
                );
            }
            // If headroom across the portal is too low to pass, seal it for collision
            let open_top = cz.min(ncz);
            let open_bot = fz.max(nfz);
            if open_top - open_bot < PLAYER_HEIGHT {
                map.walls.push(WallSeg {
                    x1: p0[0],
                    y1: p0[1],
                    x2: p1[0],
                    y2: p1[1],
                    floor_z: fz,
                    ceil_z: cz,
                });
            }

            cursor = cursor.max(pe);
        }

        if a1 > cursor + EPS {
            let (p0, p1, normal, dist, wlight) = make_endpoints(cursor, a1);
            push_wall_quad(
                map,
                p0,
                p1,
                fz,
                cz,
                normal,
                dist,
                color_idx,
                wlight,
                TexType::Wall,
            );
            map.walls.push(WallSeg {
                x1: p0[0],
                y1: p0[1],
                x2: p1[0],
                y2: p1[1],
                floor_z: fz,
                ceil_z: cz,
            });
        }
    };

    emit_edge(true, y, x, x + w, -1.0); // South
    emit_edge(true, y + h, x, x + w, 1.0); // North
    emit_edge(false, x, y, y + h, -1.0); // West
    emit_edge(false, x + w, y, y + h, 1.0); // East
}

/// Add a box room with floor, ceiling, and 4 inward-visible walls.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn add_room_geometry(
    map: &mut QuakeMap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    fz: f32,
    cz: f32,
    light: f32,
    color_idx: u8,
) {
    let base = map.vertices.len();

    // 8 corners of the box
    map.vertices.push([x, y, fz]); // 0: floor SW
    map.vertices.push([x + w, y, fz]); // 1: floor SE
    map.vertices.push([x + w, y + h, fz]); // 2: floor NE
    map.vertices.push([x, y + h, fz]); // 3: floor NW
    map.vertices.push([x, y, cz]); // 4: ceil SW
    map.vertices.push([x + w, y, cz]); // 5: ceil SE
    map.vertices.push([x + w, y + h, cz]); // 6: ceil NE
    map.vertices.push([x, y + h, cz]); // 7: ceil NW

    // Floor (clockwise from above so visible from above under left-handed culling)
    map.faces.push(Face {
        vertex_indices: vec![base + 3, base + 2, base + 1, base],
        normal: [0.0, 0.0, 1.0],
        dist: fz,
        color_index: color_idx,
        is_sky: false,
        light_level: light,
        tex_type: TexType::Floor,
    });

    // Ceiling (visible from below under left-handed culling)
    map.faces.push(Face {
        vertex_indices: vec![base + 4, base + 5, base + 6, base + 7],
        normal: [0.0, 0.0, -1.0],
        dist: -cz,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.7,
        tex_type: TexType::Ceiling,
    });

    // South wall (y = ry) — wound so interior faces pass renderer backface culling
    map.faces.push(Face {
        vertex_indices: vec![base, base + 1, base + 5, base + 4],
        normal: [0.0, -1.0, 0.0],
        dist: -y,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.8,
        tex_type: TexType::Wall,
    });
    map.walls.push(WallSeg {
        x1: x,
        y1: y,
        x2: x + w,
        y2: y,
        floor_z: fz,
        ceil_z: cz,
    });

    // North wall (y = ry + rh)
    map.faces.push(Face {
        vertex_indices: vec![base + 2, base + 3, base + 7, base + 6],
        normal: [0.0, 1.0, 0.0],
        dist: y + h,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.8,
        tex_type: TexType::Wall,
    });
    map.walls.push(WallSeg {
        x1: x,
        y1: y + h,
        x2: x + w,
        y2: y + h,
        floor_z: fz,
        ceil_z: cz,
    });

    // West wall (x = rx)
    map.faces.push(Face {
        vertex_indices: vec![base + 3, base, base + 4, base + 7],
        normal: [-1.0, 0.0, 0.0],
        dist: -x,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.6,
        tex_type: TexType::Wall,
    });
    map.walls.push(WallSeg {
        x1: x,
        y1: y,
        x2: x,
        y2: y + h,
        floor_z: fz,
        ceil_z: cz,
    });

    // East wall (x = rx + rw)
    map.faces.push(Face {
        vertex_indices: vec![base + 1, base + 2, base + 6, base + 5],
        normal: [1.0, 0.0, 0.0],
        dist: x + w,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.6,
        tex_type: TexType::Wall,
    });
    map.walls.push(WallSeg {
        x1: x + w,
        y1: y,
        x2: x + w,
        y2: y + h,
        floor_z: fz,
        ceil_z: cz,
    });
}

/// Add a square pillar.
#[allow(clippy::too_many_arguments)]
fn add_pillar(
    map: &mut QuakeMap,
    cx: f32,
    cy: f32,
    size: f32,
    fz: f32,
    cz: f32,
    light: f32,
    color_idx: u8,
) {
    let half = size / 2.0;
    let base = map.vertices.len();

    // 8 corners
    map.vertices.push([cx - half, cy - half, fz]);
    map.vertices.push([cx + half, cy - half, fz]);
    map.vertices.push([cx + half, cy + half, fz]);
    map.vertices.push([cx - half, cy + half, fz]);
    map.vertices.push([cx - half, cy - half, cz]);
    map.vertices.push([cx + half, cy - half, cz]);
    map.vertices.push([cx + half, cy + half, cz]);
    map.vertices.push([cx - half, cy + half, cz]);

    // 4 outer walls
    let normals = [
        [0.0, -1.0, 0.0],
        [1.0, 0.0, 0.0],
        [0.0, 1.0, 0.0],
        [-1.0, 0.0, 0.0],
    ];
    let indices = [
        [base, base + 4, base + 5, base + 1],
        [base + 1, base + 5, base + 6, base + 2],
        [base + 2, base + 6, base + 7, base + 3],
        [base + 3, base + 7, base + 4, base],
    ];

    for (i, (norm, idx)) in normals.iter().zip(indices.iter()).enumerate() {
        map.faces.push(Face {
            vertex_indices: idx.to_vec(),
            normal: *norm,
            dist: 0.0,
            color_index: color_idx,
            is_sky: false,
            light_level: light * if i % 2 == 0 { 0.8 } else { 0.6 },
            tex_type: TexType::Metal,
        });
    }

    // Collision walls for pillar
    map.walls.push(WallSeg {
        x1: cx - half,
        y1: cy - half,
        x2: cx + half,
        y2: cy - half,
        floor_z: fz,
        ceil_z: cz,
    });
    map.walls.push(WallSeg {
        x1: cx + half,
        y1: cy - half,
        x2: cx + half,
        y2: cy + half,
        floor_z: fz,
        ceil_z: cz,
    });
    map.walls.push(WallSeg {
        x1: cx + half,
        y1: cy + half,
        x2: cx - half,
        y2: cy + half,
        floor_z: fz,
        ceil_z: cz,
    });
    map.walls.push(WallSeg {
        x1: cx - half,
        y1: cy + half,
        x2: cx - half,
        y2: cy - half,
        floor_z: fz,
        ceil_z: cz,
    });
}

/// Add a raised platform.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn add_platform(
    map: &mut QuakeMap,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    height: f32,
    light: f32,
    color_idx: u8,
) {
    let base = map.vertices.len();

    // Top face vertices
    map.vertices.push([x, y, height]);
    map.vertices.push([x + w, y, height]);
    map.vertices.push([x + w, y + h, height]);
    map.vertices.push([x, y + h, height]);

    // Top face (clockwise from above so TexType::Metal is visible from above)
    map.faces.push(Face {
        vertex_indices: vec![base + 3, base + 2, base + 1, base],
        normal: [0.0, 0.0, 1.0],
        dist: height,
        color_index: color_idx,
        is_sky: false,
        light_level: light,
        tex_type: TexType::Metal,
    });

    // Side faces (step edges)
    let side_base = map.vertices.len();
    map.vertices.push([x, y, 0.0]); // bottom corners
    map.vertices.push([x + w, y, 0.0]);
    map.vertices.push([x + w, y + h, 0.0]);
    map.vertices.push([x, y + h, 0.0]);

    // South step
    map.faces.push(Face {
        vertex_indices: vec![side_base, base, base + 1, side_base + 1],
        normal: [0.0, -1.0, 0.0],
        dist: -y,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.6,
        tex_type: TexType::Metal,
    });
    // East step
    map.faces.push(Face {
        vertex_indices: vec![side_base + 1, base + 1, base + 2, side_base + 2],
        normal: [1.0, 0.0, 0.0],
        dist: x + w,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.55,
        tex_type: TexType::Metal,
    });
    // North step
    map.faces.push(Face {
        vertex_indices: vec![side_base + 2, base + 2, base + 3, side_base + 3],
        normal: [0.0, 1.0, 0.0],
        dist: y + h,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.6,
        tex_type: TexType::Metal,
    });
    // West step
    map.faces.push(Face {
        vertex_indices: vec![side_base + 3, base + 3, base, side_base],
        normal: [-1.0, 0.0, 0.0],
        dist: -x,
        color_index: color_idx,
        is_sky: false,
        light_level: light * 0.55,
        tex_type: TexType::Metal,
    });

    // Add room entry for the platform (floor height = platform top)
    map.rooms.push(Room {
        x,
        y,
        width: w,
        height: h,
        floor_z: height,
        ceil_z: height + 160.0,
        light,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generate_e1m1_creates_geometry() {
        let map = generate_e1m1();
        assert!(!map.vertices.is_empty());
        assert!(!map.faces.is_empty());
        assert!(!map.walls.is_empty());
        assert!(!map.rooms.is_empty());
    }

    #[test]
    fn floor_height_in_spawn_room() {
        let map = generate_e1m1();
        // Spawn room is at (0,0) with floor_z = 0
        let h = map.floor_height_at(128.0, 128.0);
        assert!((h - 0.0).abs() < 0.01);
    }

    #[test]
    fn ceiling_in_spawn_room() {
        let map = generate_e1m1();
        let h = map.ceiling_height_at(128.0, 128.0);
        assert!((h - 192.0).abs() < 0.01);
    }

    #[test]
    fn collision_detects_walls() {
        let map = generate_e1m1();
        // Very close to the west wall of spawn room (x=0)
        assert!(map.point_in_solid(-5.0, 128.0, 10.0, 16.0));
    }

    #[test]
    fn platform_floor_height_returns_highest() {
        let map = generate_e1m1();
        // The raised platform is at (608, 16, 96x96) with floor_z=32,
        // inside the central hub which has floor_z=-32.
        // floor_height_at should return 32 (the platform), not -32 (the hub).
        let h = map.floor_height_at(656.0, 64.0);
        assert!((h - 32.0).abs() < 0.01, "expected 32.0, got {h}");
    }

    #[test]
    fn ceiling_height_returns_lowest() {
        let mut map = QuakeMap::new();
        map.rooms.push(Room {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
            floor_z: -32.0,
            ceil_z: 256.0,
            light: 0.8,
        });
        map.rooms.push(Room {
            x: 50.0,
            y: 50.0,
            width: 100.0,
            height: 100.0,
            floor_z: 32.0,
            ceil_z: 192.0,
            light: 0.9,
        });
        // Overlapping rooms: ceiling_height_at returns the lowest ceiling (192).
        let h = map.ceiling_height_at(100.0, 100.0);
        assert!((h - 192.0).abs() < 0.01, "expected 192.0, got {h}");

        // And in E1M1, the raised hub platform is open to the sky (256), never capped at 192.
        let e1m1 = generate_e1m1();
        let hub_ceil = e1m1.ceiling_height_at(640.0, 64.0);
        assert!(
            (hub_ceil - 256.0).abs() < 0.01,
            "expected open-sky 256.0, got {hub_ceil}"
        );
    }

    #[test]
    fn collision_respects_z_bounds() {
        let map = generate_e1m1();
        // West wall of spawn room has floor_z=0, ceil_z=192.
        // Player at z=10 (within wall range) should collide.
        assert!(map.point_in_solid(-5.0, 128.0, 10.0, 16.0));
        // Player far above the wall (z=500) should NOT collide.
        assert!(!map.point_in_solid(-5.0, 128.0, 500.0, 16.0));
    }

    #[test]
    fn supportive_floor_prevents_platform_teleport() {
        let map = generate_e1m1();
        // Player on hub floor (z=-32) in platform area (656, 64).
        // floor_height_at returns 32 (highest floor — the platform).
        // supportive_floor_at should return -32 (the hub), because the
        // platform at z=32 is far above the player at z=-32.
        let h = map.supportive_floor_at(656.0, 64.0, -32.0);
        assert!((h - (-32.0)).abs() < 0.01, "expected -32.0, got {h}");
    }

    #[test]
    fn supportive_floor_on_platform() {
        let map = generate_e1m1();
        // Player standing ON the platform (z=32). Both hub (-32) and
        // platform (32) are at or below z + tolerance, so returns 32.
        let h = map.supportive_floor_at(656.0, 64.0, 32.0);
        assert!((h - 32.0).abs() < 0.01, "expected 32.0, got {h}");
    }

    // ── circle_intersects_segment tests ──────────────────────────────────

    #[test]
    fn circle_misses_distant_segment() {
        assert!(!circle_intersects_segment(
            100.0, 100.0, 5.0, 0.0, 0.0, 10.0, 0.0
        ));
    }

    #[test]
    fn circle_hits_segment_center() {
        // Circle at (5, 1) with r=2, segment from (0,0) to (10,0)
        assert!(circle_intersects_segment(
            5.0, 1.0, 2.0, 0.0, 0.0, 10.0, 0.0
        ));
    }

    #[test]
    fn circle_hits_segment_endpoint() {
        // Circle centered at (0.5, 0) with r=1, segment from (1,0) to (10,0)
        assert!(circle_intersects_segment(
            0.5, 0.0, 1.0, 1.0, 0.0, 10.0, 0.0
        ));
    }

    #[test]
    fn circle_tangent_just_misses() {
        // Circle at (5, 5.1) with r=5, segment at y=0 → distance = 5.1 > 5
        assert!(!circle_intersects_segment(
            5.0, 5.1, 5.0, 0.0, 0.0, 10.0, 0.0
        ));
    }

    #[test]
    fn circle_zero_length_segment() {
        // Degenerate segment (point), circle overlaps it
        assert!(circle_intersects_segment(0.0, 0.0, 1.0, 0.5, 0.0, 0.5, 0.0));
        // Circle doesn't overlap
        assert!(!circle_intersects_segment(
            10.0, 10.0, 1.0, 0.5, 0.0, 0.5, 0.0
        ));
    }

    // ── QuakeMap direct construction tests ───────────────────────────────

    #[test]
    fn empty_map_defaults() {
        let map = QuakeMap::new();
        assert!(map.vertices.is_empty());
        assert!(map.faces.is_empty());
        assert!(map.walls.is_empty());
        assert!(map.rooms.is_empty());
        assert_eq!(map.player_start, [0.0, 0.0, 0.0, 0.0]);
    }

    #[test]
    fn floor_height_outside_all_rooms() {
        let map = generate_e1m1();
        // Very far away from any room
        let h = map.floor_height_at(99999.0, 99999.0);
        // Should return lowest floor in the map (fallback)
        let lowest = map.rooms.iter().map(|r| r.floor_z).fold(f32::MAX, f32::min);
        assert!(
            (h - lowest).abs() < 0.01,
            "outside rooms should return lowest floor, got {h}"
        );
    }

    #[test]
    fn ceiling_height_outside_all_rooms() {
        let map = generate_e1m1();
        let h = map.ceiling_height_at(99999.0, 99999.0);
        assert!(
            (h - 1000.0).abs() < 0.01,
            "outside rooms should return 1000.0, got {h}"
        );
    }

    #[test]
    fn no_collision_in_open_area() {
        let map = generate_e1m1();
        // Center of spawn room, no walls nearby
        assert!(!map.point_in_solid(128.0, 128.0, 10.0, 16.0));
    }

    #[test]
    fn player_start_tuple_matches_array() {
        let map = generate_e1m1();
        let (x, y, z, a) = map.player_start();
        assert_eq!(x, map.player_start[0]);
        assert_eq!(y, map.player_start[1]);
        assert_eq!(z, map.player_start[2]);
        assert_eq!(a, map.player_start[3]);
    }

    #[test]
    fn e1m1_has_multiple_rooms() {
        let map = generate_e1m1();
        assert!(
            map.rooms.len() >= 4,
            "expected at least 4 rooms, got {}",
            map.rooms.len()
        );
    }

    #[test]
    fn supportive_floor_outside_all_rooms() {
        let map = generate_e1m1();
        let h = map.supportive_floor_at(99999.0, 99999.0, 0.0);
        let lowest = map.rooms.iter().map(|r| r.floor_z).fold(f32::MAX, f32::min);
        assert!(
            (h - lowest).abs() < 0.01,
            "outside rooms should return lowest floor, got {h}"
        );
    }

    // ── add_room_geometry unit tests ────────────────────────────────────

    /// Helper: create a map with one room and return it.
    fn single_room_map() -> QuakeMap {
        let mut map = QuakeMap::new();
        add_room_geometry(&mut map, 0.0, 0.0, 100.0, 200.0, 0.0, 128.0, 0.8, 1);
        map
    }

    #[test]
    fn room_geometry_adds_eight_vertices() {
        let map = single_room_map();
        assert_eq!(
            map.vertices.len(),
            8,
            "box room should have 8 corner vertices"
        );
    }

    #[test]
    fn room_geometry_adds_six_faces() {
        let map = single_room_map();
        // floor + ceiling + 4 walls = 6
        assert_eq!(map.faces.len(), 6, "box room should have 6 faces");
    }

    #[test]
    fn room_geometry_adds_four_wall_segments() {
        let map = single_room_map();
        assert_eq!(
            map.walls.len(),
            4,
            "box room should have 4 collision wall segments"
        );
    }

    #[test]
    fn room_floor_face_normal_points_up() {
        let map = single_room_map();
        let floor = &map.faces[0];
        assert_eq!(floor.normal, [0.0, 0.0, 1.0]);
        assert_eq!(floor.tex_type, TexType::Floor);
    }

    #[test]
    fn room_ceiling_face_normal_points_down() {
        let map = single_room_map();
        let ceil = &map.faces[1];
        assert_eq!(ceil.normal, [0.0, 0.0, -1.0]);
        assert_eq!(ceil.tex_type, TexType::Ceiling);
    }

    #[test]
    fn room_ceiling_light_is_dimmed() {
        let map = single_room_map();
        let floor_light = map.faces[0].light_level;
        let ceil_light = map.faces[1].light_level;
        assert!(
            ceil_light < floor_light,
            "ceiling should be dimmer than floor: ceil={ceil_light} floor={floor_light}"
        );
        // Ceiling is light * 0.7
        assert!((ceil_light - 0.8 * 0.7).abs() < 0.01);
    }

    #[test]
    fn room_wall_normals_are_axis_aligned() {
        let map = single_room_map();
        // faces[2..6] are walls: south, north, west, east
        let expected_normals = [
            [0.0, -1.0, 0.0], // south
            [0.0, 1.0, 0.0],  // north
            [-1.0, 0.0, 0.0], // west
            [1.0, 0.0, 0.0],  // east
        ];
        for (i, expected) in expected_normals.iter().enumerate() {
            assert_eq!(
                map.faces[2 + i].normal,
                *expected,
                "wall {i} normal mismatch"
            );
        }
    }

    #[test]
    fn room_ns_walls_brighter_than_ew_walls() {
        let map = single_room_map();
        // South/North walls get light * 0.8, East/West get light * 0.6
        let south_light = map.faces[2].light_level;
        let west_light = map.faces[4].light_level;
        assert!(
            south_light > west_light,
            "N/S walls ({south_light}) should be brighter than E/W walls ({west_light})"
        );
        assert!((south_light - 0.8 * 0.8).abs() < 0.01);
        assert!((west_light - 0.8 * 0.6).abs() < 0.01);
    }

    #[test]
    fn room_wall_segments_match_room_bounds() {
        let map = single_room_map();
        // Room is at (0,0) size (100,200), floor=0, ceil=128
        // South wall: (0,0)→(100,0)
        let s = &map.walls[0];
        assert!((s.x1 - 0.0).abs() < 0.01);
        assert!((s.y1 - 0.0).abs() < 0.01);
        assert!((s.x2 - 100.0).abs() < 0.01);
        assert!((s.y2 - 0.0).abs() < 0.01);
        assert!((s.floor_z - 0.0).abs() < 0.01);
        assert!((s.ceil_z - 128.0).abs() < 0.01);
    }

    #[test]
    fn room_vertices_span_correct_bounds() {
        let map = single_room_map();
        // Room (0,0,100,200) floor=0 ceil=128
        // Floor corners: (0,0,0), (100,0,0), (100,200,0), (0,200,0)
        // Ceil corners: (0,0,128), (100,0,128), (100,200,128), (0,200,128)
        let xs: Vec<f32> = map.vertices.iter().map(|v| v[0]).collect();
        let ys: Vec<f32> = map.vertices.iter().map(|v| v[1]).collect();
        let zs: Vec<f32> = map.vertices.iter().map(|v| v[2]).collect();

        assert!((*xs.iter().min_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 0.0).abs() < 0.01);
        assert!(
            (*xs.iter().max_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 100.0).abs() < 0.01
        );
        assert!((*ys.iter().min_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 0.0).abs() < 0.01);
        assert!(
            (*ys.iter().max_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 200.0).abs() < 0.01
        );
        assert!((*zs.iter().min_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 0.0).abs() < 0.01);
        assert!(
            (*zs.iter().max_by(|a, b| a.partial_cmp(b).unwrap()).unwrap() - 128.0).abs() < 0.01
        );
    }

    #[test]
    fn room_all_wall_faces_are_wall_type() {
        let map = single_room_map();
        for i in 2..6 {
            assert_eq!(
                map.faces[i].tex_type,
                TexType::Wall,
                "face {i} should be Wall type"
            );
        }
    }

    // ── add_pillar unit tests ───────────────────────────────────────────

    #[test]
    fn pillar_adds_eight_vertices() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, 0.0, 100.0, 0.7, 2);
        assert_eq!(map.vertices.len(), 8);
    }

    #[test]
    fn pillar_adds_four_faces() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, 0.0, 100.0, 0.7, 2);
        assert_eq!(
            map.faces.len(),
            4,
            "pillar should have 4 wall faces (no floor/ceil)"
        );
    }

    #[test]
    fn pillar_adds_four_wall_segments() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, 0.0, 100.0, 0.7, 2);
        assert_eq!(map.walls.len(), 4);
    }

    #[test]
    fn pillar_faces_use_metal_texture() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, 0.0, 100.0, 0.7, 2);
        for face in &map.faces {
            assert_eq!(face.tex_type, TexType::Metal);
        }
    }

    #[test]
    fn pillar_walls_form_square() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 100.0, 100.0, 40.0, 0.0, 200.0, 0.7, 2);
        // half = 20.0, so corners at (80,80), (120,80), (120,120), (80,120)
        let wall_xs: Vec<f32> = map.walls.iter().flat_map(|w| [w.x1, w.x2]).collect();
        let wall_ys: Vec<f32> = map.walls.iter().flat_map(|w| [w.y1, w.y2]).collect();
        let x_min = wall_xs.iter().cloned().fold(f32::MAX, f32::min);
        let x_max = wall_xs.iter().cloned().fold(f32::MIN, f32::max);
        let y_min = wall_ys.iter().cloned().fold(f32::MAX, f32::min);
        let y_max = wall_ys.iter().cloned().fold(f32::MIN, f32::max);
        assert!((x_min - 80.0).abs() < 0.01, "pillar x_min={x_min}");
        assert!((x_max - 120.0).abs() < 0.01, "pillar x_max={x_max}");
        assert!((y_min - 80.0).abs() < 0.01, "pillar y_min={y_min}");
        assert!((y_max - 120.0).abs() < 0.01, "pillar y_max={y_max}");
    }

    #[test]
    fn pillar_wall_z_ranges_match() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, -10.0, 150.0, 0.7, 2);
        for wall in &map.walls {
            assert!((wall.floor_z - (-10.0)).abs() < 0.01);
            assert!((wall.ceil_z - 150.0).abs() < 0.01);
        }
    }

    #[test]
    fn pillar_alternating_light_levels() {
        let mut map = QuakeMap::new();
        add_pillar(&mut map, 50.0, 50.0, 20.0, 0.0, 100.0, 1.0, 2);
        // Even faces (south, north) get light * 0.8, odd (east, west) get * 0.6
        assert!((map.faces[0].light_level - 0.8).abs() < 0.01);
        assert!((map.faces[1].light_level - 0.6).abs() < 0.01);
        assert!((map.faces[2].light_level - 0.8).abs() < 0.01);
        assert!((map.faces[3].light_level - 0.6).abs() < 0.01);
    }

    // ── add_platform unit tests ─────────────────────────────────────────

    #[test]
    fn platform_adds_room_entry() {
        let mut map = QuakeMap::new();
        add_platform(&mut map, 10.0, 20.0, 50.0, 60.0, 32.0, 0.9, 4);
        assert_eq!(map.rooms.len(), 1);
        let room = &map.rooms[0];
        assert!((room.x - 10.0).abs() < 0.01);
        assert!((room.y - 20.0).abs() < 0.01);
        assert!((room.width - 50.0).abs() < 0.01);
        assert!((room.height - 60.0).abs() < 0.01);
        assert!((room.floor_z - 32.0).abs() < 0.01);
        assert!((room.ceil_z - 192.0).abs() < 0.01); // height + 160
    }

    #[test]
    fn platform_adds_top_face() {
        let mut map = QuakeMap::new();
        add_platform(&mut map, 0.0, 0.0, 64.0, 64.0, 48.0, 0.9, 4);
        // First face is the top surface
        assert!(!map.faces.is_empty());
        let top = &map.faces[0];
        assert_eq!(top.normal, [0.0, 0.0, 1.0]);
        assert!((top.dist - 48.0).abs() < 0.01);
        assert_eq!(top.tex_type, TexType::Metal);
    }

    #[test]
    fn platform_adds_south_step_face() {
        let mut map = QuakeMap::new();
        add_platform(&mut map, 0.0, 0.0, 64.0, 64.0, 48.0, 0.9, 4);
        // Second face is the south step
        assert!(map.faces.len() >= 2);
        let step = &map.faces[1];
        assert_eq!(step.normal, [0.0, -1.0, 0.0]);
        assert_eq!(step.tex_type, TexType::Metal);
    }

    #[test]
    fn platform_adds_eight_vertices() {
        let mut map = QuakeMap::new();
        add_platform(&mut map, 0.0, 0.0, 64.0, 64.0, 48.0, 0.9, 4);
        // 4 top corners + 4 bottom corners = 8
        assert_eq!(map.vertices.len(), 8);
    }

    #[test]
    fn platform_top_vertices_at_correct_height() {
        let mut map = QuakeMap::new();
        add_platform(&mut map, 10.0, 20.0, 30.0, 40.0, 50.0, 0.9, 4);
        // First 4 vertices are top corners at z=50
        for i in 0..4 {
            assert!(
                (map.vertices[i][2] - 50.0).abs() < 0.01,
                "top vertex {i} z={}",
                map.vertices[i][2]
            );
        }
        // Next 4 are bottom at z=0
        for i in 4..8 {
            assert!(
                (map.vertices[i][2] - 0.0).abs() < 0.01,
                "bottom vertex {i} z={}",
                map.vertices[i][2]
            );
        }
    }

    // ── circle_intersects_segment extra edge cases ──────────────────────

    #[test]
    fn circle_intersects_diagonal_segment() {
        // Circle at origin, segment from (-10,-10) to (10,10) passes through
        assert!(circle_intersects_segment(
            0.0, 0.0, 1.0, -10.0, -10.0, 10.0, 10.0
        ));
    }

    #[test]
    fn circle_misses_parallel_segment() {
        // Circle at (0, 5), segment along x-axis at y=0, radius=4 (gap of 1)
        assert!(!circle_intersects_segment(
            0.0, 5.0, 4.0, -100.0, 0.0, 100.0, 0.0
        ));
    }

    // ── map query edge cases ────────────────────────────────────────────

    #[test]
    fn floor_height_single_room() {
        let mut map = QuakeMap::new();
        map.rooms.push(Room {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            floor_z: 10.0,
            ceil_z: 200.0,
            light: 1.0,
        });
        assert!((map.floor_height_at(50.0, 50.0) - 10.0).abs() < 0.01);
    }

    #[test]
    fn point_in_solid_zero_radius() {
        let mut map = QuakeMap::new();
        map.walls.push(WallSeg {
            x1: 0.0,
            y1: 0.0,
            x2: 100.0,
            y2: 0.0,
            floor_z: 0.0,
            ceil_z: 100.0,
        });
        // Zero radius: only collides if point is exactly on the segment
        // (which it won't be since distance > 0 for any off-segment point)
        assert!(!map.point_in_solid(50.0, 10.0, 50.0, 0.0));
    }

    #[test]
    fn supportive_floor_slightly_above_platform() {
        let mut map = QuakeMap::new();
        map.rooms.push(Room {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            floor_z: 0.0,
            ceil_z: 200.0,
            light: 1.0,
        });
        map.rooms.push(Room {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            floor_z: 50.0,
            ceil_z: 200.0,
            light: 1.0,
        });
        // Player at z=52, slightly above the platform (50).
        // Both floors (0 and 50) are <= z + STEPSIZE, so returns highest (50).
        let h = map.supportive_floor_at(50.0, 50.0, 52.0);
        assert!((h - 50.0).abs() < 0.01, "expected 50.0, got {h}");
    }

    #[test]
    fn floor_height_at_room_boundary() {
        let mut map = QuakeMap::new();
        map.rooms.push(Room {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
            floor_z: 5.0,
            ceil_z: 200.0,
            light: 1.0,
        });
        // Exactly on the room boundary edges (inclusive)
        assert!((map.floor_height_at(0.0, 0.0) - 5.0).abs() < 0.01);
        assert!((map.floor_height_at(100.0, 100.0) - 5.0).abs() < 0.01);
        assert!((map.floor_height_at(100.0, 0.0) - 5.0).abs() < 0.01);
        assert!((map.floor_height_at(0.0, 100.0) - 5.0).abs() < 0.01);
    }

    #[test]
    fn empty_map_floor_height_fallback() {
        let map = QuakeMap::new();
        // No rooms → fold produces f32::MAX
        let h = map.floor_height_at(0.0, 0.0);
        assert_eq!(h, f32::MAX);
    }

    #[test]
    fn e1m1_doorways_are_walkable_into_corridor_and_hub() {
        let map = generate_e1m1();
        // Spawn (128,128) -> doorway at x=256, y=128 -> Corridor 1 -> doorway at x=448, y=128 -> Hub
        assert!(
            !map.point_in_solid(256.0, 128.0, 0.0, PLAYER_RADIUS),
            "spawn-to-corridor doorway at x=256 must be open"
        );
        assert!(
            !map.point_in_solid(352.0, 128.0, 0.0, PLAYER_RADIUS),
            "middle of entry corridor must be open"
        );
        assert!(
            !map.point_in_solid(448.0, 128.0, 0.0, PLAYER_RADIUS),
            "corridor-to-hub doorway at x=448 must be open"
        );
        // Solid wall section beside the doorway must still block!
        assert!(
            map.point_in_solid(256.0, 20.0, 0.0, PLAYER_RADIUS),
            "solid wall south of corridor doorway must block"
        );
        // Secret passage doorway north of spawn must also be open!
        assert!(
            !map.point_in_solid(32.0, 256.0, 0.0, PLAYER_RADIUS),
            "secret passage doorway at y=256 must be open"
        );
    }

    #[test]
    fn e1m1_south_stairs_flush_bridge_walls_and_metal_floors_visible_from_above() {
        let map = generate_e1m1();
        // South stairs step 4 must meet Room 8 (y = -320) with no 21-unit trench.
        assert!((map.floor_height_at(608.0, -310.0) - 32.0).abs() < 0.01);
        assert!((map.floor_height_at(608.0, -320.0) - 48.0).abs() < 0.01);

        // Tall lava bridge (y=-32..96, z_bot=-64, z_top=32) must block walking into its lower
        // side at lava level (-64) while staying walkable across its top (z=32).
        assert!(map.point_in_solid(1120.0, -40.0, -64.0, PLAYER_RADIUS));
        assert!(!map.point_in_solid(1120.0, 32.0, 32.0, PLAYER_RADIUS));

        // All horizontal TexType::Metal faces (stairs, bridge, metal rooms, hub platform)
        // must have geometric normal -Z so the left-handed renderer keeps them visible from above.
        let mut metal_horizontal_count = 0usize;
        for face in &map.faces {
            if face.tex_type == TexType::Metal && face.normal[2] > 0.9 {
                let p0 = map.vertices[face.vertex_indices[0]];
                let p1 = map.vertices[face.vertex_indices[1]];
                let p2 = map.vertices[face.vertex_indices[2]];
                let e1 = [p1[0] - p0[0], p1[1] - p0[1], p1[2] - p0[2]];
                let e2 = [p2[0] - p0[0], p2[1] - p0[1], p2[2] - p0[2]];
                let cross_z = e1[0] * e2[1] - e1[1] * e2[0];
                assert!(
                    cross_z < 0.0,
                    "horizontal TexType::Metal face must have cross_z < 0 (got {cross_z})"
                );
                metal_horizontal_count += 1;
            }
        }
        assert!(metal_horizontal_count >= 14);
    }
}
