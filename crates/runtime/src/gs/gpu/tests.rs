use super::super::memory::{Swizzle, psm};
use super::super::reg;
use super::pipeline::{BLIT_SHADER, GS_SHADER, MIP_SHADER};
use super::types::*;
use super::*;
use crate::gs::Gs;
use std::sync::OnceLock;
use std::time::Instant;

fn test_device() -> Option<(wgpu::Device, wgpu::Queue)> {
    static SHARED: OnceLock<Option<(wgpu::Device, wgpu::Queue)>> = OnceLock::new();
    SHARED
        .get_or_init(|| {
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: None,
                force_fallback_adapter: false,
                ..Default::default()
            }))
            .ok()?;
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
        })
        .clone()
}

fn setup_64x64(gs: &mut Gs) {
    gs.write_privileged(0x1200_0000, 2); // PMODE: circuit 2
    gs.write_privileged(0x1200_0090, 1 << 9); // DISPFB2: fbp=0, fbw=1 (64 px)
    gs.write_privileged(0x1200_00A0, (63u64 << 32) | (63u64 << 44)); // DISPLAY2: 64x64
    gs.write(reg::FRAME_1, 1 << 16); // fbp=0, fbw=1, CT32
    gs.write(reg::ZBUF_1, 2 | (1u64 << 24)); // zbp=2, Z24, zwrite enabled
    gs.write(reg::SCISSOR_1, (63u64 << 16) | (63u64 << 48));
    gs.write(reg::COLCLAMP, 1);
    gs.write(reg::PRMODECONT, 1);
    gs.write(reg::TEST_1, (1 << 16) | (1 << 17)); // ZTE=1, ZTST=ALWAYS
    // Clear to dark blue with Z=0.
    gs.write(reg::RGBAQ, 0x8020_1008);
    gs.write(reg::PRIM, 6);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));
}

fn max_channel_diff(a: u32, b: u32) -> u32 {
    (0..3)
        .map(|i| {
            let ca = (a >> (i * 8)) & 0xFF;
            let cb = (b >> (i * 8)) & 0xFF;
            ca.abs_diff(cb)
        })
        .max()
        .unwrap()
}

#[test]
fn gpu_matches_software_for_triangles_textures_blends_and_alpha_test() {
    if let Some(differing) = differing_from_software(1, 1) {
        assert!(differing <= 40, "too many differing pixels between SW and GPU GS: {differing}");
    }
}

/// Edges blend with MSAA (2x alone differs at about 70 pixels, with MSAA
/// about 95); inside them the two must still agree.
#[test]
fn gpu_with_msaa_matches_software_inside_edges() {
    if let Some(differing) = differing_from_software(2, 4) {
        assert!(differing <= 120, "too many differing pixels between SW and GPU GS with MSAA: {differing}");
    }
}

fn differing_from_software(scale: u32, msaa: u32) -> Option<usize> {
    let (device, queue) = test_device()?;
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, scale);
    hw.set_gpu_msaa(msaa);

    let run_scene = |gs: &mut Gs| {
        setup_64x64(gs);
        // Upload a 4x4 PSMCT32 texture at block 128 (page 4) with cutout alpha.
        gs.write(reg::BITBLTBUF, (128u64 << 32) | (1u64 << 48));
        gs.write(reg::TRXPOS, 0);
        gs.write(reg::TRXREG, 4 | (4u64 << 32));
        gs.write(reg::TRXDIR, 0);
        for i in 0..8u64 {
            let p0 = if i % 2 == 0 { 0xFF40_80C0u64 } else { 0x8040_80C0u64 };
            let p1 = 0x80E0_6020u64;
            gs.write(reg::HWREG, p0 | (p1 << 32));
        }
        // Depth-tested textured Gouraud triangle with cutout alpha test (ATST=<, AREF=255).
        gs.write(reg::TEX0_1, 128 | (1 << 14) | (2 << 26) | (2 << 30) | (1 << 34));
        gs.write(reg::TEX1_1, 0);
        gs.write(reg::CLAMP_1, 0);
        gs.write(reg::TEST_1, 1 | (2 << 1) | (255 << 4) | (1 << 16) | (2 << 17));
        gs.write(reg::PRIM, 3 | (1 << 3) | (1 << 4)); // tri + gouraud + textured
        let tri = [
            (8, 8, 500u64, 0x8080_8080u64, 0.01f32, 0.01f32),
            (56, 8, 500u64, 0x8080_40C0u64, 0.99f32, 0.01f32),
            (32, 56, 500u64, 0x8040_8080u64, 0.51f32, 0.99f32),
        ];
        for (x, y, z, rgba, s, t) in tri {
            gs.write(reg::ST, u64::from(s.to_bits()) | (u64::from(t.to_bits()) << 32));
            gs.write(reg::RGBAQ, rgba | (u64::from(1.0f32.to_bits()) << 32));
            gs.write(reg::XYZ2, ((x << 4) as u64) | (((y << 4) as u64) << 16) | (z << 32));
        }
        // Additive blended sprite on top: (Cs - 0) * As + Cd.
        gs.write(reg::TEST_1, (1 << 16) | (1 << 17));
        gs.write(reg::ALPHA_1, (2 << 2) | (1 << 6));
        gs.write(reg::RGBAQ, 0x4020_4060);
        gs.write(reg::PRIM, 6 | (1 << 6));
        gs.write(reg::XYZ2, (16 << 4) | ((16 << 4) << 16) | (1000u64 << 32));
        gs.write(reg::XYZ2, (48 << 4) | ((48 << 4) << 16) | (1000u64 << 32));
        // Subtractive blended sprite: (0 - Cs) * As + Cd.
        gs.write(reg::ALPHA_1, 2 | (1 << 6));
        gs.write(reg::RGBAQ, 0x4010_1010);
        gs.write(reg::XYZ2, (20 << 4) | ((20 << 4) << 16) | (1000u64 << 32));
        gs.write(reg::XYZ2, (44 << 4) | ((44 << 4) << 16) | (1000u64 << 32));
    };

    run_scene(&mut sw);
    run_scene(&mut hw);

    let f_sw = sw.display().unwrap();
    let f_hw = hw.display().unwrap();
    assert_eq!((f_sw.width, f_sw.height), (f_hw.width, f_hw.height));
    let mut differing = 0usize;
    for (i, (&a, &b)) in f_sw.pixels.iter().zip(&f_hw.pixels).enumerate() {
        let (x, y) = (i % 64, i / 64);
        // Allow minor edge/rounding tolerance (±2) on diagonal rasterisation boundaries.
        if max_channel_diff(a, b) > 2 {
            differing += 1;
            if differing <= 5 {
                eprintln!("diff at ({x},{y}): sw=0x{a:08X} hw=0x{b:08X}");
            }
        }
    }
    Some(differing)
}

#[test]
fn gpu_upload_and_readback_roundtrip() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    setup_64x64(&mut hw);
    // Upload a 4x2 strip directly into the framebuffer at (4, 4).
    hw.write(reg::BITBLTBUF, 1u64 << 48); // dbp=0, dbw=1, CT32
    hw.write(reg::TRXPOS, (4u64 << 32) | (4u64 << 48));
    hw.write(reg::TRXREG, 4 | (2u64 << 32));
    hw.write(reg::TRXDIR, 0);
    for _ in 0..4 {
        hw.write(reg::HWREG, 0x80AA_BBCC | (0x8011_2233u64 << 32));
    }
    let frame = hw.display().unwrap();
    assert_eq!(frame.pixels[4 * 64 + 4] & 0xFF_FFFF, 0xAA_BBCC);
    assert_eq!(frame.pixels[4 * 64 + 5] & 0xFF_FFFF, 0x11_2233);
}

#[test]
fn display_texture_stays_frozen_when_rt_is_cleared_next_frame() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device.clone(), queue.clone(), 1);
    setup_64x64(&mut hw);

    // Draw a solid red sprite covering the framebuffer.
    hw.write(reg::PRIM, 6);
    hw.write(reg::RGBAQ, 0x8000_00FF | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, 0);
    hw.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));

    // Snapshot at vblank (as the window thread receives it).
    let shown = hw.display_texture().unwrap();

    // Immediately clear the live render target to black on the next frame
    // before the window thread renders `shown`.
    hw.write(reg::RGBAQ, 0x8000_0000 | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, 0);
    hw.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));
    hw.flush();

    // Read back the first pixel of `shown.texture`: it must still be red.
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test_present_readback"),
        size: 256 * 64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        shown.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(64) },
        },
        wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().unwrap();
    let px = u32::from_le_bytes(data[..4].try_into().unwrap());
    assert_eq!(px & 0xFF_FFFF, 0x00_00FF, "presented texture was overwritten by next frame's black clear");
}

#[test]
fn end_of_vram_clut_upload_preserves_scaled_fb0() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device.clone(), queue.clone(), 2);
    setup_64x64(&mut hw);

    // Draw a 0.5-logical-pixel (1-physical-pixel at 2x) red stripe at x = 0..0.5
    // next to blue at x = 0.5..1.0 so any 2x->1x->2x downsample/reupload destroys it.
    hw.write(reg::PRIM, 6);
    hw.write(reg::RGBAQ, 0x8000_00FF | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, 0);
    hw.write(reg::XYZ2, 8 | ((64 << 4) << 16));
    hw.write(reg::RGBAQ, 0x80FF_0000 | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, 8);
    hw.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));

    // Upload a 16x16 PSMCT32 CLUT to block 16380 (blocks 28..31 of page 511).
    hw.write(reg::BITBLTBUF, (16380u64 << 32) | (1u64 << 48));
    hw.write(reg::TRXPOS, 0);
    hw.write(reg::TRXREG, 16 | (16u64 << 32));
    hw.write(reg::TRXDIR, 0);
    for _ in 0..128 {
        hw.write(reg::HWREG, 0x80FF_FFFF_80FF_FFFF);
    }

    let shown = hw.display_texture().unwrap();
    assert_eq!((shown.width, shown.height), (128, 128));
    let staging = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("test_clut_fb0_readback"),
        size: 512 * 128,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
    encoder.copy_texture_to_buffer(
        shown.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(512), rows_per_image: Some(128) },
        },
        wgpu::Extent3d { width: 128, height: 128, depth_or_array_layers: 1 },
    );
    queue.submit([encoder.finish()]);
    let slice = staging.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().unwrap();
    let px0 = u32::from_le_bytes(data[0..4].try_into().unwrap()) & 0xFF_FFFF;
    let px1 = u32::from_le_bytes(data[4..8].try_into().unwrap()) & 0xFF_FFFF;
    assert_eq!(px0, 0x00_00FF, "left half-pixel should stay pure red at 2x");
    assert_eq!(px1, 0xFF_0000, "right half-pixel should stay pure blue at 2x");
}

const RED: u32 = 0x00_00FF;
const CLEAR: u32 = 0x20_1008;
const UPLOADED: u32 = 0xAA_BBCC;

/// Red over the left half of the 64x64 frame `setup_64x64` clears.
fn draw_left_half_red(gs: &mut Gs) {
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x8000_00FF | (u64::from(1.0f32.to_bits()) << 32));
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (32 << 4) | ((64 << 4) << 16));
}

/// A 4x2 strip at (4, 4), straight into the frame.
fn upload_strip(gs: &mut Gs) {
    gs.write(reg::BITBLTBUF, 1u64 << 48);
    gs.write(reg::TRXPOS, (4u64 << 32) | (4u64 << 48));
    gs.write(reg::TRXREG, 4 | (2u64 << 32));
    gs.write(reg::TRXDIR, 0);
    for _ in 0..4 {
        gs.write(reg::HWREG, 0x80AA_BBCC | (0x80AA_BBCCu64 << 32));
    }
}

