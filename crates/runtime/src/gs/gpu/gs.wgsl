struct DrawParams {
    viewport: vec4<f32>,
    flags: vec4<u32>,
    wrap_u: vec4<i32>,
    wrap_v: vec4<i32>,
    tex_dim: vec4<i32>,
    tex_off: vec4<i32>,
    tex_hd: vec4<i32>,
}

struct ReprojParams {
    proj: vec4<f32>,
}

struct Vu1Batch {
    c0: vec4<f32>,
    c1: vec4<f32>,
    c2: vec4<f32>,
    c3: vec4<f32>,
    n0: vec4<f32>,
    n1: vec4<f32>,
    n2: vec4<f32>,
    l0: vec4<f32>,
    l1: vec4<f32>,
    l2: vec4<f32>,
    amb: vec4<f32>,
    point_pos: vec4<f32>,
    point_col: vec4<f32>,
    fog_tex: vec4<f32>,
    info: vec4<u32>,
}

@group(0) @binding(0) var<uniform> params: DrawParams;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(2) @binding(0) var hw_sampler: sampler;
@group(3) @binding(0) var<uniform> reproj: ReprojParams;
@group(3) @binding(1) var<storage, read> corr: array<mat4x4<f32>>;
@group(3) @binding(2) var<storage, read> vu1_batches: array<Vu1Batch>;
@group(3) @binding(3) var<storage, read> vu1_raw_verts: array<vec4<f32>>;
@group(3) @binding(4) var dst_tex: texture_2d<f32>;

struct VsIn {
    @location(0) pos: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) tex: vec3<f32>,
    @location(3) fog: f32,
}

struct VsOut {
    @builtin(position) clip_pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) tex: vec3<f32>,
    @location(2) fog: f32,
}

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var out: VsOut;
    // PS2 GS samples pixels at integer corners (px, py), while WebGPU samples
    // at pixel centres (px + 0.5, py + 0.5); shift by half a physical pixel.
    // Not with MSAA, where edges on whole pixels must cover every sample:
    // fs_main moves the attributes instead.
    let half_px = select(0.5 / f32(params.tex_dim.z), 0.0, params.tex_dim.w != 0);
    let prov = u32(max(in.pos.w, 0.0) + 0.5);
    if reproj.proj.z != 0.0 && prov > 0u && prov != 2u {
        let count = u32(max(reproj.proj.w, 1.0));
        let idx = select(1u, prov, prov < count);
        let c = corr[idx];
        let is_stq = (params.flags.x & 131072u) != 0u;
        var w: f32;
        if is_stq && abs(in.tex.z) > 1e-7 {
            w = 1.0 / in.tex.z;
        } else {
            let denom = in.pos.z - reproj.proj.y;
            w = reproj.proj.x / select(denom, 1e-6, abs(denom) < 1e-6);
        }
        let ox_px = f32(params.tex_off.z) * (1.0 / 16.0);
        let oy_px = f32(params.tex_off.w) * (1.0 / 16.0);
        let clip = vec4<f32>((in.pos.x + ox_px) * w, (in.pos.y + oy_px) * w, in.pos.z * w, w);
        let clip2 = c * clip;
        let cw2 = clip2.w;
        // Homogeneous WebGPU clip space: lets hardware clip triangles crossing the
        // near plane cleanly and performs exact perspective-correct UV interpolation.
        let out_x = ((clip2.x + (half_px - ox_px) * cw2) / params.viewport.x) * 2.0 - cw2;
        let out_y = cw2 - ((clip2.y + (half_px - oy_px) * cw2) / params.viewport.y) * 2.0;
        let raw_z = clip2.z / params.viewport.z;
        // Clamp far-plane vertices (e.g. rotating skybox corners) at 0 instead of
        // clipping them away, while preserving hardware near-plane clipping (z <= w).
        let out_z = select(raw_z, max(raw_z, 0.0), cw2 > 0.0);
        out.clip_pos = vec4<f32>(out_x, out_y, out_z, cw2);
        out.color = in.color;
        out.tex = select(in.tex, vec3<f32>(in.tex.xy * w, 1.0), is_stq);
        out.fog = in.fog;
        return out;
    }
    let ndc_x = ((in.pos.x + half_px) / params.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - ((in.pos.y + half_px) / params.viewport.y) * 2.0;
    let ndc_z = clamp(in.pos.z / params.viewport.z, 0.0, 1.0);
    // Keep clip_pos.w = 1.0 so GPU interpolates STQ, RGBA and fog linearly in
    // screen space just like the PS2 GS; perspective division happens in fs_main.
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, ndc_z, 1.0);
    out.color = in.color;
    out.tex = in.tex;
    out.fog = in.fog;
    return out;
}

