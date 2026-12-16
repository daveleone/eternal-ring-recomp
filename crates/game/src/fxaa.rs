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

fn sample_picture(uv: vec2<f32>) -> vec4<f32> {
    let inset = params.texel_flags.xy * 0.5;
    let pos = clamp(uv, params.uv_rect.xy + inset, params.uv_rect.zw - inset);
    return textureSampleLevel(picture, picture_sampler, pos, 0.0);
}

fn fxaa_sample(uv: vec2<f32>, rcp: vec2<f32>) -> vec4<f32> {
    let c_m = sample_picture(uv);
    let c_nw = sample_picture(uv + vec2<f32>(-rcp.x, -rcp.y)).rgb;
    let c_ne = sample_picture(uv + vec2<f32>(rcp.x, -rcp.y)).rgb;
    let c_sw = sample_picture(uv + vec2<f32>(-rcp.x, rcp.y)).rgb;
    let c_se = sample_picture(uv + vec2<f32>(rcp.x, rcp.y)).rgb;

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
        sample_picture(uv + dir * (1.0 / 3.0 - 0.5)).rgb
        + sample_picture(uv + dir * (2.0 / 3.0 - 0.5)).rgb
    );
    let rgb_b = rgb_a * 0.5 + 0.25 * (
        sample_picture(uv + dir * -0.5).rgb
        + sample_picture(uv + dir * 0.5).rgb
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
    return sample_picture(in.uv);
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

/// Studio-range BT.601, with each plane sampled at its native resolution.
pub const YCBCR_SHADER: &str = r"
@group(0) @binding(0) var y_tex: texture_2d<f32>;
@group(0) @binding(1) var cb_tex: texture_2d<f32>;
@group(0) @binding(2) var cr_tex: texture_2d<f32>;
@group(0) @binding(3) var linear_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> Varyings {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return Varyings(vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0), uv);
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4<f32> {
    let y = (textureSampleLevel(y_tex, linear_sampler, in.uv, 0.0).r - 16.0/255.0) * (255.0/219.0);
    let cb = textureSampleLevel(cb_tex, linear_sampler, in.uv, 0.0).r - 128.0/255.0;
    let cr = textureSampleLevel(cr_tex, linear_sampler, in.uv, 0.0).r - 128.0/255.0;
    return vec4<f32>(y + 1.596027*cr, y - 0.391762*cb - 0.812968*cr, y + 2.017232*cb, 1.0);
}
";

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::naga;
    fn validate(source: &str) {
        let module = naga::front::wgsl::parse_str(source).unwrap_or_else(|e| panic!("{}", e.emit_to_string(source)));
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::empty())
            .validate(&module)
            .unwrap();
    }
    #[test]
    fn present_and_fxaa() {
        validate(PRESENT_SHADER);
    }
    #[test]
    fn ycbcr() {
        validate(YCBCR_SHADER);
    }
    #[test]
    fn overlay() {
        validate(OVERLAY_SHADER);
    }
}