fn assert_picture(gs: &mut Gs, uploaded: bool) {
    let scale = gs.gpu_scale();
    let shown = gs.display_texture().unwrap();
    assert_eq!((shown.width, shown.height), (64 * scale, 64 * scale));
    let frame = gs.display().unwrap();
    let px = |x: usize, y: usize| frame.pixels[y * 64 + x] & 0xFF_FFFF;
    assert_eq!(px(0, 0), RED, "scale {scale}, msaa {}", gs.gpu_msaa());
    assert_eq!(px(20, 50), RED);
    assert_eq!(px(40, 10), CLEAR);
    assert_eq!(px(63, 63), CLEAR);
    if uploaded {
        assert_eq!(px(4, 4), UPLOADED);
        assert_eq!(px(7, 5), UPLOADED);
    }
}

#[test]
fn resolution_scale_changes_while_running() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    setup_64x64(&mut hw);
    draw_left_half_red(&mut hw);
    assert_picture(&mut hw, false);
    // Drawn and not yet read back: the change must keep it.
    draw_left_half_red(&mut hw);
    hw.set_gpu_scale(1);
    assert_eq!(hw.gpu_scale(), 1);
    assert_picture(&mut hw, false);
    hw.set_gpu_scale(3);
    upload_strip(&mut hw);
    assert_picture(&mut hw, true);
    setup_64x64(&mut hw);
    draw_left_half_red(&mut hw);
    assert_picture(&mut hw, false);
    hw.set_gpu_scale(9);
    assert_eq!(hw.gpu_scale(), 4);
}

#[test]
fn msaa_draws_uploads_presents_and_toggles() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_msaa(4);
    assert_eq!(hw.gpu_msaa(), 4);
    setup_64x64(&mut hw);
    draw_left_half_red(&mut hw);
    upload_strip(&mut hw);
    assert_picture(&mut hw, true);

    // A depth-tested triangle, then a taller scissor that grows the target.
    hw.write(reg::TEST_1, (1 << 16) | (2 << 17));
    hw.write(reg::PRIM, 3);
    for (x, y) in [(40u64, 20u64), (60, 20), (50, 40)] {
        hw.write(reg::XYZ2, (x << 4) | ((y << 4) << 16) | (100u64 << 32));
    }
    hw.write(reg::SCISSOR_1, (63u64 << 16) | (127u64 << 48));
    hw.write(reg::PRIM, 6);
    hw.write(reg::XYZ2, (100u64 << 4) << 16);
    hw.write(reg::XYZ2, (8 << 4) | ((104u64 << 4) << 16));
    hw.write(reg::SCISSOR_1, (63u64 << 16) | (63u64 << 48));
    let frame = hw.display().unwrap();
    assert_eq!(frame.pixels[0] & 0xFF_FFFF, RED, "kept when the target grew");
    assert_eq!(frame.pixels[4 * 64 + 4] & 0xFF_FFFF, UPLOADED);
    assert_eq!(frame.pixels[30 * 64 + 50] & 0xFF_FFFF, RED, "the triangle");

    setup_64x64(&mut hw);
    draw_left_half_red(&mut hw);
    upload_strip(&mut hw);
    hw.set_gpu_msaa(1);
    assert_eq!(hw.gpu_msaa(), 1);
    assert_picture(&mut hw, true);
    setup_64x64(&mut hw);
    draw_left_half_red(&mut hw);
    hw.set_gpu_msaa(4);
    hw.set_gpu_scale(1);
    assert_picture(&mut hw, false);
    draw_left_half_red(&mut hw);
    upload_strip(&mut hw);
    assert_picture(&mut hw, true);
    hw.set_gpu_msaa(2);
    assert_eq!(hw.gpu_msaa(), 1);
}

#[test]
fn anisotropy_setting_rounds_and_survives_live_toggles() {
    let mut sw = Gs::default();
    sw.set_gpu_anisotropy(16);
    assert_eq!(sw.gpu_anisotropy(), 1, "no GPU, no anisotropic filtering");
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    assert_eq!(hw.gpu_anisotropy(), 1, "off by default");
    for (asked, got) in
        [(0, 1), (1, 1), (2, 2), (3, 2), (4, 4), (7, 4), (8, 8), (12, 8), (16, 16), (17, 16), (u16::MAX, 16)]
    {
        hw.set_gpu_anisotropy(asked);
        assert_eq!(hw.gpu_anisotropy(), got, "asked for {asked}");
    }
    hw.set_gpu_anisotropy(1);
    setup_64x64(&mut hw);
    for level in [8, 16, 1] {
        // Drawn, uploaded and not yet read back: the change must keep both.
        draw_left_half_red(&mut hw);
        upload_strip(&mut hw);
        hw.set_gpu_anisotropy(level);
        assert_eq!(hw.gpu_anisotropy(), level);
        assert_picture(&mut hw, true);
    }
}

/// A 16x16 black and white checkerboard at block 128, white where x + y is even.
fn upload_checkerboard(gs: &mut Gs) {
    gs.write(reg::BITBLTBUF, (128u64 << 32) | (1u64 << 48));
    gs.write(reg::TRXPOS, 0);
    gs.write(reg::TRXREG, 16 | (16u64 << 32));
    gs.write(reg::TRXDIR, 0);
    for y in 0..16u64 {
        let texel = |x: u64| if (x + y).is_multiple_of(2) { 0x80FF_FFFFu64 } else { 0x8000_0000 };
        for x in (0..16).step_by(2) {
            gs.write(reg::HWREG, texel(x) | (texel(x + 1) << 32));
        }
    }
}

/// The checkerboard as a decal UV sprite `size` pixels square at `(x, y)`,
/// spanning `texels` texels from the first texel centre.
fn draw_checker(gs: &mut Gs, (x, y): (u64, u64), size: u64, texels: u64, clamp: u64, bilinear: bool) {
    gs.write(reg::TEX0_1, 128 | (1 << 14) | (4 << 26) | (4 << 30) | (1 << 34) | (1 << 35));
    gs.write(reg::TEX1_1, if bilinear { (1 << 5) | (1 << 6) } else { 0 });
    gs.write(reg::CLAMP_1, clamp);
    gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 8));
    gs.write(reg::UV, 8 | (8 << 16));
    gs.write(reg::XYZ2, (x << 4) | ((y << 4) << 16));
    let end = texels * 16 + 8;
    gs.write(reg::UV, end | (end << 16));
    gs.write(reg::XYZ2, ((x + size) << 4) | (((y + size) << 4) << 16));
}

const REPEAT_MIN: (u64, u64) = (0, 0);
const CLAMP_MIN: (u64, u64) = (16, 0);
const REGION_CLAMP_MIN: (u64, u64) = (32, 0);
const POINT_MIN: (u64, u64) = (48, 0);
const ONE_TO_ONE: (u64, u64) = (0, 16);

fn checker_scene(gs: &mut Gs) {
    setup_64x64(gs);
    upload_checkerboard(gs);
    let clamp = 1 | (1 << 2);
    let region_clamp = 2 | (2 << 2) | (15 << 14) | (15 << 34);
    // Each pixel steps 4 texels: level 0 aliases to white, level 2 is grey.
    draw_checker(gs, REPEAT_MIN, 8, 32, 0, true);
    draw_checker(gs, CLAMP_MIN, 4, 16, clamp, true);
    draw_checker(gs, REGION_CLAMP_MIN, 4, 16, region_clamp, true);
    draw_checker(gs, POINT_MIN, 4, 16, 0, false);
    draw_checker(gs, ONE_TO_ONE, 16, 16, 0, true);
}

fn cached_mip_levels(gs: &Gs) -> Vec<u32> {
    gs.gpu.as_ref().unwrap().tex_cache.values().map(|t| t.res.texture.mip_level_count()).collect()
}

fn region(frame: &[u32], (x0, y0): (u64, u64), size: u64) -> Vec<u32> {
    let (x0, y0, size) = (x0 as usize, y0 as usize, size as usize);
    (y0..y0 + size).flat_map(|y| (x0..x0 + size).map(move |x| frame[y * 64 + x] & 0xFF_FFFF)).collect()
}

fn assert_aliased(frame: &[u32], at: (u64, u64), size: u64, what: &str) {
    for px in region(frame, at, size) {
        let r = px & 0xFF;
        assert!(r >= 200 || r <= 55, "{what}: 0x{px:06X} should be a raw black or white texel");
    }
}

fn assert_grey(frame: &[u32], at: (u64, u64), size: u64, what: &str) {
    for px in region(frame, at, size) {
        for c in [px & 0xFF, (px >> 8) & 0xFF, (px >> 16) & 0xFF] {
            assert!((100..=156).contains(&c), "{what}: 0x{px:06X} should be the mipmapped grey");
        }
    }
}

#[test]
fn anisotropic_filtering_mipmaps_hardware_wraps_and_keeps_the_rest_exact() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);
    let mut frames = Vec::new();
    for level in [1u16, 8, 16, 1] {
        let had_mips = cached_mip_levels(&hw).iter().any(|&n| n > 1);
        hw.set_gpu_anisotropy(level);
        if had_mips != (level > 1) {
            assert!(cached_mip_levels(&hw).is_empty(), "textures rebuild when mips come or go");
        }
        checker_scene(&mut hw);
        let frame = hw.display().unwrap().pixels;
        let levels = cached_mip_levels(&hw);
        assert!(!levels.is_empty());
        let want = if level > 1 { 5 } else { 1 };
        assert!(levels.iter().all(|&n| n == want), "level {level}: mip levels {levels:?}");

        if level > 1 {
            assert_grey(&frame, REPEAT_MIN, 8, "REPEAT minified");
            assert_grey(&frame, CLAMP_MIN, 4, "CLAMP minified");
        } else {
            assert_aliased(&frame, REPEAT_MIN, 8, "REPEAT minified, AF off");
            assert_aliased(&frame, CLAMP_MIN, 4, "CLAMP minified, AF off");
        }
        assert_aliased(&frame, POINT_MIN, 4, "point filtered");
        assert_aliased(&frame, ONE_TO_ONE, 16, "bilinear 1:1");
        frames.push(frame);
    }
    let off = &frames[0];
    for on in &frames[1..3] {
        for (at, what) in [(REGION_CLAMP_MIN, "REGION_CLAMP"), (POINT_MIN, "point filtered")] {
            assert_eq!(region(on, at, 4), region(off, at, 4), "{what} stays exact PS2 sampling");
        }
    }
    assert!(frames[3] == frames[0], "turning AF back off restores the exact picture");
}