fn vu1_clip_pos(b: Vu1Batch, stride: u32, idx: u32) -> vec4<f32> {
    let p = vu1_raw_verts[b.info.x + idx * stride];
    return b.c0 * p.x + b.c1 * p.y + b.c2 * p.z + b.c3 * p.w;
}

fn vu1_is_culled(clip: vec4<f32>) -> bool {
    if abs(clip.w) < 1e-20 {
        return true;
    }
    let scr = clip.xyz / clip.w;
    let vx = scr.x - 2048.0;
    let vy = scr.y - 2048.0;
    let vz = scr.z;
    return abs(vx) > 2047.0 || abs(vy) > 2047.0 || vz < 0.0 || vz > 16777216.0;
}

fn vu1_ftoi0_byte(v: f32) -> f32 {
    let clamped = clamp(v, -65536.0, 65535.0);
    return f32(bitcast<u32>(i32(clamped)) & 255u);
}

fn vu1_color(b: Vu1Batch, variant: u32, stride: u32, idx: u32) -> vec4<f32> {
    let base = b.info.x + idx * stride;
    if variant == 0u {
        let col = vu1_raw_verts[base + 2u];
        return vec4<f32>(
            vu1_ftoi0_byte(col.x),
            vu1_ftoi0_byte(col.y),
            vu1_ftoi0_byte(col.z),
            vu1_ftoi0_byte(col.w),
        );
    }
    let p = vu1_raw_verts[base];
    let n = vu1_raw_verts[base + 1u];
    let vc = vu1_raw_verts[base + 3u];
    let d = max(b.n0 * n.x + b.n1 * n.y + b.n2 * n.z, vec4<f32>(0.0));
    var col = ((b.l0 * d.x + b.l1 * d.y + b.l2 * d.z) + b.amb) * vc;
    if variant == 2u {
        let dist = length(p.xyz - b.point_pos.xyz);
        let att = 1.0 - dist * b.point_pos.w;
        col = vec4<f32>(col.xyz + max(b.point_col.xyz * att, vec3<f32>(0.0)), col.w);
    }
    let upper = min(col.xyz, vec3<f32>(255.0));
    return vec4<f32>(
        vu1_ftoi0_byte(upper.x),
        vu1_ftoi0_byte(upper.y),
        vu1_ftoi0_byte(upper.z),
        128.0,
    );
}

@vertex
fn vs_vu1(@builtin(vertex_index) vid: u32, @builtin(instance_index) bid: u32) -> VsOut {
    var out: VsOut;
    let b = vu1_batches[bid];
    let info_y = b.info.y;
    let variant = info_y & 3u;
    let kind = (info_y >> 2u) & 7u;
    let fan_flag = (info_y & 32u) != 0u;
    let gouraud = (info_y & 64u) != 0u;
    let textured = (info_y & 128u) != 0u;
    let stride = select(4u, 3u, variant == 0u);

    let tri = vid / 3u;
    let corner = vid % 3u;
    var i0: u32;
    var i1: u32;
    var i2: u32;
    var k: u32;
    if kind == 3u {
        i0 = tri * 3u;
        i1 = i0 + 1u;
        i2 = i0 + 2u;
        k = i2;
    } else if kind == 4u {
        i0 = tri;
        i1 = tri + 1u;
        i2 = tri + 2u;
        k = i2;
    } else {
        i0 = 0u;
        i1 = tri + 1u;
        i2 = tri + 2u;
        k = i2;
    }

    // Shorter instances share the longest draw's vertex range. Reject
    // whole padding triangles before reading another batch's vertex data.
    if k >= b.info.w {
        out.clip_pos = vec4<f32>(0.0, 0.0, 2.0, 1.0);
        return out;
    }
    let c_k = vu1_clip_pos(b, stride, k);
    let c_km1 = vu1_clip_pos(b, stride, k - 1u);
    let c_km2 = vu1_clip_pos(b, stride, k - 2u);
    var c_0 = c_km2;
    if fan_flag || (kind == 5u && corner == 0u) {
        c_0 = vu1_clip_pos(b, stride, 0u);
    }
    let culled = vu1_is_culled(c_k)
        || vu1_is_culled(c_km1)
        || vu1_is_culled(c_km2)
        || (fan_flag && vu1_is_culled(c_0));
    if culled {
        out.clip_pos = vec4<f32>(0.0, 0.0, 2.0, 1.0);
        out.color = vec4<f32>(0.0);
        out.tex = vec3<f32>(0.0, 0.0, 1.0);
        out.fog = 0.0;
        return out;
    }

    let vidx = select(select(i0, i1, corner == 1u), i2, corner == 2u);
    let c_i0 = select(c_km2, c_0, kind == 5u);
    let clip = select(select(c_i0, c_km1, corner == 1u), c_k, corner == 2u);
    let q = 1.0 / clip.w;
    let fog = floor(max(min(b.fog_tex.x + b.fog_tex.y * q, 255.0), 0.0));
    let col_idx = select(k, vidx, gouraud);
    out.color = vu1_color(b, variant, stride, col_idx);
    out.fog = fog;

    let half_px = select(0.5 / f32(params.tex_dim.z), 0.0, params.tex_dim.w != 0);
    let ox_px = f32(params.tex_off.z) * (1.0 / 16.0);
    let oy_px = f32(params.tex_off.w) * (1.0 / 16.0);
    let a = vu1_raw_verts[b.info.x + vidx * stride + select(2u, 1u, variant == 0u)];
    let prov = b.info.z;
    if reproj.proj.z != 0.0 && prov > 0u && prov != 2u {
        let count = u32(max(reproj.proj.w, 1.0));
        let idx = select(1u, prov, prov < count);
        let clip2 = corr[idx] * clip;
        let cw2 = clip2.w;
        let out_x = ((clip2.x + (half_px - ox_px) * cw2) / params.viewport.x) * 2.0 - cw2;
        let out_y = cw2 - ((clip2.y + (half_px - oy_px) * cw2) / params.viewport.y) * 2.0;
        let raw_z = clip2.z / params.viewport.z;
        let out_z = select(raw_z, max(raw_z, 0.0), cw2 > 0.0);
        out.clip_pos = vec4<f32>(out_x, out_y, out_z, cw2);
        out.tex = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(a.x * b.fog_tex.z, a.y * b.fog_tex.w, a.z), textured);
        return out;
    }

    let scr = clip.xyz * q;
    let qx = trunc(scr.x * 16.0) * (1.0 / 16.0);
    let qy = trunc(scr.y * 16.0) * (1.0 / 16.0);
    let qz = min(trunc(scr.z), params.viewport.z);
    let ndc_x = ((qx - ox_px + half_px) / params.viewport.x) * 2.0 - 1.0;
    let ndc_y = 1.0 - ((qy - oy_px + half_px) / params.viewport.y) * 2.0;
    let ndc_z = clamp(qz / params.viewport.z, 0.0, 1.0);
    out.clip_pos = vec4<f32>(ndc_x, ndc_y, ndc_z, 1.0);
    out.tex = select(vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(a.x * q * b.fog_tex.z, a.y * q * b.fog_tex.w, a.z * q), textured);
    return out;
}

