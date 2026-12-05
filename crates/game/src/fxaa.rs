//! Fullscreen presentation shader with optional FXAA 3.11 edge smoothing and
//! overlay alpha compositing for the PC options menu.

/// WGSL shader for presenting the game picture with optional FXAA.
///
/// Uniform `params`:
/// - `uv_rect`: `[u0, v0, u1, v1]` source sub-rectangle
/// - `texel_flags`: `[1.0 / tex_w, 1.0 / tex_h, fxaa_enabled (0.0 or 1.0), 0.0]`
pub const PRESENT_SHADER: &str = r"
struct PresentParams {
    uv_rect: vec4<f32>,
    texel_flags: vec4<f32>,
}

@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var picture_sampler: sampler;
@group(0) @binding(2) var<uniform> params: PresentParams;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> Varyings {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Varyings;
    out.position = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = mix(params.uv_rect.xy, params.uv_rect.zw, uv);
    return out;
}

fn luma(rgb: vec3<f32>) -> f32 {
    return dot(rgb, vec3<f32>(0.299, 0.587, 0.114));
}

fn fxaa_sample(uv: vec2<f32>, rcp: vec2<f32>) -> vec4<f32> {
    let c_m = textureSample(picture, picture_sampler, uv);
    let c_nw = textureSample(picture, picture_sampler, uv + vec2<f32>(-rcp.x, -rcp.y)).rgb;
    let c_ne = textureSample(picture, picture_sampler, uv + vec2<f32>(rcp.x, -rcp.y)).rgb;
    let c_sw = textureSample(picture, picture_sampler, uv + vec2<f32>(-rcp.x, rcp.y)).rgb;
    let c_se = textureSample(picture, picture_sampler, uv + vec2<f32>(rcp.x, rcp.y)).rgb;

    let l_m = luma(c_m.rgb);
    let l_nw = luma(c_nw);
    let l_ne = luma(c_ne);
    let l_sw = luma(c_sw);
    let l_se = luma(c_se);

    let l_min = min(l_m, min(min(l_nw, l_ne), min(l_sw, l_se)));
    let l_max = max(l_m, max(max(l_nw, l_ne), max(l_sw, l_se)));
    let range = l_max - l_min;
    if range < max(0.0312, l_max * 0.125) {
        return c_m;
    }

    let dir_x = -((l_nw + l_ne) - (l_sw + l_se));
    let dir_y = (l_nw + l_sw) - (l_ne + l_se);
    let dir_reduce = max((l_nw + l_ne + l_sw + l_se) * 0.03125, 1.0 / 128.0);
    let rcp_dir_min = 1.0 / (min(abs(dir_x), abs(dir_y)) + dir_reduce);
    let dir = clamp(vec2<f32>(dir_x, dir_y) * rcp_dir_min, vec2<f32>(-8.0), vec2<f32>(8.0)) * rcp;

    let rgb_a = 0.5 * (
        textureSample(picture, picture_sampler, uv + dir * (1.0 / 3.0 - 0.5)).rgb
        + textureSample(picture, picture_sampler, uv + dir * (2.0 / 3.0 - 0.5)).rgb
    );
    let rgb_b = rgb_a * 0.5 + 0.25 * (
        textureSample(picture, picture_sampler, uv + dir * -0.5).rgb
        + textureSample(picture, picture_sampler, uv + dir * 0.5).rgb
    );
    let l_b = luma(rgb_b);
    let out_rgb = select(rgb_b, rgb_a, l_b < l_min || l_b > l_max);
    return vec4<f32>(out_rgb, c_m.a);
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    if params.texel_flags.z > 0.5 {
        return fxaa_sample(in.uv, params.texel_flags.xy);
    }
    return textureSample(picture, picture_sampler, in.uv);
}
";

/// WGSL shader for alpha-blending the RGBA options menu overlay on top of the
/// game frame.
pub const OVERLAY_SHADER: &str = r"
@group(0) @binding(0) var overlay_tex: texture_2d<f32>;
@group(0) @binding(1) var overlay_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_overlay(@builtin(vertex_index) i: u32) -> Varyings {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Varyings;
    out.position = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_overlay(in: Varyings) -> @location(0) vec4<f32> {
    return textureSample(overlay_tex, overlay_sampler, in.uv);
}
";