/// A `16x16` texture's 4x replacement whose texels encode their own
/// coordinates, `(4x, 4y, 0x40)`, in a fresh pack folder.
fn hd_checker_pack(tag: &str) -> std::path::PathBuf {
    use super::super::texpack::{content_hash, encode_png};
    let dir = std::env::temp_dir().join(format!("er-hd-pack-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("pack")).unwrap();
    let ps2: Vec<u8> = (0..16 * 16)
        .flat_map(|i| if (i % 16 + i / 16) % 2 == 0 { [0xFF, 0xFF, 0xFF, 0x80] } else { [0, 0, 0, 0x80] })
        .collect();
    let hd: Vec<u8> = (0..64 * 64u32).flat_map(|i| [(i % 64 * 4) as u8, (i / 64 * 4) as u8, 0x40, 0x80]).collect();
    let name = format!("{:016x}_64x64.png", content_hash(16, 16, &ps2));
    std::fs::write(dir.join("pack").join(name), encode_png(64, 64, &hd).unwrap()).unwrap();
    dir
}

/// A decal sprite of the checkerboard, `size` pixels square at `(x, y)`,
/// from texel `(u0, v0)` across `texels` texels.
fn draw_hd_sprite(gs: &mut Gs, (x, y): (u64, u64), size: u64, (u0, v0): (u64, u64), texels: u64, clamp: u64) {
    gs.write(reg::TEX0_1, 128 | (1 << 14) | (4 << 26) | (4 << 30) | (1 << 34) | (1 << 35));
    gs.write(reg::TEX1_1, 0);
    gs.write(reg::CLAMP_1, clamp);
    gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 8));
    gs.write(reg::UV, (u0 * 16) | ((v0 * 16) << 16));
    gs.write(reg::XYZ2, (x << 4) | ((y << 4) << 16));
    gs.write(reg::UV, ((u0 + texels) * 16) | (((v0 + texels) * 16) << 16));
    gs.write(reg::XYZ2, ((x + size) << 4) | (((y + size) << 4) << 16));
}

#[test]
fn hd_texture_packs_replace_at_native_resolution_through_every_wrap_mode() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let dir = hd_checker_pack("wrap");
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);
    hw.set_gpu_texture_packs(super::super::texpack::TexturePackConfig {
        replace_dir: dir.clone(),
        replace: true,
        dump_dir: None,
    });
    let scene = |hw: &mut Gs| {
        setup_64x64(hw);
        upload_checkerboard(hw);
        // 32 pixels across 8 texels: one pixel per HD texel.
        draw_hd_sprite(hw, (0, 0), 32, (0, 0), 8, 0);
        draw_hd_sprite(hw, (32, 0), 32, (16, 16), 8, 0);
        draw_hd_sprite(hw, (0, 32), 32, (12, 12), 8, 1 | (1 << 2));
        draw_hd_sprite(hw, (32, 32), 32, (0, 0), 8, 2 | (2 << 2) | (2 << 4) | (5 << 14) | (2 << 24) | (5 << 34));
        hw.display().unwrap().pixels
    };
    let _ = scene(&mut hw);
    hw.gpu.as_mut().unwrap().wait_texture_packs();
    let frame = scene(&mut hw);
    let at = |x: usize, y: usize| frame[y * 64 + x] & 0xFF_FFFF;
    let hd = |x: usize, y: usize| ((x * 4) | ((y * 4) << 8) | (0x40 << 16)) as u32;
    for y in 0..32 {
        for x in 0..32 {
            assert_eq!(at(x, y), hd(x, y), "REPEAT at ({x}, {y})");
            assert_eq!(at(32 + x, y), hd(x, y), "REPEAT wrapped at ({x}, {y})");
            assert_eq!(at(x, 32 + y), hd((48 + x).min(63), (48 + y).min(63)), "CLAMP at ({x}, {y})");
            assert_eq!(at(32 + x, 32 + y), hd(x.clamp(8, 23), y.clamp(8, 23)), "REGION_CLAMP at ({x}, {y})");
        }
    }

    hw.set_gpu_custom_textures(false);
    assert!(!hw.gpu_custom_textures());
    let frame = scene(&mut hw);
    assert!(
        frame.iter().all(|&p| matches!(p & 0xFF_FFFF, 0xFF_FFFF | 0)),
        "turning custom textures off restores the original checkerboard"
    );
    hw.set_gpu_custom_textures(true);
    let _ = scene(&mut hw);
    hw.gpu.as_mut().unwrap().wait_texture_packs();
    assert_eq!(scene(&mut hw)[33 * 64 + 1] & 0xFF_FFFF, hd(49, 49));
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn hd_texture_packs_scale_hardware_sampled_and_region_repeat_coordinates() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let dir = hd_checker_pack("hw");
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);
    hw.set_gpu_anisotropy(16);
    hw.set_gpu_texture_packs(super::super::texpack::TexturePackConfig {
        replace_dir: dir.clone(),
        replace: true,
        dump_dir: None,
    });
    let draw_scene = |hw: &mut Gs| {
        setup_64x64(hw);
        upload_checkerboard(hw);
        // REGION_REPEAT with mask 3, fix 4: texel t reads (t & 3) | 4.
        let region_repeat = 3 | (3 << 2) | (3 << 4) | (4 << 14) | (3 << 24) | (4 << 34);
        draw_hd_sprite(hw, (0, 0), 32, (0, 0), 8, region_repeat);
        // A bilinear 1:1 triangle pair, sampled through the hardware sampler.
        hw.write(reg::TEX1_1, (1 << 5) | (1 << 6));
        hw.write(reg::CLAMP_1, 0);
        hw.write(reg::PRIM, 4 | (1 << 4) | (1 << 8));
        for (px, py) in [(32u64, 0u64), (64, 0), (32, 32), (64, 32)] {
            let (u, v) = ((px - 32) * 4, py * 4); // 8 texels over 32 pixels
            hw.write(reg::UV, u | (v << 16));
            hw.write(reg::XYZ2, (px << 4) | ((py << 4) << 16));
        }
        hw.display().unwrap().pixels
    };
    let _ = draw_scene(&mut hw);
    hw.gpu.as_mut().unwrap().wait_texture_packs();
    let frame = draw_scene(&mut hw);
    let at = |x: usize, y: usize| frame[y * 64 + x] & 0xFF_FFFF;
    for y in 0..32 {
        for x in 0..32 {
            let wrap = |i: usize| (((i / 4) & 3) | 4) * 4 + i % 4;
            let want = ((wrap(x) * 4) | ((wrap(y) * 4) << 8) | (0x40 << 16)) as u32;
            assert_eq!(at(x, y), want, "REGION_REPEAT at ({x}, {y})");
        }
    }
    // Bilinear blends neighbours 4 apart; a missing HD scale would show
    // only the top-left quarter of the image.
    for y in 1..31 {
        for x in 33..63 {
            let p = at(x, y);
            let (r, g) = ((p & 0xFF) as i32, ((p >> 8) & 0xFF) as i32);
            assert!((r - (x as i32 - 32) * 4).abs() <= 4 && (g - y as i32 * 4).abs() <= 4, "AF at ({x}, {y}): {p:06X}");
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Uploads a solid `16x16` PSMCT32 color block at VRAM block 128.
fn upload_solid_16x16(gs: &mut Gs, rgba: u32) {
    gs.write(reg::BITBLTBUF, (128u64 << 32) | (1u64 << 48));
    gs.write(reg::TRXPOS, 0);
    gs.write(reg::TRXREG, 16 | (16u64 << 32));
    gs.write(reg::TRXDIR, 0);
    let pair = u64::from(rgba) | (u64::from(rgba) << 32);
    for _ in 0..128 {
        gs.write(reg::HWREG, pair);
    }
}

#[test]
fn scratchpad_texture_overwrite_batches_without_midframe_flush() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_msaa(4);

    for gs in [&mut sw, &mut hw] {
        setup_64x64(gs);
    }
    let serial_before = hw.gpu.as_ref().unwrap().flush_serial;

    let draw_half = |gs: &mut Gs, x0: u64, x1: u64| {
        gs.write(reg::TEX0_1, 128 | (1 << 14) | (4 << 26) | (4 << 30) | (1 << 34) | (1 << 35));
        gs.write(reg::TEX1_1, 0);
        gs.write(reg::CLAMP_1, 0);
        gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 8));
        gs.write(reg::UV, 0);
        gs.write(reg::XYZ2, x0 << 4);
        gs.write(reg::UV, (16 << 4) | ((16 << 4) << 16));
        gs.write(reg::XYZ2, (x1 << 4) | ((64 << 4) << 16));
    };

    for gs in [&mut sw, &mut hw] {
        upload_solid_16x16(gs, 0x8000_00FF); // red
        draw_half(gs, 0, 32);
        // Overwrite the exact same VRAM scratchpad address before any flush.
        upload_solid_16x16(gs, 0x8000_FF00); // green
        draw_half(gs, 32, 64);
    }

    assert_eq!(
        hw.gpu.as_ref().unwrap().flush_serial,
        serial_before,
        "overwriting a scratchpad texture mid-frame must not trigger a GPU flush"
    );
    assert_eq!(hw.gpu.as_ref().unwrap().retired_textures.len(), 1, "previous in-flight texture is retired");

    let sw_frame = sw.display().unwrap();
    let hw_frame = hw.display().unwrap();
    assert_eq!(hw_frame.pixels[10 * 64 + 10] & 0xFF_FFFF, 0x00_00FF, "left half keeps red");
    assert_eq!(hw_frame.pixels[10 * 64 + 50] & 0xFF_FFFF, 0x00_FF00, "right half gets green");
    assert_eq!(hw_frame.pixels, sw_frame.pixels);
    assert_eq!(hw.gpu.as_ref().unwrap().tex_pool_count, 1, "retired texture moves into pool after flush");
}

#[test]
fn adjacent_rt_upload_strips_coalesce_and_disjoint_uploads_preserve_drawn_pixels() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_msaa(4);

    for gs in [&mut sw, &mut hw] {
        setup_64x64(gs);
        // Stream 8 adjacent 64x8 strips straight into the RT, like the title screen.
        for strip in 0..8u64 {
            let c = 0x8000_0000 | ((strip as u32 * 30) << 16) | ((strip as u32 * 20) << 8) | 0x40;
            let pair = u64::from(c) | (u64::from(c) << 32);
            gs.write(reg::BITBLTBUF, 1u64 << 48);
            gs.write(reg::TRXPOS, (strip * 8) << 48);
            gs.write(reg::TRXREG, 64 | (8u64 << 32));
            gs.write(reg::TRXDIR, 0);
            for _ in 0..256 {
                gs.write(reg::HWREG, pair);
            }
        }
    }
    let rt_key = RtKey { fbp: 0, fbw: 1, psm: 0 };
    assert_eq!(
        hw.gpu.as_ref().unwrap().rts[&rt_key].pending_blits,
        vec![[0, 0, 64, 64]],
        "8 consecutive 64x8 strips must coalesce into one 64x64 full-RT blit"
    );
    assert_eq!(hw.display().unwrap().pixels, sw.display().unwrap().pixels);

    // Two disjoint partial uploads over GPU-drawn red must NOT clobber pixels in between.
    for gs in [&mut sw, &mut hw] {
        draw_left_half_red(gs);
        for (x0, y0) in [(2u64, 2u64), (20, 20)] {
            gs.write(reg::BITBLTBUF, 1u64 << 48);
            gs.write(reg::TRXPOS, (x0 << 32) | (y0 << 48));
            gs.write(reg::TRXREG, 4 | (2u64 << 32));
            gs.write(reg::TRXDIR, 0);
            for _ in 0..4 {
                gs.write(reg::HWREG, 0x80AA_BBCC_80AA_BBCC);
            }
        }
    }
    assert_eq!(
        hw.gpu.as_ref().unwrap().rts[&rt_key].pending_blits.len(),
        2,
        "disjoint partial uploads must stay separate so untouched pixels between them survive"
    );
    let hw_px = hw.display().unwrap().pixels;
    let sw_px = sw.display().unwrap().pixels;
    assert_eq!(hw_px[10 * 64 + 10] & 0xFF_FFFF, RED, "GPU-drawn pixel between disjoint uploads survives");
    assert_eq!(hw_px, sw_px);
}

