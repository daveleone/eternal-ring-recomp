//! Widescreen- and FOV-aware frustum culling hooks.
//!
//! All four VU1 microprograms only clip against the GS `±2047` guard band and
//! 24-bit Z, using the already-widened `WORLD_SCREEN` matrix. Object and map
//! chunk culling happens on the EE in three sibling functions called from the
//! opaque (`0x00117630`) and translucent (`0x00117FC0`) scene passes:
//!
//! - `0x0010FF30`: map chunks / architecture and interactive map objects
//! - `0x00110198`: static props / decorations
//! - `0x00110418`: dynamic objects / enemies
//!
//! All three project an object's single origin point and test it against
//! 4:3-tuned thresholds (`dist_xz > 1200`, `1800`/`2400` tier boundaries, fixed
//! 12.4 GS screen-space boxes around `32768`), and the first two also check
//! `|clip_x| > 1_024_000` when the origin sits behind the camera plane
//! (`clip_z > 16_777_400`, i.e., `vz < ~0.28`). Because `clip_x = m00 * vx +
//! 2048 * vz` shrinks `m00` for Hor+ widescreen and wider FOV without scaling
//! `2048 * vz`, and because wide-angle frustums expose chunks whose centers
//! sit further off-axis or slightly behind `z = 0`, objects near the left and
//! right screen edges can pop out prematurely in 16:9 / 21:9 or at higher FOV.
//!
//! These hooks preserve exact original behavior at 4:3 (`fov_scale == 1.0`)
//! and scale the frustum margins, near-camera bypass radii, and behind-camera
//! tolerances cleanly when widened.

use crate::ctx::reg;
use crate::gs::aspect_x_scale;
use crate::mem::Memory;
use crate::{Ctx, Runtime};

/// Camera world position `[x, y, z]` (`0x00200000 - 3264`).
const CAMERA_POS: u32 = 0x001F_F340;
/// Primary `ViewScreen * WorldView` matrix (`0x00200000 - 3584`).
const WORLD_SCREEN: u32 = 0x001F_F200;
/// Secondary `ViewScreen * WorldView` matrix (`0x00200000 - 3520`).
const WORLD_SCREEN_2: u32 = 0x001F_F240;

/// GP-relative offsets for the current map's draw distance and its square.
const GP_DRAW_DIST: u32 = (-21304i32) as u32;
const GP_DRAW_DIST_SQ: u32 = (-21300i32) as u32;

/// Object struct field offsets.
const OBJ_FLAGS: u32 = 2;
const OBJ_MAT_COL3: u32 = 128; // column 3 of the 4x4 matrix at `obj + 80`
const OBJ_POS: u32 = 144;
const OBJ_RADIUS: u32 = 276;

const FLAG_DIST_CULLED: u16 = 0x0002;
const FLAG_FAR_LOD: u16 = 0x0080;

/// GS 12.4 fixed-point screen center (`2048 << 4`).
const GS_CENTER: i32 = 32_768;

/// Projection `az` constant (`farz * nearz * (zmax - zmin) / (farz - nearz)`).
const PROJ_AZ: f32 = 16_777_471.0;
const CLIP_Z_BEHIND_MAX: f32 = 17_010_000.0;
const CLIP_Z_NEAR_PLANE: f32 = 16_777_400.0;
const CLIP_X_LIMIT: f32 = 1_024_000.0;

const NEAR_SKIP_SQ: f32 = 1_440_000.0; // 1200^2
const FAR_TIER_MAP_SQ: f32 = 3_240_000.0; // 1800^2
const FAR_TIER_PROP_SQ: f32 = 5_760_000.0; // 2400^2
const FAR_LOD_SQ: f32 = 12_960_000.0; // 3600^2
const OBJ_NO_CULL_RADIUS: f32 = 200.0;
const OBJ_MAX_SCREEN_Z: f32 = 18_000_000.0;