fn wrap_coord(i: i32, w: vec4<i32>) -> i32 {
    let mode = w.x;
    if mode == 0 {
        return i & (w.y - 1);
    } else if mode == 1 {
        return clamp(i, 0, w.y - 1);
    } else if mode == 2 {
        return clamp(i, w.z, w.w);
    } else {
        return (i & w.z) | w.w;
    }
}

// `i` in HD texels, `s` of them per PS2 texel: the wrap mode applies to the
// PS2 texel, and clamps stop at the edge of its last HD texel.
fn wrap_coord_hd(i: i32, w: vec4<i32>, s: i32) -> i32 {
    if s == 1 {
        return wrap_coord(i, w);
    }
    if w.x == 1 {
        return clamp(i, 0, w.y * s - 1);
    } else if w.x == 2 {
        return clamp(i, w.z * s, w.w * s + s - 1);
    }
    let t = select(i / s, (i - s + 1) / s, i < 0);
    return wrap_coord(t, w) * s + (i - t * s);
}

fn load_texel(u: i32, v: i32) -> vec4<f32> {
    let x = clamp(wrap_coord_hd(u, params.wrap_u, params.tex_hd.x) + params.tex_off.x, 0, params.tex_dim.x - 1);
    let y = clamp(wrap_coord_hd(v, params.wrap_v, params.tex_hd.y) + params.tex_off.y, 0, params.tex_dim.y - 1);
    return textureLoad(src_tex, vec2<i32>(x, y), 0) * 255.0;
}

fn sample_tex(uv_in: vec2<f32>) -> vec4<f32> {
    let uv = uv_in * params.viewport.w * vec2<f32>(params.tex_hd.xy);
    if (params.flags.x & 2u) != 0u {
        let p = uv - vec2<f32>(0.5, 0.5);
        let p0 = floor(p);
        let f = floor((p - p0) * 16.0) / 16.0;
        let ix = i32(p0.x);
        let iy = i32(p0.y);
        let a = load_texel(ix, iy);
        let b = load_texel(ix + 1, iy);
        let c = load_texel(ix, iy + 1);
        let d = load_texel(ix + 1, iy + 1);
        let top = mix(a, b, f.x);
        let bot = mix(c, d, f.x);
        return floor(mix(top, bot, f.y));
    } else {
        let p = floor(uv);
        return load_texel(i32(p.x), i32(p.y));
    }
}