#[test]
fn non_minified_2d_sprites_skip_mips_and_upgrade_lazily_when_minified() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_anisotropy(16);
    setup_64x64(&mut hw);
    upload_checkerboard(&mut hw);

    // 1:1 2D bilinear sprite (like menu/HUD art): must not allocate or generate mipmaps.
    draw_checker(&mut hw, ONE_TO_ONE, 16, 16, 0, true);
    let levels_before = cached_mip_levels(&hw);
    assert_eq!(levels_before, vec![1], "non-minified 2D sprite should skip mipmap allocation");
    assert!(hw.gpu.as_ref().unwrap().pending_mips.is_empty(), "non-minified 2D sprite queues no mip passes");

    // Now draw the exact same texture minified 4x: must lazily upgrade to full mip chain.
    draw_checker(&mut hw, REPEAT_MIN, 4, 32, 0, true);
    let levels_after = cached_mip_levels(&hw);
    assert_eq!(levels_after, vec![5], "minified draw upgrades cached texture to full mip chain");
    assert_eq!(hw.gpu.as_ref().unwrap().pending_mips.len(), 1, "upgraded texture queues batched mip pass");
    let frame = hw.display().unwrap().pixels;
    assert_grey(&frame, REPEAT_MIN, 4, "lazily mipmapped minified sprite");
}

#[test]
fn textures_rewritten_every_frame_skip_mips_until_they_settle() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);
    hw.set_gpu_anisotropy(16);
    setup_64x64(&mut hw);
    let pending_mips = |hw: &Gs| hw.gpu.as_ref().unwrap().pending_mips.len();

    // Frames 1 and 2: built, then rebuilt once (a one-off change keeps its mips).
    for _ in 0..2 {
        upload_checkerboard(&mut hw);
        draw_checker(&mut hw, REPEAT_MIN, 4, 32, 0, true);
        assert_eq!(cached_mip_levels(&hw), vec![5]);
        assert_eq!(pending_mips(&hw), 1);
        hw.display_texture().unwrap();
    }
    // Frame 3: rebuilt again right after: animated, so no mip chain this frame.
    upload_checkerboard(&mut hw);
    draw_checker(&mut hw, REPEAT_MIN, 4, 32, 0, true);
    draw_checker(&mut hw, REPEAT_MIN, 4, 32, 0, true);
    assert_eq!(cached_mip_levels(&hw), vec![1], "an animated texture skips its mip chain");
    assert_eq!(pending_mips(&hw), 0, "and queues no mip passes, even drawn twice");
    hw.display_texture().unwrap();
    hw.display_texture().unwrap();

    // Unchanged for two frames: settled, so it gets its mips back.
    draw_checker(&mut hw, REPEAT_MIN, 4, 32, 0, true);
    assert_eq!(cached_mip_levels(&hw), vec![5], "a settled texture is mipmapped again");
    assert_eq!(pending_mips(&hw), 1);
    assert_grey(&hw.display().unwrap().pixels, REPEAT_MIN, 4, "settled texture is mipmapped");
}

#[test]
fn mixed_depth_and_always_no_write_draws_stay_in_one_render_pass() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_msaa(4);

    for gs in [&mut sw, &mut hw] {
        setup_64x64(gs);
        // 1. Depth-tested triangle (ZTE=1, ZTST=GEQUAL, zwrite enabled).
        gs.write(reg::TEST_1, (1 << 16) | (2 << 17));
        gs.write(reg::ZBUF_1, 2 | (1u64 << 24));
        gs.write(reg::PRIM, 3);
        gs.write(reg::RGBAQ, 0x8000_00FF | (u64::from(1.0f32.to_bits()) << 32));
        for (x, y) in [(4u64, 4u64), (36, 4), (20, 36)] {
            gs.write(reg::XYZ2, (x << 4) | ((y << 4) << 16) | (200u64 << 32));
        }
        // 2. 2D overlay sprite with ZTST=ALWAYS and zwrite disabled.
        gs.write(reg::TEST_1, (1 << 16) | (1 << 17));
        gs.write(reg::ZBUF_1, 2 | (1u64 << 24) | (1u64 << 32));
        gs.write(reg::PRIM, 6);
        gs.write(reg::RGBAQ, 0x8000_FF00 | (u64::from(1.0f32.to_bits()) << 32));
        gs.write(reg::XYZ2, (40 << 4) | ((40 << 4) << 16));
        gs.write(reg::XYZ2, (56 << 4) | ((56 << 4) << 16));
        // 3. Another depth-tested triangle behind the first (z=100 < z=200 must be rejected).
        gs.write(reg::TEST_1, (1 << 16) | (2 << 17));
        gs.write(reg::ZBUF_1, 2 | (1u64 << 24));
        gs.write(reg::PRIM, 3);
        gs.write(reg::RGBAQ, 0x80FF_0000 | (u64::from(1.0f32.to_bits()) << 32));
        for (x, y) in [(4u64, 4u64), (36, 4), (20, 36)] {
            gs.write(reg::XYZ2, (x << 4) | ((y << 4) << 16) | (100u64 << 32));
        }
    }

    let gpu = hw.gpu.as_ref().unwrap();
    let depth_keys: Vec<_> = gpu.pending.iter().map(|d| d.depth).collect();
    assert!(depth_keys.len() >= 3);
    let first_depth = depth_keys[0];
    assert!(first_depth.is_some());
    assert!(
        depth_keys.iter().all(|&dk| dk == first_depth),
        "ALWAYS/no-write overlay must keep the active depth target to avoid MSAA pass splits: {depth_keys:?}"
    );

    let hw_px = hw.display().unwrap().pixels;
    let sw_px = sw.display().unwrap().pixels;
    assert_eq!(hw_px[12 * 64 + 20] & 0xFF_FFFF, 0x00_00FF, "front triangle wins depth test");
    assert_eq!(hw_px[48 * 64 + 48] & 0xFF_FFFF, 0x00_FF00, "2D overlay renders cleanly");
    assert_eq!(hw_px[48 * 64 + 48], sw_px[48 * 64 + 48]);
}

#[test]
fn disjoint_feedback_strips_reuse_single_snapshot_and_overlapping_pass_refreshes() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 2);
    hw.set_gpu_msaa(4);

    let draw_base = |gs: &mut Gs| {
        setup_64x64(gs);
        // Left half red (0x40), right half blue (0x40).
        gs.write(reg::PRIM, 6);
        gs.write(reg::RGBAQ, 0x8000_0040 | (u64::from(1.0f32.to_bits()) << 32));
        gs.write(reg::XYZ2, 0);
        gs.write(reg::XYZ2, (32 << 4) | ((64 << 4) << 16));
        gs.write(reg::RGBAQ, 0x8040_0000 | (u64::from(1.0f32.to_bits()) << 32));
        gs.write(reg::XYZ2, 32 << 4);
        gs.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));
    };
    // Additive self-sampling feedback strip: doubles the colour in [x0..x0+16].
    let draw_feedback_strip = |gs: &mut Gs, x0: u64, w: u64| {
        gs.write(reg::TEX0_1, (1 << 14) | (6 << 26) | (6 << 30) | (1 << 34) | (1 << 35)); // fbp=0, 64x64 CT32 DECAL
        gs.write(reg::TEX1_1, 0); // point
        gs.write(reg::CLAMP_1, 1 | (1 << 2)); // CLAMP
        gs.write(reg::ALPHA_1, (2 << 2) | (2 << 4) | (1 << 6) | (0x80u64 << 32)); // Cs * 1 + Cd
        gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 6) | (1 << 8));
        gs.write(reg::UV, x0 << 4);
        gs.write(reg::XYZ2, x0 << 4);
        gs.write(reg::UV, ((x0 + w) << 4) | ((64 << 4) << 16));
        gs.write(reg::XYZ2, ((x0 + w) << 4) | ((64 << 4) << 16));
    };

    for gs in [&mut sw, &mut hw] {
        draw_base(gs);
    }
    let serial_before = hw.gpu.as_ref().unwrap().flush_serial;

    // 4 disjoint vertical strips across the 64px RT.
    for strip in 0..4u64 {
        for gs in [&mut sw, &mut hw] {
            draw_feedback_strip(gs, strip * 16, 16);
        }
    }
    let gpu = hw.gpu.as_ref().unwrap();
    assert_eq!(
        gpu.flush_serial,
        serial_before + 1,
        "4 disjoint feedback strips should flush only once (before strip 0), not 4 times"
    );
    assert_eq!(gpu.pending_copies.len(), 1, "only one snapshot copy needed for all 4 disjoint strips");
    assert_eq!(gpu.stats.feedback_reuses, 3, "strips 1..3 reuse strip 0's snapshot");

    // A 5th overlapping feedback pass over [0..32] MUST flush and refresh the snapshot!
    for gs in [&mut sw, &mut hw] {
        draw_feedback_strip(gs, 0, 32);
    }
    assert_eq!(
        hw.gpu.as_ref().unwrap().flush_serial,
        serial_before + 2,
        "overlapping feedback pass must flush and refresh the snapshot"
    );

    // An interleaved disjoint non-feedback draw in [0..16] must NOT invalidate the
    // snapshot for a subsequent feedback strip in [48..64], while an overlapping
    // non-feedback draw in [48..64] MUST refresh it.
    let serial_before_nonfb = hw.gpu.as_ref().unwrap().flush_serial;
    let reuses_before_nonfb = hw.gpu.as_ref().unwrap().stats.feedback_reuses;
    for gs in [&mut sw, &mut hw] {
        // Non-feedback solid green sprite in [0..16], disjoint from [48..64].
        gs.write(reg::PRIM, 6);
        gs.write(reg::RGBAQ, 0x8000_3000 | (u64::from(1.0f32.to_bits()) << 32));
        gs.write(reg::XYZ2, 0);
        gs.write(reg::XYZ2, (16 << 4) | ((64 << 4) << 16));
        // Feedback strip in [48..64]: should reuse the existing snapshot without flushing.
        draw_feedback_strip(gs, 48, 16);
    }
    assert_eq!(
        hw.gpu.as_ref().unwrap().flush_serial,
        serial_before_nonfb,
        "disjoint non-feedback draw must preserve feedback snapshot reuse"
    );
    assert_eq!(hw.gpu.as_ref().unwrap().stats.feedback_reuses, reuses_before_nonfb + 1);

    // Non-feedback draw in [48..64], followed by a feedback strip in [48..64]: MUST refresh!
    for gs in [&mut sw, &mut hw] {
        gs.write(reg::PRIM, 6);
        gs.write(reg::RGBAQ, 0x8000_2000 | (u64::from(1.0f32.to_bits()) << 32));
        gs.write(reg::XYZ2, 48 << 4);
        gs.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));
        draw_feedback_strip(gs, 48, 16);
    }
    assert_eq!(
        hw.gpu.as_ref().unwrap().flush_serial,
        serial_before_nonfb + 1,
        "overlapping non-feedback draw must refresh the feedback snapshot"
    );

    let hw_px = hw.display().unwrap().pixels;
    let sw_px = sw.display().unwrap().pixels;
    assert_eq!(hw_px[10 * 64 + 10] & 0xFF_FFFF, sw_px[10 * 64 + 10] & 0xFF_FFFF);
    assert_eq!(hw_px[10 * 64 + 50] & 0xFF_FFFF, sw_px[10 * 64 + 50] & 0xFF_FFFF);
    assert_eq!(hw_px, sw_px);
}