/// Horizontal and vertical FOV widening factors relative to 4:3 at `1.0x` FOV.
/// Never shrinks below `1.0`, so narrower FOVs never cull more aggressively
/// than the original game.
#[derive(Debug, Clone, Copy)]
struct Widen {
    h: f32,
    v: f32,
}

impl Widen {
    fn from_runtime(rt: &Runtime) -> Self {
        let h = (rt.fov_scale() / aspect_x_scale(rt.aspect_ratio())).max(1.0);
        let v = rt.fov_scale().max(1.0);
        Self { h, v }
    }

    fn is_widened(self) -> bool {
        self.h > 1.0001 || self.v > 1.0001
    }
}

/// Parameters differing between `0x0010FF30` (map chunks) and `0x00110198` (static props).
#[derive(Clone, Copy)]
struct SceneCullProfile {
    far_tier_sq: f32,
    far_y_neg_margin: i32,
    far_y_pos_margin: i32,
    far_x_margin: i32,
    mid_margin: i32,
}

const MAP_PROFILE: SceneCullProfile = SceneCullProfile {
    far_tier_sq: FAR_TIER_MAP_SQ,
    far_y_neg_margin: 32_768, // original sy >= 0
    far_y_pos_margin: 16_384, // original sy <= 49152 (0xC000)
    far_x_margin: 16_384,     // original sx in [16384, 49152]
    mid_margin: 32_768,       // original sx, sy in [0, 65536]
};

const PROP_PROFILE: SceneCullProfile = SceneCullProfile {
    far_tier_sq: FAR_TIER_PROP_SQ,
    far_y_neg_margin: 16_384, // original sy in [16384, 49152]
    far_y_pos_margin: 16_384,
    far_x_margin: 16_384, // original sx in [16384, 49152]
    mid_margin: 49_152,   // original sx, sy in [-16384, 81920 (0x14000)]
};

/// Replaces `0x0010FF30`: map chunk / architecture frustum culler.
pub fn cull_map(ctx: &mut Ctx, rt: &mut Runtime) {
    let culled = cull_scene_entry(ctx, rt, MAP_PROFILE);
    ctx.set_return(i32::from(culled));
}

/// Replaces `0x00110198`: static prop / decoration frustum culler.
pub fn cull_prop(ctx: &mut Ctx, rt: &mut Runtime) {
    let culled = cull_scene_entry(ctx, rt, PROP_PROFILE);
    ctx.set_return(i32::from(culled));
}

/// Replaces `0x00110418`: dynamic object / enemy frustum culler.
pub fn cull_object(ctx: &mut Ctx, rt: &mut Runtime) {
    let obj = ctx.arg(0);
    if read_f32(&rt.mem, obj.wrapping_add(OBJ_RADIUS)) >= OBJ_NO_CULL_RADIUS {
        ctx.set_return(0);
        return;
    }

    let cam_x = read_f32(&rt.mem, CAMERA_POS);
    let cam_z = read_f32(&rt.mem, CAMERA_POS + 8);
    let obj_x = read_f32(&rt.mem, obj.wrapping_add(OBJ_POS));
    let obj_z = read_f32(&rt.mem, obj.wrapping_add(OBJ_POS + 8));

    let dx = cam_x - obj_x;
    let dz = cam_z - obj_z;
    let dist_xz_sq = dx * dx + dz * dz;

    let flags_addr = obj.wrapping_add(OBJ_FLAGS);
    let flags = rt.mem.read16(flags_addr) & !FLAG_FAR_LOD;
    rt.mem.write16(flags_addr, flags);

    let widen = Widen::from_runtime(rt);
    let h_sq = widen.h * widen.h;
    if dist_xz_sq <= NEAR_SKIP_SQ * h_sq {
        ctx.set_return(0);
        return;
    }

    let pos = read_vec4(&rt.mem, obj.wrapping_add(OBJ_POS));
    let p = mul_mat4_vec4(&rt.mem, WORLD_SCREEN, pos);
    let q = 1.0 / p[3];
    let sx = (p[0] * q * 16.0) as i32;
    let sy = (p[1] * q * 16.0) as i32;
    let sz = (p[2] * q * 16.0) as i32;

    if (sz as f32) > OBJ_MAX_SCREEN_Z {
        ctx.set_return(1);
        return;
    }

    if dist_xz_sq > FAR_TIER_MAP_SQ * h_sq {
        let x_half = scaled_margin(16_384, widen.h);
        let y_half = scaled_margin(16_384, widen.v);
        if !in_box(sx, sy, GS_CENTER - x_half, GS_CENTER + x_half, GS_CENTER - y_half, GS_CENTER + y_half) {
            ctx.set_return(1);
            return;
        }
        if (sz as f32) >= 0.0 && dist_xz_sq > FAR_LOD_SQ {
            rt.mem.write16(flags_addr, flags | FLAG_FAR_LOD);
        }
        ctx.set_return(0);
        return;
    }

    let x_half = scaled_margin(32_768, widen.h);
    let y_half = scaled_margin(32_768, widen.v);
    let culled = !in_box(sx, sy, GS_CENTER - x_half, GS_CENTER + x_half, GS_CENTER - y_half, GS_CENTER + y_half);
    ctx.set_return(i32::from(culled));
}

