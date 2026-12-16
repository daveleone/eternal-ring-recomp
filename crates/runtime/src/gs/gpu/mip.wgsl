@group(0) @binding(0) var src_mip: texture_2d<f32>;
@group(0) @binding(1) var dst_mip: texture_storage_2d<rgba8unorm, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_mip(@builtin(global_invocation_id) gid: vec3<u32>) {
    let dst_dim = textureDimensions(dst_mip);
    if gid.x >= dst_dim.x || gid.y >= dst_dim.y {
        return;
    }
    let src_dim = vec2<i32>(textureDimensions(src_mip, 0));
    let base = vec2<i32>(gid.xy) * 2;
    let p00 = clamp(base, vec2<i32>(0), src_dim - vec2<i32>(1));
    let p10 = clamp(base + vec2<i32>(1, 0), vec2<i32>(0), src_dim - vec2<i32>(1));
    let p01 = clamp(base + vec2<i32>(0, 1), vec2<i32>(0), src_dim - vec2<i32>(1));
    let p11 = clamp(base + vec2<i32>(1, 1), vec2<i32>(0), src_dim - vec2<i32>(1));
    let c = (textureLoad(src_mip, p00, 0)
        + textureLoad(src_mip, p10, 0)
        + textureLoad(src_mip, p01, 0)
        + textureLoad(src_mip, p11, 0)) * 0.25;
    textureStore(dst_mip, vec2<i32>(gid.xy), c);
}