#[test]
fn packed_triangle_strip_fast_path_matches_software_gs() {
    use crate::gif::{Gif, Path};
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);

    let st_q = |s: f32, t: f32, q: f32| -> u128 {
        u128::from(s.to_bits()) | (u128::from(t.to_bits()) << 32) | (u128::from(q.to_bits()) << 64)
    };
    let rgba_q = |r: u32, g: u32, b: u32, a: u32| -> u128 {
        u128::from(r) | (u128::from(g) << 32) | (u128::from(b) << 64) | (u128::from(a) << 96)
    };
    let xyzf_q = |x: u32, y: u32, z: u32, fog: u32, no_kick: bool| -> u128 {
        let w3 = (fog << 4) | if no_kick { 1 << 15 } else { 0 };
        u128::from(x << 4) | (u128::from(y << 4) << 32) | (u128::from(z << 4) << 64) | (u128::from(w3) << 96)
    };

    // Two gouraud triangles forming a quad, then a no_kick restart, then a 3rd triangle.
    let nloop = 7u64;
    let giftag = u128::from(nloop | (1 << 15) | (3 << 60)) | (u128::from(0x412u64) << 64);
    let packet = vec![
        giftag,
        st_q(0.0, 0.0, 1.0),
        rgba_q(255, 0, 0, 128),
        xyzf_q(4, 4, 100, 255, false),
        st_q(0.0, 0.0, 1.0),
        rgba_q(0, 255, 0, 128),
        xyzf_q(28, 4, 100, 255, false),
        st_q(0.0, 0.0, 1.0),
        rgba_q(0, 0, 255, 128),
        xyzf_q(4, 28, 100, 255, false),
        st_q(0.0, 0.0, 1.0),
        rgba_q(255, 255, 0, 128),
        xyzf_q(28, 28, 100, 255, false),
        // Restart via no_kick on two vertices, then kick a separate triangle at (36..60, 36..60).
        st_q(0.0, 0.0, 1.0),
        rgba_q(255, 0, 255, 128),
        xyzf_q(36, 36, 100, 255, true),
        st_q(0.0, 0.0, 1.0),
        rgba_q(0, 255, 255, 128),
        xyzf_q(60, 36, 100, 255, true),
        st_q(0.0, 0.0, 1.0),
        rgba_q(255, 255, 255, 128),
        xyzf_q(48, 60, 100, 255, false),
    ];

    for gs in [&mut sw, &mut hw] {
        setup_64x64(gs);
        gs.write(reg::PRIM, 4 | (1 << 3)); // triangle strip, gouraud
        let mut gif = Gif::default();
        gif.write(Path::One, gs, &packet);
    }

    let sw_px = sw.display().unwrap().pixels;
    let hw_px = hw.display().unwrap().pixels;
    // Interior pixels of the first quad and restarted triangle must match within 1 LSB.
    for &(x, y) in &[(10, 10), (22, 22), (48, 48), (48, 10)] {
        let sp = sw_px[y * 64 + x];
        let hp = hw_px[y * 64 + x];
        for shift in [0, 8, 16] {
            let sc = ((sp >> shift) & 0xFF) as i32;
            let hc = ((hp >> shift) & 0xFF) as i32;
            assert!((sc - hc).abs() <= 2, "pixel ({x},{y}) channel {shift}: sw={sc} hw={hc}");
        }
    }
}

#[test]
fn redundant_gs_state_and_clut_loads_preserve_fast_draw_until_vram_changes() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut sw = Gs::default();
    let mut hw = Gs::default();
    hw.attach_gpu(device, queue, 1);

    // Upload an 8x8 PSMT4 indexed texture (all index 1) at block 256 and a CT32 CLUT at block 320.
    let upload_clut = |gs: &mut Gs, color_idx1: u32| {
        let mut clut_bytes = vec![0u8; 8 * 2 * 4];
        clut_bytes[4..8].copy_from_slice(&color_idx1.to_le_bytes());
        gs.write(reg::BITBLTBUF, (320u64 << 32) | (1u64 << 48)); // CT32 at block 320
        gs.write(reg::TRXPOS, 0);
        gs.write(reg::TRXREG, 8 | (2u64 << 32));
        gs.write(reg::TRXDIR, 0);
        gs.image(&clut_bytes);
    };
    let tex0_cld1: u64 = 256
        | (1u64 << 14)
        | (u64::from(psm::T4) << 20)
        | (3u64 << 26)
        | (3u64 << 30)
        | (1u64 << 34)
        | (1u64 << 35) // DECAL
        | (320u64 << 37)
        | (1u64 << 61); // CLD = 1 (unconditional reload)

    for gs in [&mut sw, &mut hw] {
        setup_64x64(gs);
        let tex_bytes = vec![0x11u8; 8 * 8 / 2]; // every 4-bit texel = index 1
        gs.write(reg::BITBLTBUF, (256u64 << 32) | (1u64 << 48) | (u64::from(psm::T4) << 56));
        gs.write(reg::TRXPOS, 0);
        gs.write(reg::TRXREG, 8 | (8u64 << 32));
        gs.write(reg::TRXDIR, 0);
        gs.image(&tex_bytes);
        upload_clut(gs, 0x8000_00FF); // red
        gs.write(reg::TEX0_1, tex0_cld1);
        gs.write(reg::TEX1_1, 0);
        gs.write(reg::CLAMP_1, 1 | (1 << 2));
        gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 8));
        gs.write(reg::UV, 0);
        gs.write(reg::XYZ2, 0);
        gs.write(reg::UV, (8 << 4) | ((8 << 4) << 16));
        gs.write(reg::XYZ2, (16 << 4) | ((16 << 4) << 16));
    }
    assert!(hw.gpu.as_ref().unwrap().fast_draw.is_some(), "first draw populates fast_draw");

    // Rewriting the exact same TEX0_1 (even with CLD=1) and CLAMP_1 must NOT invalidate fast_draw.
    for gs in [&mut sw, &mut hw] {
        gs.write(reg::TEX0_1, tex0_cld1);
        gs.write(reg::CLAMP_1, 1 | (1 << 2));
    }
    assert!(
        hw.gpu.as_ref().unwrap().fast_draw.is_some(),
        "redundant CLD=1 TEX0_1 and CLAMP_1 on unchanged VRAM must preserve fast_draw"
    );

    // Updating the CLUT in VRAM and issuing TEX0_1 (CLD=1) MUST reload the new green palette!
    for gs in [&mut sw, &mut hw] {
        upload_clut(gs, 0x8000_FF00); // green
        gs.write(reg::TEX0_1, tex0_cld1);
        gs.write(reg::UV, 0);
        gs.write(reg::XYZ2, 32 << 4);
        gs.write(reg::UV, (8 << 4) | ((8 << 4) << 16));
        gs.write(reg::XYZ2, (48 << 4) | ((16 << 4) << 16));
    }

    let hw_px = hw.display().unwrap().pixels;
    let sw_px = sw.display().unwrap().pixels;
    assert_eq!(hw_px[8 * 64 + 8] & 0xFF_FFFF, 0x00_00FF, "first quad stays red");
    assert_eq!(hw_px[8 * 64 + 40] & 0xFF_FFFF, 0x00_FF00, "second quad picks up reloaded green CLUT");
    assert_eq!(hw_px, sw_px);
}

#[test]
fn scene_replayer_matches_authoritative_and_reprojects_3d_without_moving_2d_hud() {
    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut hw = Gs::default();
    hw.attach_gpu(device.clone(), queue.clone(), 1);
    hw.set_gpu_record_replay(true);

    // First prime the RT so the initial blank VRAM upload blit completes before our recorded frame.
    setup_64x64(&mut hw);
    let _ = hw.display_texture();

    // Draw a complete replayable frame:
    // 1. Background clear sprite (2D, prov=0)
    hw.set_gpu_provenance(0);
    hw.write(reg::PRIM, 6);
    hw.write(reg::RGBAQ, 0x8000_0000 | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, 0);
    hw.write(reg::XYZ2, (64 << 4) | ((64 << 4) << 16));

    // 2. Red 3D triangle at x=[8..24], y=[8..24] (prov=1: camera-reprojected), z=1000, w=2.0 -> az=2000, cz=0.
    hw.set_gpu_provenance(1);
    hw.write(reg::PRIM, 3);
    hw.write(reg::RGBAQ, 0x8000_00FF | (u64::from(0.5f32.to_bits()) << 32));
    for (x, y) in [(8u64, 8u64), (24, 8), (8, 24)] {
        hw.write(reg::XYZ2, (x << 4) | ((y << 4) << 16) | (1000u64 << 32));
    }

    // 3. Green 2D HUD sprite at x=[40..56], y=[40..56] (prov=0: MUST NOT move!).
    hw.set_gpu_provenance(0);
    hw.write(reg::PRIM, 6);
    hw.write(reg::RGBAQ, 0x8000_FF00 | (u64::from(1.0f32.to_bits()) << 32));
    hw.write(reg::XYZ2, (40 << 4) | ((40 << 4) << 16));
    hw.write(reg::XYZ2, (56 << 4) | ((56 << 4) << 16));

    let auth = hw.display_texture().expect("authoritative display texture");
    let rec = hw.last_recorded_frame().expect("recorded frame must be captured");
    assert!(rec.draw_count() >= 1);

    let read_tex = |tex: &wgpu::Texture, w: u32, h: u32| -> Vec<u32> {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = (w * 4).div_ceil(align) * align;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("test_read"),
            size: u64::from(padded) * u64::from(h),
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(h) },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h {
            let row = &data[(y * padded) as usize..(y * padded + w * 4) as usize];
            for px in row.as_chunks::<4>().0 {
                out.push(u32::from_le_bytes(*px));
            }
        }
        drop(data);
        buf.unmap();
        out
    };

    let auth_px = read_tex(&auth.texture, 64, 64);

    let mut replayer = SceneReplayer::new(device.clone(), queue.clone());
    let id_tex = replayer.replay(&rec, 2000.0, 0.0, false, &[IDENTITY_MAT4, IDENTITY_MAT4]);
    let id_px = read_tex(&id_tex.texture, 64, 64);
    assert_eq!(id_px, auth_px, "identity replay must match authoritative render bit-for-bit");

    // Now shift camera-tagged 3D geometry +20px in X (`x' = x + 20 * w` in clip space).
    let shift_x20: [[f32; 4]; 4] =
        [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [20.0, 0.0, 0.0, 1.0]];
    let shifted_tex = replayer.replay(&rec, 2000.0, 0.0, true, &[IDENTITY_MAT4, shift_x20]);
    let shifted_px = read_tex(&shifted_tex.texture, 64, 64);
    // Original triangle spot (12, 12) should now be black; shifted spot (32, 12) should be red!
    assert_eq!(shifted_px[12 * 64 + 12] & 0xFF_FFFF, 0x00_0000, "old 3D triangle position cleared");
    assert_eq!(shifted_px[12 * 64 + 32] & 0xFF_FFFF, 0x00_00FF, "reprojected 3D triangle landed at +20px");
    // 2D HUD sprite at (48, 48) MUST remain untouched!
    assert_eq!(shifted_px[48 * 64 + 48] & 0xFF_FFFF, 0x00_FF00, "2D HUD sprite stayed fixed");
}