fn cull_scene_entry(ctx: &Ctx, rt: &mut Runtime, profile: SceneCullProfile) -> bool {
    let obj = ctx.arg(0);
    let gp = ctx.gpr[reg::GP].lo as u32;
    let draw_dist = read_f32(&rt.mem, gp.wrapping_add(GP_DRAW_DIST));
    let draw_dist_sq = read_f32(&rt.mem, gp.wrapping_add(GP_DRAW_DIST_SQ));

    let cam_x = read_f32(&rt.mem, CAMERA_POS);
    let cam_y = read_f32(&rt.mem, CAMERA_POS + 4);
    let cam_z = read_f32(&rt.mem, CAMERA_POS + 8);
    let obj_x = read_f32(&rt.mem, obj.wrapping_add(OBJ_POS));
    let obj_y = read_f32(&rt.mem, obj.wrapping_add(OBJ_POS + 4));
    let obj_z = read_f32(&rt.mem, obj.wrapping_add(OBJ_POS + 8));

    let dx = (cam_x - obj_x).abs();
    let dz = (cam_z - obj_z).abs();
    let flags_addr = obj.wrapping_add(OBJ_FLAGS);
    let flags = rt.mem.read16(flags_addr);
    if dx > draw_dist || dz > draw_dist {
        rt.mem.write16(flags_addr, flags | FLAG_DIST_CULLED);
        return true;
    }
    rt.mem.write16(flags_addr, flags & !FLAG_DIST_CULLED);

    let widen = Widen::from_runtime(rt);
    let col3 = mul_mat4_vec4(&rt.mem, WORLD_SCREEN_2, read_vec4(&rt.mem, obj.wrapping_add(OBJ_MAT_COL3)));
    let (clip_x, clip_z, clip_w) = (col3[0], col3[2], col3[3]);

    let mut behind_near_plane = false;
    if !widen.is_widened() {
        if clip_z > CLIP_Z_BEHIND_MAX {
            return true;
        }
        if clip_z > CLIP_Z_NEAR_PLANE && (clip_x < -CLIP_X_LIMIT || clip_x > CLIP_X_LIMIT) {
            return true;
        }
    } else {
        let max_clip_z = PROJ_AZ + (CLIP_Z_BEHIND_MAX - PROJ_AZ) * widen.h;
        if clip_z > max_clip_z {
            return true;
        }
        if clip_z > CLIP_Z_NEAR_PLANE {
            // `clip_x = m00 * vx + 2048 * vz`. Remove the unscaled `2048 * vz`
            // screen-center term so left and right bounds stay symmetric and
            // widen automatically with `1 / m00`.
            let centered_x = clip_x - 2048.0 * clip_w;
            if centered_x < -CLIP_X_LIMIT || centered_x > CLIP_X_LIMIT {
                return true;
            }
            behind_near_plane = true;
        }
    }

    let dist_xz_sq = dx * dx + dz * dz;
    let h_sq = widen.h * widen.h;

    if !behind_near_plane && dist_xz_sq > NEAR_SKIP_SQ * h_sq {
        let p = mul_mat4_vec4(&rt.mem, WORLD_SCREEN, read_vec4(&rt.mem, obj.wrapping_add(OBJ_POS)));
        if widen.is_widened() && p[3] <= 0.28 {
            // Origin sits behind/on the camera plane in `WORLD_SCREEN`; avoid
            // dividing by `<= 0` (which flips signs) and test unshifted X instead.
            let centered_x = p[0] - 2048.0 * p[3];
            if centered_x < -CLIP_X_LIMIT || centered_x > CLIP_X_LIMIT {
                return true;
            }
        } else {
            let q = 1.0 / p[3];
            let sx = (p[0] * q * 16.0) as i32;
            let sy = (p[1] * q * 16.0) as i32;

            let visible = if dist_xz_sq > profile.far_tier_sq * h_sq {
                let x_half = scaled_margin(profile.far_x_margin, widen.h);
                let y_neg = scaled_margin(profile.far_y_neg_margin, widen.v);
                let y_pos = scaled_margin(profile.far_y_pos_margin, widen.v);
                in_box(sx, sy, GS_CENTER - x_half, GS_CENTER + x_half, GS_CENTER - y_neg, GS_CENTER + y_pos)
            } else {
                let x_half = scaled_margin(profile.mid_margin, widen.h);
                let y_half = scaled_margin(profile.mid_margin, widen.v);
                in_box(sx, sy, GS_CENTER - x_half, GS_CENTER + x_half, GS_CENTER - y_half, GS_CENTER + y_half)
            };
            if !visible {
                return true;
            }
        }
    }

    let dy = cam_y - obj_y;
    let dist_3d_sq = dist_xz_sq + dy * dy;
    draw_dist_sq <= dist_3d_sq
}