fn alpha_pass(a: u32, aref: u32, atst: u32) -> bool {
    switch atst {
        case 0u: { return false; }
        case 1u: { return true; }
        case 2u: { return a < aref; }
        case 3u: { return a <= aref; }
        case 4u: { return a == aref; }
        case 5u: { return a >= aref; }
        case 6u: { return a > aref; }
        default: { return a != aref; }
    }
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    let flags = params.flags.x;
    // Interpolation is affine (w = 1), so the value half a pixel up and left,
    // at the GS sample point, is exact. Both MSAA and HW-sample flags are
    // uniform across the draw, so derivatives stay in uniform control flow.
    var color = in.color;
    var tex = in.tex;
    var fog = in.fog;
    if params.tex_dim.w != 0 {
        color = color - (dpdx(in.color) + dpdy(in.color)) * 0.5;
        tex = tex - (dpdx(in.tex) + dpdy(in.tex)) * 0.5;
        fog = fog - (dpdx(in.fog) + dpdy(in.fog)) * 0.5;
    }
    var col = clamp(floor(color + 0.5), vec4<f32>(0.0), vec4<f32>(255.0));

    if (flags & 1u) != 0u {
        let uv = tex.xy / tex.z;
        var texel: vec4<f32>;
        if (flags & 65536u) != 0u {
            let uv_hw = uv * params.viewport.w * vec2<f32>(params.tex_hd.xy)
                / vec2<f32>(max(params.tex_dim.xy, vec2<i32>(1)));
            texel = floor(textureSample(src_tex, hw_sampler, uv_hw) * 255.0 + 0.5);
        } else {
            texel = sample_tex(uv);
        }
        let tfx = (flags >> 8u) & 3u;
        let tcc = (flags & 8u) != 0u;
        let af = col.a;
        var rgb: vec3<f32>;
        if tfx == 1u {
            rgb = texel.rgb;
        } else {
            let add_a = select(0.0, af, tfx >= 2u);
            rgb = min(floor((texel.rgb * col.rgb) / 128.0) + add_a, vec3<f32>(255.0));
        }
        var a_ch: f32;
        if !tcc {
            a_ch = af;
        } else if tfx == 0u {
            a_ch = min(floor((texel.a * af) / 128.0), 255.0);
        } else if tfx == 2u {
            a_ch = min(texel.a + af, 255.0);
        } else {
            a_ch = texel.a;
        }
        col = vec4<f32>(rgb, a_ch);
    }

    if (flags & 4u) != 0u {
        let f = clamp(floor(fog + 0.5), 0.0, 255.0);
        let fc_u = params.flags.w;
        let fog_col = vec3<f32>(
            f32(fc_u & 255u),
            f32((fc_u >> 8u) & 255u),
            f32((fc_u >> 16u) & 255u),
        );
        let rgb = floor((col.rgb * f + fog_col * (255.0 - f)) / 256.0);
        col = vec4<f32>(rgb, col.a);
    }

    if (flags & 32u) != 0u {
        let atst = (flags >> 10u) & 7u;
        let aref = params.flags.y;
        var ok = alpha_pass(u32(col.a), aref, atst);
        if (flags & 64u) != 0u {
            ok = !ok;
        }
        if !ok {
            discard;
        }
    }

    if (flags & 262144u) != 0u {
        let dst_dims = vec2<i32>(textureDimensions(dst_tex, 0));
        let dst_px = clamp(vec2<i32>(floor(in.clip_pos.xy)), vec2<i32>(0), dst_dims - vec2<i32>(1));
        let dst_a = u32(textureLoad(dst_tex, dst_px, 0).a * 255.0 + 0.5);
        let datm = (flags & 524288u) != 0u;
        if ((dst_a & 128u) != 0u) != datm {
            discard;
        }
    }

    if (flags & 1048576u) != 0u && u32(col.a) >= 128u {
        discard;
    }
    if (flags & 2097152u) != 0u && u32(col.a) < 128u {
        discard;
    }

    var rgb_255 = col.rgb;
    var a_val = col.a;
    if (flags & 16u) != 0u {
        a_val = f32(u32(a_val) | 128u);
    }
    var a_out = a_val / 255.0;

    let premul = (flags >> 13u) & 7u;
    if premul == 1u {
        rgb_255 = floor(rgb_255 * col.a / 128.0);
    } else if premul == 2u {
        rgb_255 = floor(rgb_255 * f32(params.flags.z) / 128.0);
    } else if premul == 3u {
        a_out = clamp(col.a / 128.0, 0.0, 1.0);
    } else if premul == 4u {
        rgb_255 = rgb_255 + floor(rgb_255 * col.a / 128.0);
    }
    if (flags & 128u) == 0u && premul != 0u && premul != 3u {
        rgb_255 = rgb_255 - floor(rgb_255 / 256.0) * 256.0;
    }
    let rgb_out = rgb_255 / 255.0;

    return vec4<f32>(rgb_out, a_out);
}