#[test]
fn replayer_preserves_depth_and_screen_precision_with_ps2_view_screen() {
    use crate::interp::{
        CameraSnap, ObjectKey, PROV_CAMERA, PROV_OBJECT_BASE, SharedInterpolator, TickSignals, WHOLE_OBJECT,
    };

    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut gs = Gs::default();
    gs.attach_gpu(device.clone(), queue.clone(), 1);
    gs.set_gpu_record_replay(true);

    // Realistic Eternal Ring VIEW_SCREEN (ax=384, ay=256, cx=2048, cy=2048, cz=-1677.7215, az=16777215)
    // with XYOFFSET = (2048 - 32, 2048 - 32) on a 64x64 RT.
    let (ax, ay, cx, cy, cz, az) = (384.0f32, 256.0f32, 2048.0f32, 2048.0f32, -1677.7215f32, 16_777_215.0f32);
    let vs: [f32; 16] = [ax, 0.0, 0.0, 0.0, 0.0, ay, 0.0, 0.0, cx, cy, cz, 1.0, 0.0, 0.0, az, 0.0];
    let mul_cm = |a: &[f32; 16], b: &[f32; 16]| -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[col * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[col * 4 + k]).sum();
            }
        }
        out
    };
    let translate = |tx: f32, ty: f32, tz: f32| -> [f32; 16] {
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, tx, ty, tz, 1.0]
    };
    let project = |m: &[f32; 16], p: [f32; 3]| -> (u32, u32, u32) {
        let x = m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12];
        let y = m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13];
        let z = m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14];
        let w = m[3] * p[0] + m[7] * p[1] + m[11] * p[2] + m[15];
        let q = 1.0 / w;
        let sx = ((x * q) * 16.0).round() as u32;
        let sy = ((y * q) * 16.0).round() as u32;
        let sz = (z * q).clamp(0.0, 16_777_215.0) as u32;
        (sx, sy, sz)
    };

    // Tick 0: camera at x = 0; Tick 1: camera moved to x = 20 (world shifts left in view space).
    // Dynamic object moved from x = 0 to x = +30 (net +10 right in view space!).
    let wv0 = translate(0.0, 0.0, 0.0);
    let wv1 = translate(-20.0, 0.0, 0.0);
    let ws0 = mul_cm(&vs, &wv0);
    let ws1 = mul_cm(&vs, &wv1);
    let obj0 = translate(0.0, 0.0, 0.0);
    let obj1 = translate(30.0, 0.0, 0.0);
    let key = ObjectKey { slot: 0x0030_0000, part: WHOLE_OBJECT };

    let t0 = Instant::now();
    let t1 = t0 + std::time::Duration::from_millis(16);
    let interp = SharedInterpolator::default();
    let sig = TickSignals { gameplay: true, ..Default::default() };
    interp.on_tick(
        t0,
        CameraSnap { view_screen: vs, world_view: wv0, world_screen: ws0, yaw: 0.0, pitch: 0.0 },
        sig,
        (0.0, 0.0),
        vec![(key, 1, obj0, PROV_OBJECT_BASE)],
    );
    interp.on_tick(
        t1,
        CameraSnap { view_screen: vs, world_view: wv1, world_screen: ws1, yaw: 0.0, pitch: 0.0 },
        sig,
        (0.0, 0.0),
        vec![(key, 1, obj1, PROV_OBJECT_BASE)],
    );

    // Prime the 64x64 RT so initial blank VRAM upload completes before our recorded frame.
    setup_64x64(&mut gs);
    let _ = gs.display_texture();

    // Configure 24-bit Z buffer (ZBP=16, PSMZ24) and XYOFFSET = (2048-32, 2048-32).
    let (ox, oy): (u32, u32) = ((2048 - 32) << 4, (2048 - 32) << 4);
    gs.write(reg::ZBUF_1, 16 | (1u64 << 24)); // PSMZ24
    gs.write(reg::XYOFFSET_1, u64::from(ox) | (u64::from(oy) << 32));
    gs.write(reg::SCISSOR_1, (63u64 << 16) | (63u64 << 48));
    gs.write(reg::PRMODECONT, 1);
    gs.write(reg::TEST_1, 1u64 << 16 | 1u64 << 17); // ZTE=1, ZTST=ALWAYS for clear
    // Clear RT to black, Z=0.
    gs.set_gpu_provenance(0);
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x8000_0000);
    gs.write(reg::XYZ2, u64::from(ox) | (u64::from(oy) << 16));
    gs.write(reg::XYZ2, u64::from(ox + (64 << 4)) | (u64::from(oy + (64 << 4)) << 16));

    // Enable ZTST = GEQUAL (2) for 3D draws.
    gs.write(reg::TEST_1, (1u64 << 16) | (2u64 << 17));
    let emit_quad = |gs: &mut Gs, m: &[f32; 16], x0: f32, x1: f32, y0: f32, y1: f32, z: f32, rgba: u32| {
        let p = [project(m, [x0, y0, z]), project(m, [x1, y0, z]), project(m, [x0, y1, z]), project(m, [x1, y1, z])];
        gs.write(reg::PRIM, 4); // TriangleStrip
        gs.write(reg::RGBAQ, u64::from(rgba) | (u64::from(1.0f32.to_bits()) << 32));
        for &(sx, sy, sz) in &p {
            gs.write(reg::XYZ2, u64::from(sx) | (u64::from(sy) << 16) | (u64::from(sz) << 32));
        }
    };

    // Background static wall at z=500 (red, PROV_CAMERA), drawn FIRST.
    gs.set_gpu_provenance(PROV_CAMERA);
    emit_quad(&mut gs, &ws1, -60.0, 60.0, -60.0, 60.0, 500.0, 0x8000_00FF);

    // Closer dynamic object at z=490 (blue, PROV_OBJECT_BASE), drawn SECOND (only 10 units closer out of 10,000!).
    // Drawn at tick 1 with ws1 * obj1, covering local x in [-10, 10], y in [-10, 10].
    gs.set_gpu_provenance(PROV_OBJECT_BASE);
    let ws1_obj1 = mul_cm(&ws1, &obj1);
    emit_quad(&mut gs, &ws1_obj1, -10.0, 10.0, -10.0, 10.0, 490.0, 0x80FF_0000);

    // Farther dynamic object at z=510 (green, PROV_CAMERA), drawn THIRD — MUST be occluded by red wall!
    gs.set_gpu_provenance(PROV_CAMERA);
    emit_quad(&mut gs, &ws1, -60.0, 60.0, -60.0, 60.0, 510.0, 0x8000_FF00);

    let _ = gs.display_texture().unwrap();
    let rec = gs.last_recorded_frame().unwrap();

    // Sample halfway between tick 0 and tick 1 (alpha = 0.5):
    // Camera is at x = 10 -> static wall shifted, dynamic object at x = 15 (view x = +5).
    // Screen X of dynamic object center = 32 + (384 * 5 / 490) = 32 + 3.92 = 36 (at tick 1 it was 32 + 384*10/490 = 40).
    let corr = interp.sample(t1 + std::time::Duration::from_millis(8), (0.0, 0.0));
    assert!(corr.active);
    assert!((corr.alpha - 0.5).abs() < 0.05, "alpha={}", corr.alpha);

    let mut replayer = SceneReplayer::new(device.clone(), queue.clone());
    let out = replayer.replay(&rec, corr.az, corr.cz, corr.active, &corr.matrices);

    // Read back out texture.
    let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let padded = (64 * 4u32).div_ceil(align) * align;
    let buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("ps2_prec_read"),
        size: u64::from(padded) * 64,
        usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
    enc.copy_texture_to_buffer(
        out.texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(padded), rows_per_image: Some(64) },
        },
        wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
    );
    queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let _ = device.poll(wgpu::PollType::wait_indefinitely());
    rx.recv().unwrap().unwrap();
    let data = slice.get_mapped_range().unwrap();
    let px = |x: u32, y: u32| -> u32 {
        let off = (y * padded + x * 4) as usize;
        u32::from_le_bytes(data[off..off + 4].try_into().unwrap()) & 0xFF_FFFF
    };
    // Center of interpolated dynamic object (x=36, y=32) MUST be blue (occluding the red wall at z=500)!
    assert_eq!(px(36, 32), 0xFF_0000, "closer dynamic object at z=490 must occlude wall at z=500");
    // Wall outside the dynamic object (x=20, y=32) MUST be red (occluding the green quad at z=510 drawn after it)!
    assert_eq!(px(20, 32), 0x00_00FF, "wall at z=500 must occlude farther green quad at z=510");
    // Tick-1 right edge of dynamic object (x=47, y=32) was blue at tick 1 (center 40 + half-width 7.8)
    // but at alpha=0.5 (center 36 + half-width 7.8 = 43.8) it MUST now expose the red wall!
    assert_eq!(px(46, 32), 0x00_00FF, "object interpolated back to alpha=0.5, exposing red wall at x=46");
}