fn scaled_margin(base: i32, scale: f32) -> i32 {
    (f64::from(base) * f64::from(scale)).round() as i32
}

fn in_box(x: i32, y: i32, x_min: i32, x_max: i32, y_min: i32, y_max: i32) -> bool {
    x >= x_min && x <= x_max && y >= y_min && y <= y_max
}

fn read_f32(mem: &Memory, addr: u32) -> f32 {
    f32::from_bits(mem.read32(addr))
}

fn read_vec4(mem: &Memory, addr: u32) -> [f32; 4] {
    [
        read_f32(mem, addr),
        read_f32(mem, addr.wrapping_add(4)),
        read_f32(mem, addr.wrapping_add(8)),
        read_f32(mem, addr.wrapping_add(12)),
    ]
}

/// Multiplies column-major 4x4 matrix at `mat_addr` by column vector `v`.
fn mul_mat4_vec4(mem: &Memory, mat_addr: u32, v: [f32; 4]) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for (col, &vc) in v.iter().enumerate() {
        let base = mat_addr.wrapping_add((col * 16) as u32);
        for (row, dst) in out.iter_mut().enumerate() {
            *dst += read_f32(mem, base.wrapping_add((row * 4) as u32)) * vc;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_GP: u32 = 0x0036_0B70;
    const TEST_OBJ: u32 = 0x0025_0000;

    /// Writes a standard Eternal Ring `ViewScreen` matrix (identity `WorldView`,
    /// camera at origin looking along +Z) into both `WORLD_SCREEN` and `WORLD_SCREEN_2`.
    fn setup_scene(rt: &mut Runtime, aspect: f32, fov_scale: f32, draw_dist: f32) -> Ctx {
        rt.set_aspect_ratio(aspect);
        rt.set_fov_scale(fov_scale);

        let ax = 512.0 * aspect_x_scale(aspect) / fov_scale;
        let ay = 256.0 / fov_scale;
        let nearz = 1.0f32;
        let farz = 65536.0f32;
        let zmax = 16_777_215.0f32;
        let denom = farz - nearz;
        let cz = (-zmax * nearz) / denom;
        let az = farz * nearz * zmax / denom;
        let mat: [f32; 16] = [ax, 0.0, 0.0, 0.0, 0.0, ay, 0.0, 0.0, 2048.0, 2048.0, cz, 1.0, 0.0, 0.0, az, 0.0];
        for base in [WORLD_SCREEN, WORLD_SCREEN_2] {
            for (i, v) in mat.iter().enumerate() {
                rt.mem.write32(base + (i * 4) as u32, v.to_bits());
            }
        }
        // Camera at (0, 0, 0).
        for i in 0..3 {
            rt.mem.write32(CAMERA_POS + i * 4, 0.0f32.to_bits());
        }
        rt.mem.write32(TEST_GP.wrapping_add(GP_DRAW_DIST), draw_dist.to_bits());
        rt.mem.write32(TEST_GP.wrapping_add(GP_DRAW_DIST_SQ), (draw_dist * draw_dist).to_bits());

        let mut ctx = Ctx::new();
        ctx.gpr[reg::GP].lo = u64::from(TEST_GP);
        ctx.gpr[reg::A0].lo = u64::from(TEST_OBJ);
        ctx
    }

    fn set_obj(rt: &mut Runtime, pos: [f32; 3], flags: u16, radius: f32) {
        rt.mem.write16(TEST_OBJ + OBJ_FLAGS, flags);
        rt.mem.write32(TEST_OBJ + OBJ_RADIUS, radius.to_bits());
        for base in [TEST_OBJ + OBJ_MAT_COL3, TEST_OBJ + OBJ_POS] {
            rt.mem.write32(base, pos[0].to_bits());
            rt.mem.write32(base + 4, pos[1].to_bits());
            rt.mem.write32(base + 8, pos[2].to_bits());
            rt.mem.write32(base + 12, 1.0f32.to_bits());
        }
    }

    #[test]
    fn map_cull_respects_draw_distance_and_flag() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let mut ctx = setup_scene(&mut rt, 16.0 / 9.0, 1.0, 3000.0);

        set_obj(&mut rt, [0.0, 0.0, 3500.0], 0, 50.0);
        cull_map(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 1);
        assert_eq!(rt.mem.read16(TEST_OBJ + OBJ_FLAGS) & FLAG_DIST_CULLED, FLAG_DIST_CULLED);

        set_obj(&mut rt, [0.0, 0.0, 2000.0], FLAG_DIST_CULLED, 50.0);
        cull_map(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 0);
        assert_eq!(rt.mem.read16(TEST_OBJ + OBJ_FLAGS) & FLAG_DIST_CULLED, 0);
    }

    #[test]
    fn map_cull_keeps_wide_edge_chunk_visible_in_widescreen() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        // Large chunk origin at (vx = 1265, vz = 100): dist_xz = 1269 > 1200.
        // In 4:3 this chunk is off-screen and culled; in 16:9 its inner geometry
        // extends into the wider viewport and must stay visible.
        let mut ctx43 = setup_scene(&mut rt, 4.0 / 3.0, 1.0, 5000.0);
        set_obj(&mut rt, [1265.0, 0.0, 100.0], 0, 50.0);
        cull_map(&mut ctx43, &mut rt);
        assert_eq!(ctx43.gpr[reg::V0].lo, 1, "4:3 keeps original edge culling");

        let mut ctx169 = setup_scene(&mut rt, 16.0 / 9.0, 1.0, 5000.0);
        set_obj(&mut rt, [1265.0, 0.0, 100.0], 0, 50.0);
        cull_map(&mut ctx169, &mut rt);
        assert_eq!(ctx169.gpr[reg::V0].lo, 0, "16:9 keeps wide-edge chunk visible");

        let mut ctx219 = setup_scene(&mut rt, 21.0 / 9.0, 1.35, 5000.0);
        set_obj(&mut rt, [2400.0, 0.0, 100.0], 0, 50.0);
        cull_map(&mut ctx219, &mut rt);
        assert_eq!(ctx219.gpr[reg::V0].lo, 0, "21:9 + 1.35x FOV keeps ultrawide edge chunk visible");
    }

    #[test]
    fn map_cull_behind_near_plane_is_symmetric_in_widescreen() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        // Chunk slightly behind the camera plane (vz = -600) on left vs right (vx = ±400).
        // With original `|m00*vx + 2048*vz| > 1024000`, reducing `m00` in widescreen
        // pushed +400 past -1024000 and falsely culled the right side.
        let mut ctx = setup_scene(&mut rt, 21.0 / 9.0, 1.35, 5000.0);
        for vx in [-400.0f32, 400.0f32, -1400.0f32, 1400.0f32] {
            set_obj(&mut rt, [vx, 0.0, -600.0], 0, 50.0);
            cull_map(&mut ctx, &mut rt);
            assert_eq!(ctx.gpr[reg::V0].lo, 0, "vx={vx} at vz=-600 should stay visible in ultrawide");
        }

        // Far behind the camera plane is still culled.
        set_obj(&mut rt, [0.0, 0.0, -3000.0], 0, 50.0);
        cull_map(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 1);
    }

    #[test]
    fn prop_cull_widens_for_widescreen_and_fov() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let mut ctx43 = setup_scene(&mut rt, 4.0 / 3.0, 1.0, 6000.0);
        set_obj(&mut rt, [2200.0, 0.0, 1000.0], 0, 50.0);
        cull_prop(&mut ctx43, &mut rt);
        // At 4:3: dist=2417 > 2400 (far tier), sx=(512*2.2+2048)*16 = 50790 > 49152 -> culled.
        assert_eq!(ctx43.gpr[reg::V0].lo, 1);

        let mut ctx169 = setup_scene(&mut rt, 16.0 / 9.0, 1.0, 6000.0);
        set_obj(&mut rt, [2200.0, 0.0, 1000.0], 0, 50.0);
        cull_prop(&mut ctx169, &mut rt);
        assert_eq!(ctx169.gpr[reg::V0].lo, 0, "16:9 keeps wide prop visible");
    }

    #[test]
    fn object_cull_preserves_large_radius_bypass_and_far_lod_flag() {
        let mut rt = Runtime::new(&[], &[], "").unwrap();
        let mut ctx = setup_scene(&mut rt, 16.0 / 9.0, 1.0, 6000.0);

        // Large object (radius >= 200) is never culled and keeps existing flags.
        set_obj(&mut rt, [4000.0, 0.0, 50.0], FLAG_FAR_LOD, 250.0);
        cull_object(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 0);
        assert_eq!(rt.mem.read16(TEST_OBJ + OBJ_FLAGS) & FLAG_FAR_LOD, FLAG_FAR_LOD);

        // Distant visible object (dist_xz > 3600) sets FLAG_FAR_LOD.
        set_obj(&mut rt, [0.0, 0.0, 4000.0], 0, 50.0);
        cull_object(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 0);
        assert_eq!(rt.mem.read16(TEST_OBJ + OBJ_FLAGS) & FLAG_FAR_LOD, FLAG_FAR_LOD);

        // Wide-edge dynamic object at dist > 1200 stays visible in 16:9.
        set_obj(&mut rt, [1265.0, 0.0, 100.0], FLAG_FAR_LOD, 50.0);
        cull_object(&mut ctx, &mut rt);
        assert_eq!(ctx.gpr[reg::V0].lo, 0);
        assert_eq!(rt.mem.read16(TEST_OBJ + OBJ_FLAGS) & FLAG_FAR_LOD, 0);
    }
}