#[test]
fn vs_vu1_renders_unlit_lit_point_lit_and_reprojects_cleanly() {
    use crate::gs::Gs;
    use crate::interp::{CameraSnap, PROV_2D, PROV_CAMERA, PROV_VIEW, SharedInterpolator, TickSignals};

    let Some((device, queue)) = test_device() else {
        return;
    };
    let mut gs = Gs::default();
    gs.attach_gpu(device.clone(), queue.clone(), 1);
    gs.set_gpu_record_replay(true);
    setup_64x64(&mut gs);
    let _ = gs.display_texture();

    let vs: [f32; 16] = [
        384.0,
        0.0,
        0.0,
        0.0, // col 0
        0.0,
        -384.0,
        0.0,
        0.0, // col 1
        2048.0,
        2048.0,
        -1677.7215,
        1.0, // col 2
        0.0,
        0.0,
        16_777_215.0,
        0.0, // col 3
    ];
    let to_cols = |m: &[f32; 16]| -> [[f32; 4]; 4] {
        [[m[0], m[1], m[2], m[3]], [m[4], m[5], m[6], m[7]], [m[8], m[9], m[10], m[11]], [m[12], m[13], m[14], m[15]]]
    };
    let translate = |tx: f32, ty: f32, tz: f32| -> [f32; 16] {
        [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, tx, ty, tz, 1.0]
    };
    let mul_cm = |a: &[f32; 16], b: &[f32; 16]| -> [f32; 16] {
        let mut out = [0.0f32; 16];
        for col in 0..4 {
            for row in 0..4 {
                out[col * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[col * 4 + k]).sum();
            }
        }
        out
    };

    let (ox, oy): (u32, u32) = ((2048 - 32) << 4, (2048 - 32) << 4);
    gs.write(reg::ZBUF_1, 16 | (1u64 << 24));
    gs.write(reg::XYOFFSET_1, u64::from(ox) | (u64::from(oy) << 32));
    gs.write(reg::SCISSOR_1, (63u64 << 16) | (63u64 << 48));
    gs.write(reg::PRMODECONT, 1);
    gs.write(reg::FOGCOL, 0x0000_0000);
    // Clear RT to black, Z=0.
    gs.write(reg::TEST_1, (1u64 << 16) | (1u64 << 17));
    gs.set_gpu_provenance(PROV_2D);
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x8000_0000);
    gs.write(reg::XYZ2, u64::from(ox) | (u64::from(oy) << 16));
    gs.write(reg::XYZ2, u64::from(ox + (64 << 4)) | (u64::from(oy + (64 << 4)) << 16));

    // 1. Draw an Unlit000 quad (left side: x in [-26, -10], y in [-10, 10], z=500 -> screen x in [12..24], y in [24..40])
    //    plus a 5th behind-camera vertex that must be culled via ADC without corrupting the quad.
    gs.write(reg::TEST_1, (1u64 << 16) | (2u64 << 17)); // ZTST=GEQUAL
    gs.set_gpu_provenance(PROV_CAMERA);
    let prim_strip_gouraud = 4u64 | (1 << 3); // TriStrip + Gouraud, untextured
    let unlit_raw: Vec<[f32; 4]> = vec![
        [-26.0, -10.0, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [200.0, 40.0, 20.0, 128.0],
        [-10.0, -10.0, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [200.0, 40.0, 20.0, 128.0],
        [-26.0, 10.0, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [200.0, 40.0, 20.0, 128.0],
        [-10.0, 10.0, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [200.0, 40.0, 20.0, 128.0],
        [0.0, 0.0, -10.0, 1.0], // behind camera -> culled!
        [0.0, 0.0, 1.0, 0.0],
        [255.0, 255.0, 255.0, 128.0],
    ];
    assert!(gs.draw_vu1_batch(
        prim_strip_gouraud,
        Vu1BatchDesc {
            variant: Vu1Variant::Unlit000,
            c_mat: to_cols(&vs),
            n_mat: [[0.0; 4]; 3],
            light_col: [[0.0; 4]; 3],
            ambient: [0.0; 4],
            point_pos: [0.0; 4],
            point_col: [0.0; 4],
            fog_zw: [255.0, 0.0],
            n_verts: 5,
            fan_flag: false,
            q_last: 1.0 / 500.0,
            raw_verts: bytemuck::cast_slice(&unlit_raw),
        },
        (0.0, 0.0, 1.0 / 500.0),
        0x8014_28C8,
    ));

    // 2. Draw a PointLit400 quad (right side: x in [10, 26], y in [-10, 10], z=500 -> screen x in [40..52], y in [24..40]):
    //    Normal = (0, 0, 1), directional light 2 = (0, 100, 0), ambient = (0, 20, 0), vc = (1, 1, 1) -> (0, 120, 0),
    //    plus point light at (18, 0, 500) with inv_r = 0.01 and color (0, 0, 100) -> adds ~90..100 blue!
    let lit_raw: Vec<[f32; 4]> =
        [[10.0, -10.0, 500.0, 1.0], [26.0, -10.0, 500.0, 1.0], [10.0, 10.0, 500.0, 1.0], [26.0, 10.0, 500.0, 1.0]]
            .into_iter()
            .flat_map(|p| [p, [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 1.0, 0.0], [1.0, 1.0, 1.0, 1.0]])
            .collect();
    assert!(gs.draw_vu1_batch(
        prim_strip_gouraud,
        Vu1BatchDesc {
            variant: Vu1Variant::PointLit400,
            c_mat: to_cols(&vs),
            n_mat: [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]],
            light_col: [[0.0; 4], [0.0; 4], [0.0, 100.0, 0.0, 0.0]],
            ambient: [0.0, 20.0, 0.0, 0.0],
            point_pos: [18.0, 0.0, 500.0, 0.01],
            point_col: [0.0, 0.0, 100.0, 0.0],
            fog_zw: [255.0, 0.0],
            n_verts: 4,
            fan_flag: false,
            q_last: 1.0 / 500.0,
            raw_verts: bytemuck::cast_slice(&lit_raw),
        },
        (0.0, 0.0, 1.0 / 500.0),
        0x8064_7800,
    ));
    // Lighting lives in the VU1 batch. Both draws can share the same GS uniforms.
    let gpu = gs.gpu.as_ref().unwrap();
    let [.., clear, unlit, lit] = gpu.pending.as_slice() else { panic!("missing clear or VU1 draws") };
    assert_eq!(clear.uniform_offset, unlit.uniform_offset);
    assert_eq!(unlit.uniform_offset, lit.uniform_offset);
    assert_eq!(gpu.uniforms.len(), UNIFORM_STRIDE);

    // 3. Draw a camera-locked viewmodel quad at bottom-left (x in [2..8], y in [54..60], cyan)
    // via `vs_vu1` with `PROV_VIEW` and depth test enabled: must NOT move during replay.
    gs.set_gpu_provenance(PROV_VIEW);
    let view_verts: Vec<[f32; 4]> = vec![
        [-39.0, -36.5, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 220.0, 240.0, 128.0],
        [-31.0, -36.5, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 220.0, 240.0, 128.0],
        [-39.0, -28.5, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 220.0, 240.0, 128.0],
        [-31.0, -28.5, 500.0, 1.0],
        [0.0, 0.0, 1.0, 0.0],
        [0.0, 220.0, 240.0, 128.0],
    ];
    assert!(gs.draw_vu1_batch(
        prim_strip_gouraud,
        Vu1BatchDesc {
            variant: Vu1Variant::Unlit000,
            c_mat: to_cols(&vs),
            n_mat: [[0.0; 4]; 3],
            light_col: [[0.0; 4]; 3],
            ambient: [0.0; 4],
            point_pos: [0.0; 4],
            point_col: [0.0; 4],
            fog_zw: [255.0, 0.0],
            n_verts: 4,
            fan_flag: false,
            q_last: 1.0 / 500.0,
            raw_verts: bytemuck::cast_slice(&view_verts),
        },
        (0.0, 0.0, 1.0 / 500.0),
        0x80F0_DC00,
    ));

    // The two four-vertex strips share a draw, but each retains its
    // own lighting and provenance in both authoritative and replay passes.
    let gpu = gs.gpu.as_ref().unwrap();
    assert_eq!(gpu.pending.last().unwrap().instances, 2);

    // 4. Draw a 2D HUD sprite at top-left (x in [2..8], y in [2..8], white) via regular `vs_main`.
    gs.set_gpu_provenance(PROV_2D);
    gs.write(reg::TEST_1, (1u64 << 16) | (1u64 << 17));
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x80FF_FFFF);
    gs.write(reg::XYZ2, u64::from(ox + (2 << 4)) | (u64::from(oy + (2 << 4)) << 16));
    gs.write(reg::XYZ2, u64::from(ox + (8 << 4)) | (u64::from(oy + (8 << 4)) << 16));

    let auth = gs.display_texture().unwrap();
    let rec = gs.last_recorded_frame().unwrap();

    let read_pixels = |tex: &wgpu::Texture| -> Vec<[u8; 4]> {
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let padded = (64 * 4u32).div_ceil(align) * align;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("vs_vu1_read"),
            size: u64::from(padded) * 64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: None });
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded),
                    rows_per_image: Some(64),
                },
            },
            wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        );
        queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        rx.recv().unwrap().unwrap();
        let data = slice.get_mapped_range().unwrap();
        let mut out = Vec::with_capacity(64 * 64);
        for y in 0..64 {
            for x in 0..64 {
                let off = (y * padded + x * 4) as usize;
                out.push([data[off], data[off + 1], data[off + 2], data[off + 3]]);
            }
        }
        out
    };

    // Check authoritative 60 Hz output.
    let auth_px = read_pixels(&auth.texture);
    let at = |buf: &[[u8; 4]], x: usize, y: usize| buf[y * 64 + x];
    // Unlit000 center at (18, 32): exact RGB (200, 40, 20).
    assert_eq!(at(&auth_px, 18, 32)[..3], [200, 40, 20]);
    // PointLit400 center at (46, 32): green = 120 (dir 100 + amb 20), blue ~ 85..100 (point light).
    let lit_c = at(&auth_px, 46, 32);
    assert_eq!(lit_c[0], 0);
    assert_eq!(lit_c[1], 120);
    assert!(lit_c[2] >= 80 && lit_c[2] <= 100, "point light blue={}", lit_c[2]);
    // Background center (32, 32) must remain black (5th behind-camera vertex was culled cleanly!).
    assert_eq!(at(&auth_px, 32, 32)[..3], [0, 0, 0]);
    // 2D HUD at (4, 4) is white, and PROV_VIEW viewmodel at (5, 57) is cyan.
    assert_eq!(at(&auth_px, 4, 4)[..3], [255, 255, 255]);
    assert_eq!(at(&auth_px, 5, 57)[..3], [0, 220, 240]);

    // Now replay with SceneReplayer shifting the camera by x = -18 world units (so Unlit000 moves right by +14 px to x=32!).
    let wv0 = translate(-36.0, 0.0, 0.0);
    let wv1 = translate(0.0, 0.0, 0.0);
    let ws0 = mul_cm(&vs, &wv0);
    let ws1 = mul_cm(&vs, &wv1);
    let t0 = Instant::now();
    let t1 = t0 + std::time::Duration::from_millis(16);
    let interp = SharedInterpolator::default();
    let sig = TickSignals { gameplay: true, ..Default::default() };
    interp.on_tick(
        t0,
        CameraSnap { view_screen: vs, world_view: wv0, world_screen: ws0, yaw: 0.0, pitch: 0.0 },
        sig,
        (0.0, 0.0),
        vec![],
    );
    interp.on_tick(
        t1,
        CameraSnap { view_screen: vs, world_view: wv1, world_screen: ws1, yaw: 0.0, pitch: 0.0 },
        sig,
        (0.0, 0.0),
        vec![],
    );
    let corr = interp.sample(t1 + std::time::Duration::from_millis(8), (0.0, 0.0));
    assert!(corr.active);
    let mut replayer = SceneReplayer::new(device.clone(), queue.clone());
    let rep = replayer.replay(&rec, corr.az, corr.cz, corr.active, &corr.matrices);
    let rep_px = read_pixels(&rep.texture);
    // At alpha=0.5 camera shifts -18 world units -> Unlit000 shifts left by ~14 px (from x=18 to x=4)
    // and PointLit400 shifts left by ~14 px (from x=46 to x=32)!
    let moved_lit = at(&rep_px, 32, 32);
    assert_eq!(moved_lit[1], 120, "PointLit400 vs_vu1 quad must reproject cleanly to screen center");
    // 2D HUD sprite at (4, 4) and PROV_VIEW viewmodel at (5, 57) both stay pinned!
    assert_eq!(at(&rep_px, 4, 4)[..3], [255, 255, 255]);
    assert_eq!(at(&rep_px, 5, 57)[..3], [0, 220, 240], "PROV_VIEW vs_vu1 quad must stay locked to camera");
}

#[test]
fn wgsl_shaders_validate_with_naga() {
    let mut validator =
        naga::valid::Validator::new(naga::valid::ValidationFlags::all(), naga::valid::Capabilities::all());
    for (name, src) in [("GS_SHADER", GS_SHADER), ("BLIT_SHADER", BLIT_SHADER), ("MIP_SHADER", MIP_SHADER)] {
        let module = naga::front::wgsl::parse_str(src)
            .unwrap_or_else(|e| panic!("{name} failed WGSL parse:\n{}", e.emit_to_string(src)));
        validator.validate(&module).unwrap_or_else(|e| panic!("{name} failed naga validation: {e:?}"));
    }
}

#[test]
fn pending_draw_is_compact() {
    assert!(
        std::mem::size_of::<PendingDraw>() <= 112,
        "PendingDraw grew to {} bytes",
        std::mem::size_of::<PendingDraw>()
    );
}

#[test]
fn scene_replayer_handles_cached_feedback_snapshot_without_panicking() {
    let Some((device, queue)) = test_device() else { return };
    let mut gs = Gs::default();
    gs.attach_gpu(device.clone(), queue.clone(), 1);
    gs.set_gpu_record_replay(true);
    setup_64x64(&mut gs);

    // Frame 1: draw red background, then self-sample [0..16] into [16..32] to create & cache feedback snapshot.
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x8000_00C0);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (64u64 << 4) | ((64u64 << 4) << 16));

    // TEX0_1: TBP=0, TBW=1, PSM=0 (CT32), TW=6 (64), TH=6 (64), TCC=1, TFX=1 (DECAL)
    gs.write(reg::TEX0_1, (1u64 << 14) | (6u64 << 26) | (6u64 << 30) | (1u64 << 34) | (1u64 << 35));
    gs.write(reg::CLAMP_1, 0x5); // CLAMP
    gs.write(reg::PRIM, 6 | (1 << 4) | (1 << 8)); // textured UV sprite
    gs.write(reg::RGBAQ, 0x8080_8080);
    gs.write(reg::UV, 0);
    gs.write(reg::XYZ2, 16u64 << 4);
    gs.write(reg::UV, (16u64 << 4) | ((16u64 << 4) << 16));
    gs.write(reg::XYZ2, (32u64 << 4) | ((16u64 << 4) << 16));
    let _ = gs.display_texture().unwrap();

    // Frame 2: self-sample disjoint [0..16] into [32..48]. Because [0..16] was untouched,
    // GpuGs reuses the cached feedback snapshot (`batch.copies` is empty in frame 2!).
    gs.write(reg::UV, 0);
    gs.write(reg::XYZ2, 32u64 << 4);
    gs.write(reg::UV, (16u64 << 4) | ((16u64 << 4) << 16));
    gs.write(reg::XYZ2, (48u64 << 4) | ((16u64 << 4) << 16));
    let _ = gs.display_texture().unwrap();
    let rec2 = gs.last_recorded_frame().unwrap();
    assert!(rec2.batches.iter().all(|b| b.copies.is_empty()), "expected cached snapshot reuse");

    // Fresh SceneReplayer has never seen frame 1; replaying frame 2 must not panic.
    let mut replayer = SceneReplayer::new(device, queue);
    let _ = replayer.replay(&rec2, 0.0, 0.0, false, &[]);
}

#[test]
fn premul_alpha_scale_preserves_alpha_and_fba() {
    let Some((device, queue)) = test_device() else { return };
    let mut gs = Gs::default();
    gs.attach_gpu(device, queue, 1);
    setup_64x64(&mut gs);

    // Background: RGB=(0, 0, 100), A=0x80.
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x8064_0000);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (64u64 << 4) | ((64u64 << 4) << 16));

    // Standard AlphaBlend (A=0, B=1, C=0, D=1 -> PREMUL_ALPHA_SCALE) with src A=0x40 (50%) and FBA=0.
    gs.write(reg::ALPHA_1, (1 << 2) | (1 << 6));
    gs.write(reg::FBA_1, 0);
    gs.write(reg::PRIM, 6 | (1 << 6));
    gs.write(reg::RGBAQ, 0x4000_00C8); // R=200, G=0, B=0, A=64
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (32u64 << 4) | ((32u64 << 4) << 16));

    // Same AlphaBlend with FBA=1 on right half: stored alpha must be 0x40 | 0x80 = 0xC0.
    gs.write(reg::FBA_1, 1);
    gs.write(reg::RGBAQ, 0x4000_00C8);
    gs.write(reg::XYZ2, 32u64 << 4);
    gs.write(reg::XYZ2, (64u64 << 4) | ((32u64 << 4) << 16));

    let _ = gs.display().unwrap();
    let sw = Swizzle::new(psm::CT32, 0, 1);
    let p_left = sw.read(&gs.mem, 8, 8);
    let p_right = sw.read(&gs.mem, 40, 8);
    let (rl, bl, al) = (p_left & 0xFF, (p_left >> 16) & 0xFF, (p_left >> 24) & 0xFF);
    let (rr, br, ar) = (p_right & 0xFF, (p_right >> 16) & 0xFF, (p_right >> 24) & 0xFF);
    assert!((rl as i32 - 100).abs() <= 2 && (bl as i32 - 50).abs() <= 2, "left rgb=({rl},{bl})");
    assert!((al as i32 - 0x40).abs() <= 1, "left alpha should be ~0x40, got 0x{al:02X}");
    assert!((rr as i32 - 100).abs() <= 2 && (br as i32 - 50).abs() <= 2, "right rgb=({rr},{br})");
    assert!((ar as i32 - 0xC0).abs() <= 1, "right alpha with FBA=1 should be ~0xC0, got 0x{ar:02X}");
}

#[test]
fn pabe_blends_only_pixels_with_alpha_bit_7_set() {
    let Some((device, queue)) = test_device() else { return };
    let mut gs = Gs::default();
    gs.attach_gpu(device, queue, 1);
    setup_64x64(&mut gs);

    // Background: pure blue (0, 0, 200), A=0x80.
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x80C8_0000);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (64u64 << 4) | ((64u64 << 4) << 16));

    // Additive blend Cs*FIX/128 + Cd with FIX=0x80 and PABE=1.
    gs.write(reg::ALPHA_1, (2 << 2) | (2 << 4) | (1 << 6) | (0x80u64 << 32));
    gs.write(reg::PABE, 1);
    gs.write(reg::PRIM, 6 | (1 << 6));
    // Left: A=0x40 (bit 7 clear -> unblended, replaces blue with red).
    gs.write(reg::RGBAQ, 0x4000_00C8);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (32u64 << 4) | ((32u64 << 4) << 16));
    // Right: A=0x80 (bit 7 set -> blended additively: red + blue).
    gs.write(reg::RGBAQ, 0x8000_00C8);
    gs.write(reg::XYZ2, 32u64 << 4);
    gs.write(reg::XYZ2, (64u64 << 4) | ((32u64 << 4) << 16));

    let _ = gs.display().unwrap();
    let sw = Swizzle::new(psm::CT32, 0, 1);
    let p_left = sw.read(&gs.mem, 8, 8);
    let p_right = sw.read(&gs.mem, 40, 8);
    assert_eq!((p_left & 0xFF, (p_left >> 16) & 0xFF), (200, 0), "PABE bit7=0 must not blend");
    assert_eq!((p_right & 0xFF, (p_right >> 16) & 0xFF), (200, 200), "PABE bit7=1 must blend");
}

#[test]
fn date_filters_fragments_by_destination_alpha() {
    let Some((device, queue)) = test_device() else { return };
    let mut gs = Gs::default();
    gs.attach_gpu(device, queue, 1);
    setup_64x64(&mut gs);

    // Left half: dst A=0x00 (bit 7 = 0). Right half: dst A=0x80 (bit 7 = 1).
    gs.write(reg::PRIM, 6);
    gs.write(reg::RGBAQ, 0x0010_1010);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (32u64 << 4) | ((64u64 << 4) << 16));
    gs.write(reg::RGBAQ, 0x8010_1010);
    gs.write(reg::XYZ2, 32u64 << 4);
    gs.write(reg::XYZ2, (64u64 << 4) | ((64u64 << 4) << 16));

    // Draw green across the entire RT with DATE=1, DATM=1 (pass only where dst bit 7 == 1).
    gs.write(reg::TEST_1, (1u64 << 14) | (1u64 << 15) | (1u64 << 16) | (1u64 << 17));
    gs.write(reg::RGBAQ, 0x8000_E000);
    gs.write(reg::XYZ2, 0);
    gs.write(reg::XYZ2, (64u64 << 4) | ((64u64 << 4) << 16));

    let _ = gs.display().unwrap();
    let sw = Swizzle::new(psm::CT32, 0, 1);
    let p_left = sw.read(&gs.mem, 8, 8);
    let p_right = sw.read(&gs.mem, 40, 8);
    assert_eq!((p_left >> 8) & 0xFF, 0x10, "DATE/DATM=1 must reject dst alpha bit7=0");
    assert_eq!((p_right >> 8) & 0xFF, 0xE0, "DATE/DATM=1 must pass dst alpha bit7=1");
}

#[test]
fn tex_pool_evicts_cold_buckets_so_hot_sizes_keep_recycling() {
    let Some((device, queue)) = test_device() else { return };
    let mut gpu = GpuGs::new(device, queue, 1);
    gpu.frame_clock = 1;
    // Fill the pool to capacity with cold 16x16 textures.
    let cold: Vec<_> = (0..MAX_TEX_POOL).map(|_| gpu.acquire_texture(16, 16, 1)).collect();
    for tex in cold {
        gpu.recycle_texture(tex);
    }
    assert_eq!(gpu.tex_pool_count, MAX_TEX_POOL);

    // Keep a second, more recently used bucket in the full pool.
    gpu.frame_clock = 25;
    let warm = gpu.acquire_texture(64, 64, 1);
    let warm_id = warm.id;
    gpu.recycle_texture(warm);

    // Move to a later frame with a new hot 32x32 texture size.
    gpu.frame_clock = 50;
    let hot = gpu.acquire_texture(32, 32, 1);
    let hot_id = hot.id;
    let allocs_before = gpu.stats.tex_allocs;
    gpu.recycle_texture(hot);
    assert_eq!(gpu.tex_pool_count, MAX_TEX_POOL);

    // Re-acquiring 32x32 must hit the pool (evicting a cold 16x16) with zero new allocations.
    let reused = gpu.acquire_texture(32, 32, 1);
    assert_eq!(reused.id, hot_id);
    assert_eq!(gpu.acquire_texture(64, 64, 1).id, warm_id);
    assert_eq!(gpu.tex_pool_count, MAX_TEX_POOL - 2);
    assert_eq!(gpu.stats.tex_allocs, allocs_before);
}

#[test]
fn vu1_instancing_respects_state_changes_and_batch_lengths() {
    let Some((device, queue)) = test_device() else { return };
    let mut gs = Gs::default();
    gs.attach_gpu(device, queue, 1);
    setup_64x64(&mut gs);
    gs.write(reg::TEX0_1, 0x1000 | 1 << 14 | 4 << 26 | 4 << 30);
    let raw = [[0; 4]; 18];
    let send = |gs: &mut Gs, n: usize| {
        let desc = Vu1BatchDesc {
            variant: Vu1Variant::Unlit000,
            c_mat: [[0.0; 4]; 4],
            n_mat: [[0.0; 4]; 3],
            light_col: [[0.0; 4]; 3],
            ambient: [0.0; 4],
            point_pos: [0.0; 4],
            point_col: [0.0; 4],
            fog_zw: [0.0; 2],
            n_verts: n as u32,
            fan_flag: false,
            q_last: 1.0,
            raw_verts: &raw[..n * 3],
        };
        assert!(gs.draw_vu1_batch(4 | 16, desc, (0.0, 0.0, 1.0), 0));
    };
    send(&mut gs, 5);
    send(&mut gs, 6);
    gs.write(reg::SCISSOR_1, (31u64 << 16) | (63u64 << 48));
    send(&mut gs, 5);
    send(&mut gs, 4);
    let gpu = gs.gpu.as_ref().unwrap();
    let [.., merged, clipped, short] = gpu.pending.as_slice() else { panic!("missing draws") };
    assert_eq!((merged.instances, merged.vertex_end), (2, 12));
    assert_ne!(merged.scissor, clipped.scissor);
    assert_eq!((clipped.instances, clipped.vertex_end), (1, 9));
    assert_eq!((short.instances, short.vertex_end), (1, 6));
    assert_eq!(gpu.vu1_batches[0].meta[3], 5);
    assert_eq!(gpu.vu1_batches[1].meta[3], 6);
    gs.display_texture().unwrap();
}
