//! Hardware-accelerated PS2 GS renderer built on `wgpu`.
//!
//! Draws primitives into per-framebuffer `Rgba8Unorm` render targets (with
//! optional integer resolution scaling `1×..=4×` and 4× MSAA) and
//! `Depth32Float` depth buffers, decoding textures lazily from [`LocalMemory`] + [`Clut`] into a
//! page-generation-tracked GPU texture cache. With anisotropic filtering on,
//! decoded textures also get a mip chain and bilinear draws that wrap the way
//! hardware samplers do use them.

use super::display::Shown;
use super::draw::Vertex;
use super::memory::{self, LocalMemory, Swizzle, psm};
use super::reg;
use super::texpack::{HdImage, LookupState, TexturePacks};
use super::texture::{Clut, Texa};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

const UNIFORM_STRIDE: usize = 256;
const MAX_BATCH_VERTICES: usize = 262_144;
const MAX_VU1_BATCHES: usize = 8192;
const MAX_VU1_RAW_VERTS: usize = 262_144;
const MAX_TEX_CACHE: usize = 1024;
const MAX_TEX_POOL: usize = 256;
const MAX_BLIT_STAGING_POOL: usize = 32;

static NEXT_TEXTURE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn gs_stats_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ER_GS_STATS").is_some_and(|v| v != "0" && !v.is_empty()))
}

#[derive(Default)]
struct GsStats {
    window_start: Option<Instant>,
    vblanks: u32,
    flips: u32,
    last_shown_bp: Option<u32>,
    flushes: u32,
    render_passes: u32,
    draws: u32,
    verts: u64,
    mip_passes: u32,
    rt_blits: u32,
    rt_strips_coalesced: u32,
    readbacks: u32,
    tex_allocs: u32,
    tex_pool_hits: u32,
    tex_decodes: u32,
    feedback_copies: u32,
    feedback_reuses: u32,
    fb_miss_invalid: u32,
    fb_miss_overlap: u32,
    strip_verts: u64,
    flush_ns: u64,
    dec_ns: u64,
}

impl GsStats {
    fn on_frame(&mut self, shown_bp: u32) {
        if !gs_stats_enabled() {
            return;
        }
        let now = Instant::now();
        let start = *self.window_start.get_or_insert(now);
        self.vblanks += 1;
        if self.last_shown_bp.replace(shown_bp).is_some_and(|prev| prev != shown_bp) {
            self.flips += 1;
        }
        let elapsed = now.saturating_duration_since(start).as_secs_f32();
        if elapsed >= 1.0 {
            let f = self.flips.max(1) as f64;
            let sleep_ms = crate::fibers::take_idle_ns() as f64 / 1_000_000.0;
            let (vif_ns, gif_ns, iop_ns, disp_ns) = crate::fibers::take_subsystem_ns();
            let (unp_ns, vu_total_ns, kick_ns, vu_calls, vu_interp, vu_gpu) = crate::fibers::take_vif_detail_ns();
            let active_ms = (f64::from(elapsed) * 1000.0 - sleep_ms).max(0.0);
            let vif_ms = vif_ns as f64 / 1_000_000.0;
            let unp_ms = unp_ns as f64 / 1_000_000.0;
            let vu_ms = vu_total_ns.saturating_sub(kick_ns) as f64 / 1_000_000.0;
            let kick_ms = kick_ns as f64 / 1_000_000.0;
            let gif_ms = gif_ns as f64 / 1_000_000.0;
            let iop_ms = iop_ns as f64 / 1_000_000.0;
            let disp_ms = disp_ns as f64 / 1_000_000.0;
            let ee_ms = (active_ms - vif_ms - gif_ms - iop_ms - disp_ms).max(0.0);
            eprintln!(
                "[gs-stats] {:.1} game-fps ({:.1} vb/s) | /frame: work={:.2}ms (ee={:.2} vif={:.2}[unp={:.2} vu={:.2}({:.0}c/{:.0}i/{:.0}g) kick={:.2}] gif={:.2} iop={:.2} disp={:.2}) flush={:.1}({:.2}ms) pass={:.1} draw={:.1} vert={:.0}(strip={:.0}) mip={:.1} blit={:.1}(coal={:.1}) rb={:.1} fb={:.1}(reuse={:.1} inv={:.1} ovl={:.1}) tex={:.1}(pool={:.1}) dec={:.1}({:.2}ms)",
                self.flips as f32 / elapsed,
                self.vblanks as f32 / elapsed,
                active_ms / f,
                ee_ms / f,
                vif_ms / f,
                unp_ms / f,
                vu_ms / f,
                vu_calls as f64 / f,
                vu_interp as f64 / f,
                vu_gpu as f64 / f,
                kick_ms / f,
                gif_ms / f,
                iop_ms / f,
                disp_ms / f,
                self.flushes as f64 / f,
                (self.flush_ns as f64 / 1_000_000.0) / f,
                self.render_passes as f64 / f,
                self.draws as f64 / f,
                self.verts as f64 / f,
                self.strip_verts as f64 / f,
                self.mip_passes as f64 / f,
                self.rt_blits as f64 / f,
                self.rt_strips_coalesced as f64 / f,
                self.readbacks as f64 / f,
                self.feedback_copies as f64 / f,
                self.feedback_reuses as f64 / f,
                self.fb_miss_invalid as f64 / f,
                self.fb_miss_overlap as f64 / f,
                self.tex_allocs as f64 / f,
                self.tex_pool_hits as f64 / f,
                self.tex_decodes as f64 / f,
                (self.dec_ns as f64 / 1_000_000.0) / f,
            );
            let fallbacks: Vec<String> = crate::fibers::take_vu1_gpu_fallbacks()
                .iter()
                .zip(crate::fibers::VU1_FALLBACK_REASONS)
                .filter(|((n, _), _)| *n > 0)
                .map(|((n, sample), why)| format!("{why}={:.0}(0x{sample:X})", *n as f64 / f))
                .collect();
            if !fallbacks.is_empty() {
                eprintln!("[gs-stats] vu1 gpu fallbacks /frame: {}", fallbacks.join(" "));
            }
            let last_bp = self.last_shown_bp;
            *self = GsStats { window_start: Some(now), last_shown_bp: last_bp, ..Default::default() };
        }
    }
}

/// A rendered GS framebuffer ready for direct GPU presentation in the window.
#[derive(Clone)]
pub struct DisplayTexture {
    pub id: u64,
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
    pub width: u32,
    pub height: u32,
    /// Source rectangle in normalized `[u0, v0, u1, v1]` coordinates inside `texture`.
    pub uv: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct GpuVertex {
    pos: [f32; 4],
    color: [f32; 4],
    tex: [f32; 3],
    fog: f32,
}

const _: () = assert!(std::mem::size_of::<GpuVertex>() == 48);

const FLAG_TEXTURED: u32 = 1 << 0;
const FLAG_BILINEAR: u32 = 1 << 1;
const FLAG_FOG: u32 = 1 << 2;
const FLAG_TCC: u32 = 1 << 3;
const FLAG_FBA: u32 = 1 << 4;
const FLAG_ALPHA_TEST: u32 = 1 << 5;
const FLAG_ALPHA_INVERT: u32 = 1 << 6;
const FLAG_COLCLAMP: u32 = 1 << 7;
const FLAG_TFX_SHIFT: u32 = 8;
const FLAG_ATST_SHIFT: u32 = 10;
const FLAG_PREMUL_SHIFT: u32 = 13;
/// Sample with the hardware anisotropic sampler instead of PS2 bilinear.
const FLAG_HW_SAMPLE: u32 = 1 << 16;
/// Textured draw using perspective `STQ` (so `in.tex.z` is genuine `Q = 1/w`).
const FLAG_STQ: u32 = 1 << 17;
/// Destination alpha test enabled (`TEST.DATE`).
const FLAG_DATE: u32 = 1 << 18;
/// Destination alpha test match value (`TEST.DATM`).
const FLAG_DATM: u32 = 1 << 19;
/// PABE unblended pass: discard pixels with source alpha bit 7 set (`a >= 128`).
const FLAG_PABE_PASS: u32 = 1 << 20;
/// PABE blended pass: discard pixels with source alpha bit 7 clear (`a < 128`).
const FLAG_PABE_BLEND: u32 = 1 << 21;

const PREMUL_NONE: u32 = 0;
const PREMUL_SRC_ALPHA: u32 = 1;
const PREMUL_FIX: u32 = 2;
const PREMUL_ALPHA_SCALE: u32 = 3;
const PREMUL_ONE_PLUS_ALPHA: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct DrawParams {
    /// `[rt_w, rt_h, max_z, tex_scale]`
    viewport: [f32; 4],
    /// `[flags, aref, fix, fog_rgb]`
    flags: [u32; 4],
    /// `[mode, size, min, max]`
    wrap_u: [i32; 4],
    /// `[mode, size, min, max]`
    wrap_v: [i32; 4],
    /// `[tex_w, tex_h, res_scale, msaa]`
    tex_dim: [i32; 4],
    /// `[x_off, y_off, 0, 0]` in physical texels (for sampling a sub-region of an RT).
    tex_off: [i32; 4],
    /// `[sx, sy, 0, 0]`: texels per PS2 texel of an HD replacement, else 1.
    tex_hd: [i32; 4],
}

const _: () = assert!(std::mem::size_of::<DrawParams>() == 112);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RtKey {
    fbp: u32,
    fbw: u32,
    psm: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct DepthKey {
    zbp: u32,
    fbw: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum BlendKind {
    Replace,
    AlphaBlend,
    InvAlphaBlend,
    Additive,
    Subtractive,
    ConstBlend,
    InvConstBlend,
    OnePlusDstSrcAlpha,
    OnePlusDstConst,
    DstMulSrcAlpha,
    DstMulConst,
    DstMulInvSrcAlpha,
    DstMulInvConst,
    DstAlphaBlend,
    InvDstAlphaBlend,
    DstAlphaAdd,
    DstAlphaSub,
    KeepDst,
    Zero,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PipelineKey {
    ztest: u8,
    zwrite: bool,
    has_depth: bool,
    blend: BlendKind,
    color_mask: u32,
    /// True for the native GPU `vs_vu1` vertex-pulling pipeline (`CODE_000`/`200`/`400`).
    vu1: bool,
}

/// Which Eternal Ring VU1 microprogram produced a GPU-offloaded batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vu1Variant {
    /// `CODE_000`: unlit, pre-colored, textured, fogged (stride 3).
    Unlit000 = 0,
    /// `CODE_200`: 3 directional lights + ambient, modulated by vertex color, alpha 128 (stride 4).
    Lit200 = 1,
    /// `CODE_400`: `CODE_200` + 1 point light (stride 4).
    PointLit400 = 2,
}

/// Parameters for submitting one VU1 batch directly to [`GpuGs::draw_vu1_batch`].
pub struct Vu1BatchDesc<'a> {
    pub variant: Vu1Variant,
    /// Columns of `C = WORLD_SCREEN * LOCAL_WORLD` (`vf1..=vf4`).
    pub c_mat: [[f32; 4]; 4],
    /// Columns of `L * B` (`vf5..=vf7`, used by `Lit200`/`PointLit400`).
    pub n_mat: [[f32; 4]; 3],
    /// Directional light colors (`vf8..=vf10`).
    pub light_col: [[f32; 4]; 3],
    /// Ambient color (`vf11`).
    pub ambient: [f32; 4],
    /// Point light `(lpl.xyz, inv_r)` (`vf12`, `PointLit400`).
    pub point_pos: [f32; 4],
    /// Point light color (`vf13`, `PointLit400`).
    pub point_col: [f32; 4],
    /// Fog parameters `(fz, fw)` from `mem[20].zw` (`000`/`200`) or `vf16.zw` (`400`).
    pub fog_zw: [f32; 2],
    /// Number of input vertices (`NLOOP >= 3`).
    pub n_verts: u32,
    /// Triangle fan cull flag (`tag.w & 1`).
    pub fan_flag: bool,
    /// `q = 1 / clip.w` of the last vertex, for Q-dependent `TEX1` LOD selection.
    pub q_last: f32,
    /// Raw VU1 input quadwords (`n_verts * stride`, bit-exact `f32` lanes).
    pub raw_verts: &'a [[f32; 4]],
}

/// GPU storage layout for one `vs_vu1` batch (240 bytes, matches WGSL `Vu1Batch`).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Vu1BatchUniform {
    c_mat: [[f32; 4]; 4],
    n_mat: [[f32; 4]; 3],
    light_col: [[f32; 4]; 3],
    ambient: [f32; 4],
    point_pos: [f32; 4],
    point_col: [f32; 4],
    fog_tex: [f32; 4],
    /// `[raw_base_qword, variant | (kind << 2) | (fan << 5) | (gouraud << 6) | (textured << 7), prov, n_verts]`
    meta: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<Vu1BatchUniform>() == 240);

impl Vu1BatchUniform {
    const ZERO: Self = Vu1BatchUniform {
        c_mat: [[0.0; 4]; 4],
        n_mat: [[0.0; 4]; 3],
        light_col: [[0.0; 4]; 3],
        ambient: [0.0; 4],
        point_pos: [0.0; 4],
        point_col: [0.0; 4],
        fog_tex: [0.0; 4],
        meta: [0; 4],
    };
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct TexCacheKey {
    tbp: u32,
    tbw: u32,
    psm: u32,
    decode_w: u32,
    decode_h: u32,
    clut_hash: u64,
    cpsm: u32,
    texa: u64,
}

struct PooledTexture {
    id: u64,
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    /// Pre-built compute mipmap bind groups (`level - 1 -> level`) and target dimensions.
    mip_dispatches: Vec<(wgpu::BindGroup, u32, u32)>,
}

struct CachedTexture {
    res: PooledTexture,
    built_gen: u64,
    /// Last `gen_clock` at which `built_gen == max_page_gen(pages)` was confirmed.
    validated_clock: u64,
    last_used: u64,
    /// `flush_serial` of the batch that last bound `res.bind_group`.
    in_flight_flush: u64,
    /// Whether mip levels `1..` match the current level-0 pixels.
    mips_valid: bool,
    /// `frame_clock` when its pages last changed under it and it was decoded again.
    last_rebuild: Option<u64>,
    /// Texels per PS2 texel `[sx, sy]`: above 1 for an HD replacement.
    hd: [i32; 2],
    /// True while a background HD texture pack decode is in flight for this texture.
    hd_pending: bool,
}

impl CachedTexture {
    /// Rebuilt on consecutive frames (an animated texture): mip chains are
    /// skipped until it settles, instead of regenerating them every frame.
    fn volatile(&self, frame_clock: u64) -> bool {
        self.last_rebuild.is_some_and(|f| f + 2 > frame_clock)
    }
}

struct PendingMip {
    _texture: wgpu::Texture,
    dispatches: Vec<(wgpu::BindGroup, u32, u32)>,
}

struct PendingCopy {
    src_rt: RtKey,
    src_x: u32,
    src_y: u32,
    dst: wgpu::Texture,
    width: u32,
    height: u32,
}

struct FeedbackSnapshot {
    id: u64,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    bind_group: wgpu::BindGroup,
    /// True while this snapshot reflects the RT prior to the current run of feedback draws.
    valid: bool,
    /// Logical GS pixel bounds `[min_x, min_y, max_x, max_y]` written to the RT since
    /// this snapshot was captured (`None` = nothing written yet).
    dirty_rect: Option<[f32; 4]>,
}

struct RenderTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// With MSAA, where drawing goes; it resolves into `view` after every pass,
    /// so whatever writes `texture` must write this too.
    msaa_view: Option<wgpu::TextureView>,
    tex_bind_group: wgpu::BindGroup,
    width: u32,
    height: u32,
    pages: (u32, u32),
    gpu_dirty: bool,
    cpu_gen: u64,
    /// Deferred CPU->GPU upload rects `[x0, y0, w, h]`, coalesced across adjacent strips.
    pending_blits: Vec<[u32; 4]>,
    /// Reusable full-RT snapshot for self-sampling feedback loops (coalesces non-overlapping strips).
    feedback_snap: Option<FeedbackSnapshot>,
}

impl RenderTarget {
    fn color_attachment(&self) -> wgpu::RenderPassColorAttachment<'_> {
        self.color_attachment_with(wgpu::LoadOp::Load)
    }

    fn color_attachment_with(&self, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPassColorAttachment<'_> {
        let (view, resolve_target) = match &self.msaa_view {
            Some(msaa) => (msaa, Some(&self.view)),
            None => (&self.view, None),
        };
        wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        }
    }
}

struct DepthTarget {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
}

#[derive(Clone)]
enum TexSource {
    Dummy,
    /// Bound GPU texture (`(unique_id, bind_group)`), safe across mid-frame VRAM overwrites.
    Bound(u64, wgpu::BindGroup),
    Rt(RtKey),
    /// Reusable full-RT snapshot for self-sampling feedback draws.
    Feedback(RtKey),
}

#[derive(Clone)]
struct PendingDraw {
    rt: RtKey,
    depth: Option<DepthKey>,
    pipeline: PipelineKey,
    scissor: [u32; 4],
    blend_const: f32,
    tex: TexSource,
    /// When `TEST.DATE` is active, the RT whose feedback snapshot provides destination alpha.
    date_rt: Option<RtKey>,
    uniform_offset: u32,
    vertex_start: u32,
    vertex_end: u32,
    sampler_idx: u8,
}

struct FastDrawCache {
    attributes: u64,
    offset: (i32, i32),
    textured: bool,
    uv_mode: bool,
    gouraud: bool,
    tex_w_f: f32,
    tex_h_f: f32,
    max_z: f32,
    q_dependent: bool,
    /// Set when AF is on and bilinear `REPEAT`/`CLAMP` sprites may need mipmaps if minified.
    check_sprite_min: bool,
    hw_sample_active: bool,
    rt_key: RtKey,
    scissor: [i32; 4],
    writes_color: bool,
    /// Fallback provenance when `self.provenance == 0` (`1.0` for depth-tested 3D, `0.0` for 2D/sprites).
    fallback_prov: f32,
}

/// One flushed batch of GPU commands captured for high-refresh presentation replay.
struct RecordedBatch {
    copies: Vec<RtKey>,
    draws: Vec<PendingDraw>,
    vertices: Vec<GpuVertex>,
    uniforms: Vec<u8>,
    vu1_batches: Vec<Vu1BatchUniform>,
    vu1_raw_verts: Vec<[f32; 4]>,
}

/// An immutable, self-contained 60 Hz frame captured by [`GpuGs`] for interpolated
/// high-refresh replay on the window thread via [`SceneReplayer`].
pub struct RecordedFrame {
    id: u64,
    batches: Vec<RecordedBatch>,
    shown_rt: RtKey,
    src_x: u32,
    src_y: u32,
    copy_w: u32,
    copy_h: u32,
    scale: u32,
    msaa: u32,
    anisotropy: u16,
    rts: Vec<(RtKey, u32, u32)>,
    depths: Vec<(DepthKey, u32, u32)>,
}

impl RecordedFrame {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn shown_fbp(&self) -> u32 {
        self.shown_rt.fbp
    }

    pub fn draw_count(&self) -> usize {
        self.batches.iter().map(|b| b.draws.len()).sum()
    }

    /// Diagnostic counts for `ER_INTERP_DEBUG=1`:
    /// `(rt_samples, rt_samples_undrawn, prov2d_ztested)`.
    pub fn debug_counts(&self) -> (usize, usize, usize) {
        let mut drawn_rts: Vec<RtKey> = Vec::new();
        let mut rt_samples = 0usize;
        let mut rt_samples_undrawn = 0usize;
        let mut prov2d_ztested = 0usize;
        for batch in &self.batches {
            for draw in &batch.draws {
                if let TexSource::Rt(src_rk) = draw.tex {
                    rt_samples += 1;
                    if !drawn_rts.contains(&src_rk) {
                        rt_samples_undrawn += 1;
                    }
                }
                if draw.pipeline.ztest != 1 {
                    let is_prov2d = if draw.pipeline.vu1 {
                        batch.vu1_batches.get(draw.vertex_start as usize).is_some_and(|b| b.meta[2] == 0)
                    } else {
                        batch.vertices.get(draw.vertex_start as usize).is_some_and(|v| v.pos[3] < 0.5)
                    };
                    if is_prov2d {
                        prov2d_ztested += 1;
                    }
                }
                if !drawn_rts.contains(&draw.rt) {
                    drawn_rts.push(draw.rt);
                }
            }
        }
        (rt_samples, rt_samples_undrawn, prov2d_ztested)
    }
}

impl std::fmt::Debug for RecordedFrame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordedFrame").field("id", &self.id).field("draws", &self.draw_count()).finish()
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct ReprojParams {
    /// `[az, cz, active (0.0/1.0), matrix_count]`
    proj: [f32; 4],
}

const IDENTITY_MAT4: [[f32; 4]; 4] =
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

struct PresentSlot {
    id: u64,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    width: u32,
    height: u32,
}

pub struct GpuGs {
    device: wgpu::Device,
    queue: wgpu::Queue,
    scale: u32,
    msaa: u32,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    uniform_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    blit_bgl: wgpu::BindGroupLayout,
    blit_shader: wgpu::ShaderModule,
    blit_layout: wgpu::PipelineLayout,
    blit_pipeline: wgpu::RenderPipeline,
    /// For drawing into multisampled render targets; made when MSAA is first turned on.
    blit_pipeline_msaa: Option<wgpu::RenderPipeline>,
    blit_nearest: wgpu::Sampler,
    blit_linear: wgpu::Sampler,
    mip_bgl: wgpu::BindGroupLayout,
    mip_pipeline: wgpu::ComputePipeline,
    /// 1 (off), 2, 4, 8 or 16.
    anisotropy: u16,
    sampler_bgl: wgpu::BindGroupLayout,
    /// Anisotropic samplers indexed by [`sampler_index`].
    sampler_bgs: [wgpu::BindGroup; 4],
    /// Reprojection + GPU VU1 + DATE bind group layout & buffers (`@group(3)`).
    reproj_bgl: wgpu::BindGroupLayout,
    reproj_params_buf: wgpu::Buffer,
    reproj_corr_buf: wgpu::Buffer,
    reproj_bg: wgpu::BindGroup,
    /// Cached `@group(3)` bind groups with a specific feedback snapshot bound for `TEST.DATE`.
    date_reproj_bgs: HashMap<u64, wgpu::BindGroup>,
    vu1_batches: Vec<Vu1BatchUniform>,
    vu1_raw_verts: Vec<[f32; 4]>,
    vu1_batch_buf: wgpu::Buffer,
    vu1_batch_cap: usize,
    vu1_raw_buf: wgpu::Buffer,
    vu1_raw_cap: usize,
    dummy_view: wgpu::TextureView,
    dummy_tex_bg: wgpu::BindGroup,
    pipelines: HashMap<PipelineKey, wgpu::RenderPipeline>,
    rts: HashMap<RtKey, RenderTarget>,
    depths: HashMap<DepthKey, DepthTarget>,
    tex_cache: HashMap<TexCacheKey, CachedTexture>,
    /// Reusable GPU textures keyed by `(width, height, mip_level_count)`.
    tex_pool: HashMap<(u32, u32, u32), Vec<PooledTexture>>,
    tex_pool_count: usize,
    /// In-flight textures replaced mid-batch; recycled into `tex_pool` once safe.
    retired_textures: Vec<(u64, PooledTexture)>,
    /// Reusable staging textures for RT CPU->GPU upload blits, keyed by `(width, height)`.
    blit_staging_pool: HashMap<(u32, u32), Vec<(wgpu::Texture, wgpu::BindGroup)>>,
    blit_staging_count: usize,
    /// Mipmap chains queued for generation at the start of the next `flush()` encoder.
    pending_mips: Vec<PendingMip>,
    /// Feedback RT sub-rectangle copies queued for the start of the next `flush()` encoder.
    pending_copies: Vec<PendingCopy>,
    page_gen: [u64; memory::PAGES as usize],
    gen_clock: u64,
    frame_clock: u64,
    flush_serial: u64,
    vertices: Vec<GpuVertex>,
    uniforms: Vec<u8>,
    pending: Vec<PendingDraw>,
    /// `DrawParams` of `pending.last()` for draw-call merging without embedding 112 B in every `PendingDraw`.
    last_draw_params: Option<DrawParams>,
    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    uniform_buf: wgpu::Buffer,
    uniform_cap: usize,
    uniform_bg: wgpu::BindGroup,
    decode_buf: Vec<u8>,
    last_rt: Option<(RtKey, u32, u64)>,
    last_tex: Option<(TexCacheKey, u64, bool, u64, wgpu::BindGroup, [i32; 2])>,
    /// Texture dumping and HD replacements, if set up.
    packs: Option<TexturePacks>,
    fast_draw: Option<FastDrawCache>,
    /// True while at least one RT holds a valid reusable feedback snapshot.
    has_valid_feedback_snap: bool,
    /// Ring of frozen display snapshots so the window thread never samples an
    /// active render target while the game thread clears or redraws it.
    present_ring: [Option<PresentSlot>; 3],
    present_idx: usize,
    /// Provenance ID written to `GpuVertex.pos.w` (`0` = 2D/unreprojected, `1` = camera, `2` = viewmodel, `3+` = object/part).
    provenance: u32,
    /// Whether to record each 60 Hz frame as a [`RecordedFrame`] for high-refresh replay.
    record_replay: bool,
    rec_replayable: bool,
    rec_batches: Vec<RecordedBatch>,
    last_recorded: Option<std::sync::Arc<RecordedFrame>>,
    stats: GsStats,
}

impl GpuGs {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue, scale: u32) -> Self {
        let scale = scale.clamp(1, 4);
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gs_shader"),
            source: wgpu::ShaderSource::Wgsl(GS_SHADER.into()),
        });
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gs_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_SHADER.into()),
        });
        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<DrawParams>() as u64),
                },
                count: None,
            }],
        });
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_tex_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let sampler_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_sampler_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            }],
        });
        let sampler_bgs = make_sampler_bgs(&device, &sampler_bgl, 1);
        let reproj_bgl = make_reproj_bgl(&device);
        let vu1_batch_cap = 256usize;
        let vu1_raw_cap = 4096usize;
        let vu1_batch_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_vu1_batches"),
            size: (vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vu1_raw_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_vu1_raw_verts"),
            size: (vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_dummy_tex"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy_tex.as_image_copy(),
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_tex_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_dummy_bg"),
            layout: &tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&dummy_view) }],
        });
        let (reproj_params_buf, reproj_corr_buf, reproj_bg) =
            make_identity_reproj(&device, &queue, &reproj_bgl, &vu1_batch_buf, &vu1_raw_buf, &dummy_view);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gs_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl), Some(&sampler_bgl), Some(&reproj_bgl)],
            immediate_size: 0,
        });
        let (mip_bgl, mip_pipeline) = make_mip_pipeline(&device);
        let blit_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_blit_bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let blit_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gs_blit_layout"),
            bind_group_layouts: &[Some(&blit_bgl)],
            immediate_size: 0,
        });
        let blit_pipeline = make_blit_pipeline(&device, &blit_layout, &blit_shader, 1);
        let blit_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gs_blit_nearest"),
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let blit_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gs_blit_linear"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let vertex_cap = 4096;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_vertices"),
            size: (vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_cap = 256 * UNIFORM_STRIDE;
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_uniforms"),
            size: uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = make_uniform_bg(&device, &uniform_bgl, &uniform_buf);

        GpuGs {
            device,
            queue,
            scale,
            msaa: 1,
            shader,
            pipeline_layout,
            uniform_bgl,
            tex_bgl,
            blit_bgl,
            blit_shader,
            blit_layout,
            blit_pipeline,
            blit_pipeline_msaa: None,
            blit_nearest,
            blit_linear,
            mip_bgl,
            mip_pipeline,
            anisotropy: 1,
            sampler_bgl,
            sampler_bgs,
            reproj_bgl,
            reproj_params_buf,
            reproj_corr_buf,
            reproj_bg,
            date_reproj_bgs: HashMap::new(),
            vu1_batches: Vec::with_capacity(256),
            vu1_raw_verts: Vec::with_capacity(8192),
            vu1_batch_buf,
            vu1_batch_cap,
            vu1_raw_buf,
            vu1_raw_cap,
            dummy_view,
            dummy_tex_bg,
            pipelines: HashMap::new(),
            rts: HashMap::new(),
            depths: HashMap::new(),
            tex_cache: HashMap::new(),
            tex_pool: HashMap::new(),
            tex_pool_count: 0,
            retired_textures: Vec::new(),
            blit_staging_pool: HashMap::new(),
            blit_staging_count: 0,
            pending_mips: Vec::new(),
            pending_copies: Vec::new(),
            page_gen: [1; memory::PAGES as usize],
            gen_clock: 1,
            frame_clock: 0,
            flush_serial: 1,
            vertices: Vec::with_capacity(4096),
            uniforms: Vec::with_capacity(64 * UNIFORM_STRIDE),
            pending: Vec::with_capacity(256),
            last_draw_params: None,
            vertex_buf,
            vertex_cap,
            uniform_buf,
            uniform_cap,
            uniform_bg,
            decode_buf: Vec::new(),
            last_rt: None,
            last_tex: None,
            packs: None,
            fast_draw: None,
            has_valid_feedback_snap: false,
            present_ring: [None, None, None],
            present_idx: 0,
            provenance: 0,
            record_replay: false,
            rec_replayable: true,
            rec_batches: Vec::new(),
            last_recorded: None,
            stats: GsStats::default(),
        }
    }

    pub fn set_record_replay(&mut self, enabled: bool) {
        if self.record_replay != enabled {
            self.record_replay = enabled;
            self.rec_batches.clear();
            self.rec_replayable = true;
            if !enabled {
                self.last_recorded = None;
            }
        }
    }

    pub fn is_recording(&self) -> bool {
        self.record_replay
    }

    pub fn set_provenance(&mut self, provenance: u32) {
        self.provenance = provenance;
    }

    pub fn last_recorded_frame(&self) -> Option<std::sync::Arc<RecordedFrame>> {
        self.last_recorded.clone()
    }

    pub fn scale(&self) -> u32 {
        self.scale
    }

    pub fn msaa(&self) -> u32 {
        self.msaa
    }

    pub fn set_scale(&mut self, mem: &LocalMemory, scale: u32) {
        let scale = scale.clamp(1, 4);
        if scale != self.scale {
            self.drop_targets(mem);
            self.scale = scale;
        }
    }

    pub fn anisotropy(&self) -> u16 {
        self.anisotropy
    }

    /// Rounds `level` down to 1, 2, 4, 8 or 16; 1 turns anisotropic filtering
    /// off. Turning it on or off rebuilds decoded textures (with or without
    /// mips) from VRAM on their next use; render targets are untouched.
    pub fn set_anisotropy(&mut self, level: u16) {
        let level = 1u16 << level.clamp(1, 16).ilog2();
        if level == self.anisotropy {
            return;
        }
        self.flush();
        if (level > 1) != (self.anisotropy > 1) {
            self.tex_cache.clear();
            self.tex_pool.clear();
            self.tex_pool_count = 0;
            self.last_tex = None;
        }
        self.anisotropy = level;
        self.sampler_bgs = make_sampler_bgs(&self.device, &self.sampler_bgl, level);
        self.fast_draw = None;
    }

    /// 4 samples, or 1 for anything else.
    pub fn set_msaa(&mut self, mem: &LocalMemory, samples: u32) {
        let samples = if samples == 4 { 4 } else { 1 };
        if samples == self.msaa {
            return;
        }
        self.drop_targets(mem);
        self.msaa = samples;
        self.pipelines.clear();
        if samples > 1 && self.blit_pipeline_msaa.is_none() {
            self.blit_pipeline_msaa =
                Some(make_blit_pipeline(&self.device, &self.blit_layout, &self.blit_shader, samples));
        }
    }

    /// Saves what the GPU drew into `mem` and forgets every target, so the
    /// next draw makes them again, from `mem`, at the current scale and MSAA.
    fn drop_targets(&mut self, mem: &LocalMemory) {
        self.flush();
        let all_rts: Vec<RtKey> = self.rts.keys().copied().collect();
        for key in all_rts {
            self.flush_rt_blits(mem, key);
        }
        let dirty: Vec<RtKey> = self.rts.iter().filter(|(_, rt)| rt.gpu_dirty).map(|(&k, _)| k).collect();
        self.gen_clock += 1;
        for key in dirty {
            self.readback_rt_to_mem(mem, key);
            // Textures decoded from these pages are stale now.
            let (g, pages) = (self.gen_clock, self.rts[&key].pages);
            for_each_page(pages, |p| self.page_gen[p] = g);
        }
        self.rts.clear();
        self.depths.clear();
        self.date_reproj_bgs.clear();
        self.present_ring = [None, None, None];
        self.last_rt = None;
        self.last_tex = None;
        self.fast_draw = None;
        self.has_valid_feedback_snap = false;
    }

    /// Invalidates the per-primitive fast-path draw cache when GS registers or
    /// the CLUT change.
    #[inline(always)]
    pub fn invalidate_state(&mut self) {
        self.fast_draw = None;
    }

    /// If an upcoming upload overlaps a dirty GPU RT with a different layout
    /// (format/base/width), read back the RT into `mem` before the upload writes
    /// into `mem` so unaffected pixels are preserved.
    pub fn sync_mismatched_rt_before_upload(
        &mut self,
        mem: &LocalMemory,
        pages: (u32, u32),
        rect: (u32, u32, u32, u32, u32, u32, u32),
    ) {
        let (up_psm, dbp, dbw, _, _, _, _) = rect;
        let dirty: Vec<RtKey> = self
            .rts
            .iter()
            .filter(|&(k, rt)| {
                rt.gpu_dirty
                    && pages_overlap(rt.pages, pages)
                    && !(up_psm == k.psm && dbp == k.fbp * 32 && dbw == k.fbw)
            })
            .map(|(&k, _)| k)
            .collect();
        if !dirty.is_empty() {
            self.flush();
            for key in dirty {
                self.flush_rt_blits(mem, key);
                self.readback_rt_to_mem(mem, key);
            }
        }
    }

    /// Bumps VRAM page generation counters and queues updates for any overlapping
    /// GPU render targets after a host-to-local upload or local-to-local copy into
    /// `mem`.
    ///
    /// Does NOT flush pending draws when only cached textures' VRAM pages are
    /// overwritten: each queued draw holds its own bound `wgpu::BindGroup`, and
    /// `ensure_texture` retires in-flight textures into a recycle pool instead of
    /// mutating them in place.
    pub fn notify_mem_write(
        &mut self,
        mem: &LocalMemory,
        pages: (u32, u32),
        rect: Option<(u32, u32, u32, u32, u32, u32, u32)>,
    ) {
        self.fast_draw = None;
        let overlapping: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        if !overlapping.is_empty()
            && self
                .pending
                .iter()
                .any(|d| overlapping.contains(&d.rt) || matches!(d.tex, TexSource::Rt(rk) if overlapping.contains(&rk)))
        {
            self.flush();
        }
        self.gen_clock += 1;
        let g = self.gen_clock;
        for_each_page(pages, |p| self.page_gen[p] = g);

        // Queue updates for any existing render targets whose pages overlap the upload.
        // Adjacent strips (e.g. title screen's 8x 640x32 background strips) coalesce
        // into a single blit flushed lazily on next draw/sample/display/readback.
        for key in overlapping {
            if let Some((up_psm, dbp, dbw, x0, y0, w, h)) = rect
                && up_psm == key.psm
                && dbp == key.fbp * 32
                && dbw == key.fbw
                && w > 0
                && h > 0
            {
                self.ensure_rt_height(mem, key, y0 + h);
                self.queue_rt_blit(key, x0, y0, w, h);
                let rt_pages = self.rts[&key].pages;
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            } else if let Some(rt) = self.rts.get(&key) {
                let (w, h, rt_pages) = (rt.width, rt.height, rt.pages);
                self.queue_rt_blit(key, 0, 0, w, h);
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            }
        }
    }

    /// Reads back any `gpu_dirty` render targets overlapping `pages` into `mem`.
    pub fn sync_to_mem(&mut self, mem: &LocalMemory, pages: (u32, u32)) -> bool {
        let dirty: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| rt.gpu_dirty && pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        if dirty.is_empty() {
            return false;
        }
        self.flush();
        self.gen_clock += 1;
        for key in dirty {
            self.flush_rt_blits(mem, key);
            self.readback_rt_to_mem(mem, key);
            if let Some(rt_pages) = self.rts.get(&key).map(|rt| rt.pages) {
                let g = self.gen_clock;
                for_each_page(rt_pages, |p| self.page_gen[p] = g);
                if let Some(rt) = self.rts.get_mut(&key) {
                    rt.cpu_gen = g;
                }
            }
        }
        true
    }

    /// Reads back every `gpu_dirty` render target into `mem` (used by `Tab` GS memory view).
    pub fn sync_all_to_mem(&mut self, mem: &LocalMemory) {
        self.sync_to_mem(mem, (0, memory::PAGES));
    }

    /// Queues a batch of packed `ST + RGBAQ + XYZF2/XYZF3` triangle-strip vertices
    /// directly on the `fast_draw` path, converting each strip vertex once instead of
    /// three times per triangle. Returns the number of triplets consumed (`0` if the
    /// caller should fall back to single-vertex submission).
    pub fn push_packed_strip(
        &mut self,
        attributes: u64,
        chunks: &[[u128; 3]],
        queue: &mut [Vertex; 3],
        queued: &mut usize,
        uv_u: f32,
        uv_v: f32,
    ) -> usize {
        let Some(fc) = &self.fast_draw else {
            return 0;
        };
        if fc.attributes != attributes || fc.q_dependent || self.pending.is_empty() {
            return 0;
        }
        let max_chunks = MAX_BATCH_VERTICES.saturating_sub(self.vertices.len()) / 3;
        let n = chunks.len().min(max_chunks);
        if n == 0 {
            return 0;
        }

        let (ox, oy) = fc.offset;
        let textured = fc.textured;
        let uv_mode = fc.uv_mode;
        let gouraud = fc.gouraud;
        let tex_w_f = fc.tex_w_f;
        let tex_h_f = fc.tex_h_f;
        let max_z = fc.max_z;
        let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
        let fc_rt = fc.rt_key;
        let fc_scissor = fc.scissor;
        let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
        let start_v = self.vertices.len();

        let from_vertex = |vert: &Vertex| -> GpuVertex {
            let x = (vert.x - ox) as f32 * (1.0 / 16.0);
            let y = (vert.y - oy) as f32 * (1.0 / 16.0);
            let z = (vert.z as f32).min(max_z);
            let tex = if !textured {
                [0.0, 0.0, 1.0]
            } else if uv_mode {
                [vert.u, vert.v, 1.0]
            } else {
                [vert.s * tex_w_f, vert.t * tex_h_f, vert.q]
            };
            GpuVertex { pos: [x, y, z, prov], color: unpack_rgba(vert.rgba), tex, fog: f32::from(vert.fog) }
        };

        let mut qlen = *queued;
        let mut g0 = if qlen >= 1 {
            from_vertex(&queue[0])
        } else {
            GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }
        };
        let mut g1 = if qlen >= 2 {
            from_vertex(&queue[1])
        } else {
            GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }
        };

        self.vertices.reserve(n * 3);
        for chunk in &chunks[..n] {
            let q_st = chunk[0];
            let q_rgba = chunk[1];
            let q_xyzf = chunk[2];
            let w0 = q_xyzf as u32;
            let w1 = (q_xyzf >> 32) as u32;
            let w2 = (q_xyzf >> 64) as u32;
            let w3 = (q_xyzf >> 96) as u32;
            let no_kick = w3 & (1 << 15) != 0;
            let x = ((w0 & 0xFFFF) as i32 - ox) as f32 * (1.0 / 16.0);
            let y = ((w1 & 0xFFFF) as i32 - oy) as f32 * (1.0 / 16.0);
            let z = (((w2 >> 4) & 0xFF_FFFF) as f32).min(max_z);
            let fog = ((w3 >> 4) & 0xFF) as f32;
            let color = [
                ((q_rgba as u32) & 0xFF) as f32,
                (((q_rgba >> 32) as u32) & 0xFF) as f32,
                (((q_rgba >> 64) as u32) & 0xFF) as f32,
                (((q_rgba >> 96) as u32) & 0xFF) as f32,
            ];
            let tex = if !textured {
                [0.0, 0.0, 1.0]
            } else if uv_mode {
                [uv_u, uv_v, 1.0]
            } else {
                let s = f32::from_bits(q_st as u32);
                let t = f32::from_bits((q_st >> 32) as u32);
                let q = f32::from_bits((q_st >> 64) as u32);
                [s * tex_w_f, t * tex_h_f, q]
            };
            let cur = GpuVertex { pos: [x, y, z, prov], color, tex, fog };
            if qlen == 2 {
                if !no_kick {
                    if gouraud {
                        self.vertices.push(g0);
                        self.vertices.push(g1);
                        self.vertices.push(cur);
                    } else {
                        self.vertices.push(GpuVertex { color, ..g0 });
                        self.vertices.push(GpuVertex { color, ..g1 });
                        self.vertices.push(cur);
                    }
                }
                g0 = g1;
                g1 = cur;
            } else if qlen == 0 {
                g0 = cur;
                qlen = 1;
            } else {
                g1 = cur;
                qlen = 2;
            }
        }
        self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
        self.stats.strip_verts += (self.vertices.len() - start_v) as u64;
        if track_dirty && self.vertices.len() > start_v {
            let draw_rect = prim_screen_rect(&self.vertices[start_v..], fc_scissor);
            self.mark_feedback_dirty(fc_rt, draw_rect);
        }

        // Reconstruct the trailing 1-2 `Vertex` queue slots so any non-fast-path continuation matches exactly.
        let decode_vertex = |chunk: &[u128; 3]| -> Vertex {
            let q_st = chunk[0];
            let q_rgba = chunk[1];
            let q_xyzf = chunk[2];
            let rgba = ((q_rgba as u32) & 0xFF)
                | (((q_rgba >> 32) as u32) & 0xFF) << 8
                | (((q_rgba >> 64) as u32) & 0xFF) << 16
                | (((q_rgba >> 96) as u32) & 0xFF) << 24;
            let w0 = q_xyzf as u32;
            let w1 = (q_xyzf >> 32) as u32;
            let w2 = (q_xyzf >> 64) as u32;
            let w3 = (q_xyzf >> 96) as u32;
            Vertex {
                x: (w0 & 0xFFFF) as i32,
                y: (w1 & 0xFFFF) as i32,
                z: (w2 >> 4) & 0xFF_FFFF,
                rgba,
                q: f32::from_bits((q_st >> 64) as u32),
                s: f32::from_bits(q_st as u32),
                t: f32::from_bits((q_st >> 32) as u32),
                u: uv_u,
                v: uv_v,
                fog: ((w3 >> 4) & 0xFF) as u8,
            }
        };
        if n >= 2 {
            queue[0] = decode_vertex(&chunks[n - 2]);
            queue[1] = decode_vertex(&chunks[n - 1]);
            *queued = 2;
        } else {
            // n == 1
            let v = decode_vertex(&chunks[0]);
            match *queued {
                0 => {
                    queue[0] = v;
                    *queued = 1;
                }
                1 => {
                    queue[1] = v;
                    *queued = 2;
                }
                _ => {
                    queue[0] = queue[1];
                    queue[1] = v;
                    *queued = 2;
                }
            }
        }
        n
    }

    /// Queues one GS primitive for GPU rasterisation.
    #[allow(clippy::too_many_arguments)]
    pub fn push_primitive(
        &mut self,
        regs: &[u64],
        mem: &LocalMemory,
        clut: &Clut,
        attributes: u64,
        kind: u64,
        v: [Vertex; 3],
        q_last: f32,
    ) {
        if let Some(fc) = &self.fast_draw
            && fc.attributes == attributes
            && !fc.q_dependent
            && !self.pending.is_empty()
            && self.vertices.len() + 6 <= MAX_BATCH_VERTICES
            && !(kind == 6
                && fc.check_sprite_min
                && sprite_is_minified(&v, fc.uv_mode, fc.tex_w_f, fc.tex_h_f, self.scale) != fc.hw_sample_active)
        {
            if matches!(kind, 3..=5) {
                let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
                let (fc_rt, fc_scissor) = (fc.rt_key, fc.scissor);
                let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
                let flat = v[2].rgba;
                let make_v = |vert: &Vertex| -> GpuVertex {
                    let x = (vert.x - fc.offset.0) as f32 * (1.0 / 16.0);
                    let y = (vert.y - fc.offset.1) as f32 * (1.0 / 16.0);
                    let z = (vert.z as f32).min(fc.max_z);
                    let tex = if !fc.textured {
                        [0.0, 0.0, 1.0]
                    } else if fc.uv_mode {
                        [vert.u, vert.v, 1.0]
                    } else {
                        [vert.s * fc.tex_w_f, vert.t * fc.tex_h_f, vert.q]
                    };
                    GpuVertex {
                        pos: [x, y, z, prov],
                        color: unpack_rgba(if fc.gouraud { vert.rgba } else { flat }),
                        tex,
                        fog: f32::from(vert.fog),
                    }
                };
                let gv = [make_v(&v[0]), make_v(&v[1]), make_v(&v[2])];
                self.vertices.extend_from_slice(&gv);
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
                if track_dirty {
                    self.mark_feedback_dirty(fc_rt, prim_screen_rect(&gv, fc_scissor));
                }
                return;
            }
            let track_dirty = self.has_valid_feedback_snap && fc.writes_color;
            let (fc_rt, fc_scissor) = (fc.rt_key, fc.scissor);
            let prov = if self.provenance != 0 { self.provenance as f32 } else { fc.fallback_prov };
            let mut prim_verts = [GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }; 6];
            let vcount = build_vertices(
                &mut prim_verts,
                kind,
                &v,
                fc.offset,
                fc.textured,
                fc.uv_mode,
                fc.gouraud,
                fc.tex_w_f,
                fc.tex_h_f,
                fc.max_z,
                prov,
            );
            if vcount > 0 {
                self.vertices.extend_from_slice(&prim_verts[..vcount]);
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
                if track_dirty {
                    self.mark_feedback_dirty(fc_rt, prim_screen_rect(&prim_verts[..vcount], fc_scissor));
                }
            }
            return;
        }
        // Any slow-path draw may push a new `PendingDraw` (or split passes), so the
        // previous `fast_draw` cache no longer corresponds to `self.pending.last()`.
        self.fast_draw = None;
        let context = ((attributes >> 9) & 1) as u8;
        let r = |base: u8| regs[usize::from(base + context)];
        let (frame, zbuf, test, alpha) = (r(reg::FRAME_1), r(reg::ZBUF_1), r(reg::TEST_1), r(reg::ALPHA_1));
        let fbp = frame as u32 & 0x1FF;
        let fbw = ((frame >> 16) as u32 & 0x3F).max(1);
        let fpsm = (frame >> 24) as u32 & 0x3F;
        let fbmsk = (frame >> 32) as u32;

        let offset = r(reg::XYOFFSET_1);
        let (ox, oy) = (offset as i32 & 0xFFFF, (offset >> 32) as i32 & 0xFFFF);
        let scissor_reg = r(reg::SCISSOR_1);
        let field = |val: u64, shift: u32| (val >> shift) as i32 & 0x7FF;
        let scissor = [field(scissor_reg, 0), field(scissor_reg, 16), field(scissor_reg, 32), field(scissor_reg, 48)];
        if scissor[0] > scissor[1] || scissor[2] > scissor[3] {
            return;
        }

        let rt_key = RtKey { fbp, fbw, psm: fpsm };
        let need_h = (scissor[3] as u32 + 1).max(1);
        let rt_fast = self.last_rt.is_some_and(|(k, h, gc)| k == rt_key && need_h <= h && gc == self.gen_clock);
        if !rt_fast {
            self.ensure_rt(mem, rt_key, need_h);
            let h = self.rts[&rt_key].height;
            self.last_rt = Some((rt_key, h, self.gen_clock));
        }
        // Flush any deferred/coalesced CPU->GPU uploads targeting this RT before drawing into it.
        if self.rts.get(&rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
            self.flush_rt_blits(mem, rt_key);
        }
        let (rt_w, rt_h) = {
            let rt = &self.rts[&rt_key];
            (rt.width, rt.height)
        };

        // Physical scissor rectangle, clamped to render target dimensions (early exit before texture decode).
        let (phys_w, phys_h) = (rt_w * self.scale, rt_h * self.scale);
        let sx0 = (scissor[0].max(0) as u32 * self.scale).min(phys_w);
        let sy0 = (scissor[2].max(0) as u32 * self.scale).min(phys_h);
        let sx1 = ((scissor[1] + 1).max(0) as u32 * self.scale).min(phys_w);
        let sy1 = ((scissor[3] + 1).max(0) as u32 * self.scale).min(phys_h);
        if sx0 >= sx1 || sy0 >= sy1 {
            return;
        }
        let scissor_rect = [sx0, sy0, sx1 - sx0, sy1 - sy0];

        let ztest = if test & (1 << 16) != 0 { ((test >> 17) as u8) & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let zpsm = 0x30 | ((zbuf >> 24) as u32 & 0xF);
        let zbits = psm::bits(zpsm);
        let max_z = match zbits {
            32 => u32::MAX as f32,
            24 => 0xFF_FFFFu32 as f32,
            _ => 0xFFFFu32 as f32,
        };
        let dk = DepthKey { zbp: zbuf as u32 & 0x1FF, fbw };
        let depth_key = if ztest != 1 || zwrite {
            self.ensure_depth(dk, rt_w, rt_h);
            Some(dk)
        } else if let Some(prev_dk) = self.pending.last().filter(|d| d.rt == rt_key).and_then(|d| d.depth)
            && self.depths.get(&prev_dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h)
        {
            // Keep the active depth attachment bound with Always/no-write so we do not split
            // the render pass and force an extra MSAA resolve + reload.
            Some(prev_dk)
        } else if self.depths.get(&dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h) {
            Some(dk)
        } else {
            None
        };

        let textured = attributes & (1 << 4) != 0;
        let uv_mode = attributes & (1 << 8) != 0;
        let gouraud = attributes & (1 << 3) != 0;
        let fog_en = attributes & (1 << 5) != 0;
        let blend_en = attributes & (1 << 6) != 0;
        let fba = r(reg::FBA_1) & 1 != 0;
        let pabe = regs[usize::from(reg::PABE)] & 1 != 0;
        let colclamp = regs[usize::from(reg::COLCLAMP)] & 1 != 0;
        let date_test = (test & (1 << 14) != 0).then_some(test & (1 << 15) != 0);

        let (tex0, tw, th, tw_f, th_f) = if textured {
            let tex0 = r(reg::TEX0_1);
            let (tw_log, th_log) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
            let (tw, th) = (1i32 << tw_log.min(10), 1i32 << th_log.min(10));
            (tex0, tw, th, tw as f32, th as f32)
        } else {
            (0, 1, 1, 1.0, 1.0)
        };

        let fallback_prov = if ztest != 1 && kind != 6 { 1.0 } else { 0.0 };
        let vert_prov = if self.provenance != 0 { self.provenance as f32 } else { fallback_prov };

        // Build triangle-list vertices early so zero-area / degenerate primitives never decode textures.
        let mut prim_verts = [GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }; 6];
        let vcount = build_vertices(
            &mut prim_verts,
            kind,
            &v,
            (ox, oy),
            textured,
            uv_mode,
            gouraud,
            tw_f,
            th_f,
            max_z,
            vert_prov,
        );
        if vcount == 0 {
            return;
        }

        let mut flags_bits = 0u32;
        if textured && !uv_mode {
            flags_bits |= FLAG_STQ;
        }
        if fog_en {
            flags_bits |= FLAG_FOG;
        }
        if fba {
            flags_bits |= FLAG_FBA;
        }
        if colclamp {
            flags_bits |= FLAG_COLCLAMP;
        }
        let date_rt = if let Some(datm) = date_test {
            flags_bits |= FLAG_DATE;
            if datm {
                flags_bits |= FLAG_DATM;
            }
            let draw_rect = prim_screen_rect(&prim_verts[..vcount], scissor);
            self.acquire_feedback_snapshot(rt_key, draw_rect);
            Some(rt_key)
        } else {
            None
        };

        // Flush before binding textures if the upcoming primitive (up to 4 passes for PABE+AFAIL)
        // would overflow the vertex buffer, so `in_flight_flush` is stamped for the actual batch.
        if self.vertices.len() + vcount * 4 > MAX_BATCH_VERTICES {
            self.flush();
        }

        let mut q_dependent = false;
        let mut is_feedback = false;
        let mut check_sprite_min = false;
        let mut hw_sample_active = false;
        let mut bound_tex_key: Option<TexCacheKey> = None;
        let (tex_source, tex_w_f, tex_h_f, wrap_u, wrap_v, tex_dim, tex_off, tex_scale) = if textured {
            let (tex1, clamp, texa) = (r(reg::TEX1_1), r(reg::CLAMP_1), regs[usize::from(reg::TEXA)]);
            let mag = tex1 & (1 << 5) != 0;
            let min_f = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
            let bilinear = if mag == min_f {
                mag
            } else {
                q_dependent = tex1 & 1 == 0;
                let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
                let lod =
                    if tex1 & 1 != 0 { k } else { (1.0 / q_last.abs()).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k };
                if lod > 0.0 { min_f } else { mag }
            };
            flags_bits |= FLAG_TEXTURED;
            if bilinear {
                flags_bits |= FLAG_BILINEAR;
            }
            if tex0 & (1 << 34) != 0 {
                flags_bits |= FLAG_TCC;
            }
            let tfx = ((tex0 >> 35) as u32) & 3;
            flags_bits |= tfx << FLAG_TFX_SHIFT;

            let wrap_axis = |mode: u64, min: u64, max: u64, size: i32| -> [i32; 4] {
                [mode as i32 & 3, size, min as i32 & 0x3FF, max as i32 & 0x3FF]
            };
            let mut wu = wrap_axis(clamp, clamp >> 4, clamp >> 14, tw);
            let mut wv = wrap_axis(clamp >> 2, clamp >> 24, clamp >> 34, th);

            let tbp = tex0 as u32 & 0x3FFF;
            let tbw = ((tex0 >> 14) as u32 & 0x3F).max(1);
            let tpsm = (tex0 >> 20) as u32 & 0x3F;
            let decode_w = match wu[0] {
                2 => (wu[3] + 1).max(tw),
                3 => ((wu[2] | wu[3]) + 1).max(tw),
                _ => tw,
            }
            .min(1024) as u32;
            let decode_h = match wv[0] {
                2 => (wv[3] + 1).max(th),
                3 => ((wv[2] | wv[3]) + 1).max(th),
                _ => th,
            }
            .min(1024) as u32;
            let tex_pages = memory::pages(tpsm, tbp, tbw, decode_w, decode_h);

            // Check if the texture samples a dirty GPU render target (full RT or page-aligned sub-region).
            let matching_rt = if tbp.is_multiple_of(32) {
                let t_page = tbp / 32;
                let (page_w, page_h) = if psm::bits(tpsm) == 16 { (64u32, 64u32) } else { (64u32, 32u32) };
                self.rts.iter().find_map(|(&rk, rt)| {
                    if !rt.gpu_dirty || rk.psm != tpsm || t_page < rk.fbp || t_page >= rk.fbp + rt.pages.1 {
                        return None;
                    }
                    let rel = t_page - rk.fbp;
                    let x_off = (rel % rk.fbw) * page_w;
                    let y_off = (rel / rk.fbw) * page_h;
                    let same_stride = rk.fbw == tbw && x_off == 0 && y_off + decode_h <= rt.height;
                    let single_page = decode_w <= page_w
                        && decode_h <= page_h
                        && x_off + decode_w <= rt.width
                        && y_off + decode_h <= rt.height;
                    (same_stride || single_page).then_some((rk, x_off, y_off))
                })
            } else {
                None
            };

            if let Some((src_rt_key, x_off, y_off)) = matching_rt {
                if self.rts.get(&src_rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
                    self.flush_rt_blits(mem, src_rt_key);
                }
                let s = self.scale;
                let si = s as i32;
                if src_rt_key == rt_key {
                    is_feedback = true;
                    let sample_rect = feedback_sample_rect(
                        &prim_verts[..vcount],
                        x_off as f32,
                        y_off as f32,
                        tw_f,
                        th_f,
                        decode_w as f32,
                        decode_h as f32,
                        wu,
                        wv,
                        bilinear,
                    );
                    let (_id, _bg, rt_phys_w, rt_phys_h) = self.acquire_feedback_snapshot(src_rt_key, sample_rect);
                    wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                    wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                    (
                        TexSource::Feedback(src_rt_key),
                        tw_f,
                        th_f,
                        wu,
                        wv,
                        [rt_phys_w as i32, rt_phys_h as i32, 0, 0],
                        [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                        s as f32,
                    )
                } else {
                    // Only flush pending draws if they write to the RT being sampled.
                    if self.pending.iter().any(|d| d.rt == src_rt_key) {
                        self.flush();
                    }
                    wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                    wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                    let src_rt = &self.rts[&src_rt_key];
                    let (rt_phys_w, rt_phys_h) = ((src_rt.width * s) as i32, (src_rt.height * s) as i32);
                    (
                        TexSource::Rt(src_rt_key),
                        tw_f,
                        th_f,
                        wu,
                        wv,
                        [rt_phys_w, rt_phys_h, 0, 0],
                        [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                        s as f32,
                    )
                }
            } else {
                // If another dirty RT overlaps these pages in a different format, sync it to mem first.
                if self.rts.values().any(|rt| rt.gpu_dirty && pages_overlap(rt.pages, tex_pages)) {
                    self.sync_to_mem(mem, tex_pages);
                }
                let is_indexed = tpsm & 7 >= 3;
                let is_8bit = tpsm & 7 == 3;
                let cpsm = if is_indexed { (tex0 >> 51) as u32 & 0xF } else { 0 };
                let csa_blocks = if is_indexed { (tex0 >> 56) as u32 & 0x1F } else { 0 };
                let clut_hash = if is_indexed { clut.content_hash(cpsm, csa_blocks, is_8bit) } else { 0 };
                let texa_key = if is_indexed && cpsm == psm::CT32 || tpsm == psm::CT32 { 0 } else { texa };
                let cache_key =
                    TexCacheKey { tbp, tbw, psm: tpsm, decode_w, decode_h, clut_hash, cpsm, texa: texa_key };

                // REGION_CLAMP/REGION_REPEAT have no sampler equivalent; they stay exact.
                // Non-minified 2D sprites (menus, glyphs, HUD) only ever touch mip 0, so
                // skip mipmap allocation/generation and keep exact PS2 sampling for them.
                let sprite_ok = kind != 6 || sprite_is_minified(&v, uv_mode, tw_f, th_f, self.scale);
                let can_hw_filter = bilinear && wu[0] < 2 && wv[0] < 2;
                let eligible_hw = self.anisotropy > 1 && can_hw_filter;
                let hd_auto_mips = can_hw_filter && sprite_ok;
                check_sprite_min = eligible_hw || hd_auto_mips;
                let want_hw_sample = eligible_hw && sprite_ok;

                let (tex_id, tex_bg, hd, has_mips) =
                    self.bind_texture(mem, clut, cache_key, csa_blocks, tex_pages, want_hw_sample, hd_auto_mips);
                bound_tex_key = Some(cache_key);
                let use_hw_sample = want_hw_sample || (hd_auto_mips && (hd[0] > 1 || hd[1] > 1) && has_mips);
                hw_sample_active = use_hw_sample;
                if use_hw_sample {
                    flags_bits |= FLAG_HW_SAMPLE;
                }
                (
                    TexSource::Bound(tex_id, tex_bg),
                    tw_f,
                    th_f,
                    wu,
                    wv,
                    [decode_w as i32 * hd[0], decode_h as i32 * hd[1], hd[0], hd[1]],
                    [0, 0, 0, 0],
                    1.0,
                )
            }
        } else {
            (TexSource::Dummy, 1.0, 1.0, [0; 4], [0; 4], [1, 1, 0, 0], [0, 0, 0, 0], 1.0)
        };

        let (blend_kind, premul_mode, fix_val) = if blend_en {
            let a = (alpha as u32) & 3;
            let b = ((alpha >> 2) as u32) & 3;
            let c = ((alpha >> 4) as u32) & 3;
            let d = ((alpha >> 6) as u32) & 3;
            let fix = ((alpha >> 32) as u32) & 0xFF;
            let (bk, pm) = classify_blend(a, b, c, d);
            (bk, pm, fix)
        } else {
            (BlendKind::Replace, PREMUL_NONE, 0)
        };
        flags_bits |= premul_mode << FLAG_PREMUL_SHIFT;

        let alpha_test = (test & 1 != 0).then_some((
            ((test >> 1) as u32) & 7,
            ((test >> 4) as u32) & 0xFF,
            ((test >> 12) as u32) & 3,
        ));
        let (alpha_always_pass, alpha_always_fail) = match alpha_test {
            None => (true, false),
            Some((1, _, _)) => (true, false),
            Some((0, _, _)) => (false, true),
            Some((2, 0, _)) | Some((6, 255, _)) => (false, true),
            Some((3, 255, _)) | Some((5, 0, _)) => (true, false),
            _ => (false, false),
        };
        let (atst, aref, afail) = if alpha_always_pass { (1, 0, 0) } else { alpha_test.unwrap_or((1, 0, 0)) };
        if !alpha_always_pass && !alpha_always_fail {
            flags_bits |= FLAG_ALPHA_TEST;
            flags_bits |= atst << FLAG_ATST_SHIFT;
        }

        let fog_rgb = regs[usize::from(reg::FOGCOL)] as u32 & 0xFF_FFFF;
        let color_mask = color_mask_from_fbmsk(fbmsk, fpsm);

        let params = DrawParams {
            viewport: [rt_w as f32, rt_h as f32, max_z, tex_scale],
            flags: [flags_bits, aref, fix_val, fog_rgb],
            wrap_u,
            wrap_v,
            tex_dim: [tex_dim[0], tex_dim[1], self.scale as i32, i32::from(self.msaa > 1)],
            tex_off: [tex_off[0], tex_off[1], ox, oy],
            tex_hd: [tex_dim[2].max(1), tex_dim[3].max(1), 0, 0],
        };
        let blend_const = if premul_mode == PREMUL_ALPHA_SCALE {
            128.0_f32 / 255.0
        } else {
            (fix_val as f32 / 128.0).clamp(0.0, 1.0)
        };

        // Emit one pass (splitting for PABE or FBA+PREMUL_ALPHA_SCALE when needed).
        let emit_raw =
            |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
                if this.vertices.len() + verts.len() > MAX_BATCH_VERTICES {
                    this.flush();
                    if let Some(tk) = bound_tex_key
                        && let Some(entry) = this.tex_cache.get_mut(&tk)
                    {
                        entry.in_flight_flush = this.flush_serial;
                    }
                }
                // Merge with the last pending draw if all state matches.
                let can_merge = this.last_draw_params.as_ref() == Some(&p_params)
                    && this.pending.last().is_some_and(|last| {
                        last.rt == rt_key
                            && last.depth == depth_key
                            && last.pipeline == p_key
                            && last.scissor == scissor_rect
                            && last.blend_const.to_bits() == blend_const.to_bits()
                            && last.date_rt == date_rt
                            && tex_source_eq(&last.tex, &tex)
                    });
                let v_start = this.vertices.len() as u32;
                this.vertices.extend_from_slice(verts);
                let v_end = this.vertices.len() as u32;
                if can_merge {
                    this.pending.last_mut().unwrap().vertex_end = v_end;
                } else {
                    let u_off = this.uniforms.len() as u32;
                    this.uniforms.resize(this.uniforms.len() + UNIFORM_STRIDE, 0);
                    this.uniforms[u_off as usize..u_off as usize + std::mem::size_of::<DrawParams>()]
                        .copy_from_slice(bytemuck::bytes_of(&p_params));
                    this.last_draw_params = Some(p_params);
                    this.pending.push(PendingDraw {
                        rt: rt_key,
                        depth: depth_key,
                        pipeline: p_key,
                        scissor: scissor_rect,
                        blend_const,
                        tex,
                        date_rt,
                        uniform_offset: u_off,
                        vertex_start: v_start,
                        vertex_end: v_end,
                        sampler_idx: sampler_index(&p_params) as u8,
                    });
                }
            };

        let alpha_bit = wgpu::ColorWrites::ALPHA.bits();
        let emit_with_fba =
            |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
                let pm = (p_params.flags[0] >> FLAG_PREMUL_SHIFT) & 7;
                if fba && pm == PREMUL_ALPHA_SCALE && (p_key.color_mask & alpha_bit) != 0 {
                    emit_raw(
                        this,
                        PipelineKey { color_mask: p_key.color_mask & !alpha_bit, ..p_key },
                        p_params,
                        tex.clone(),
                        verts,
                    );
                    let mut a_params = p_params;
                    a_params.flags[0] &= !(7 << FLAG_PREMUL_SHIFT);
                    let a_ztest = if p_key.ztest == 3 && p_key.zwrite { 2 } else { p_key.ztest };
                    emit_raw(
                        this,
                        PipelineKey {
                            ztest: a_ztest,
                            zwrite: false,
                            blend: BlendKind::Replace,
                            color_mask: alpha_bit,
                            ..p_key
                        },
                        a_params,
                        tex,
                        verts,
                    );
                } else {
                    emit_raw(this, p_key, p_params, tex, verts);
                }
            };

        let emit = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
            if pabe && blend_en && p_key.blend != BlendKind::Replace {
                let mut unblended_params = p_params;
                unblended_params.flags[0] = (unblended_params.flags[0] & !(7 << FLAG_PREMUL_SHIFT)) | FLAG_PABE_PASS;
                emit_raw(
                    this,
                    PipelineKey { blend: BlendKind::Replace, ..p_key },
                    unblended_params,
                    tex.clone(),
                    verts,
                );
                let mut blended_params = p_params;
                blended_params.flags[0] |= FLAG_PABE_BLEND;
                emit_with_fba(this, p_key, blended_params, tex, verts);
            } else {
                emit_with_fba(this, p_key, p_params, tex, verts);
            }
        };

        let writes_color = match (alpha_always_fail, afail) {
            (true, 0 | 2) => false,
            _ => color_mask != 0,
        };
        let p1 =
            PipelineKey { ztest, zwrite, has_depth: depth_key.is_some(), blend: blend_kind, color_mask, vu1: false };
        if alpha_always_fail {
            let verts = &prim_verts[..vcount];
            match afail {
                0 => {}
                1 => emit(self, PipelineKey { zwrite: false, ..p1 }, params, tex_source, verts),
                2 if zwrite => emit(self, PipelineKey { color_mask: 0, ..p1 }, params, tex_source, verts),
                2 => {}
                _ => emit(
                    self,
                    PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                    params,
                    tex_source,
                    verts,
                ),
            }
        } else if !alpha_always_pass && afail != 0 {
            let verts = &prim_verts[..vcount];
            match afail {
                1 if zwrite => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    let p2 = PipelineKey { zwrite: false, ..p1 };
                    emit(self, p2, p2_params, tex_source, verts);
                }
                1 => {
                    let mut no_atst = params;
                    no_atst.flags[0] &= !FLAG_ALPHA_TEST;
                    emit(self, p1, no_atst, tex_source, verts);
                }
                2 => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    if zwrite {
                        let mut p2_params = params;
                        p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                        let p2 = PipelineKey { color_mask: 0, ..p1 };
                        emit(self, p2, p2_params, tex_source, verts);
                    }
                }
                _ => {
                    emit(self, p1, params, tex_source.clone(), verts);
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    let p2 =
                        PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 };
                    emit(self, p2, p2_params, tex_source, verts);
                }
            }
        } else {
            let can_cache = !is_feedback
                && date_rt.is_none()
                && !(pabe && blend_en && blend_kind != BlendKind::Replace)
                && !(fba && premul_mode == PREMUL_ALPHA_SCALE && (color_mask & alpha_bit) != 0);
            emit(self, p1, params, tex_source, &prim_verts[..vcount]);
            if can_cache {
                self.fast_draw = Some(FastDrawCache {
                    attributes,
                    offset: (ox, oy),
                    textured,
                    uv_mode,
                    gouraud,
                    tex_w_f,
                    tex_h_f,
                    max_z,
                    q_dependent,
                    check_sprite_min,
                    hw_sample_active,
                    rt_key,
                    scissor,
                    writes_color,
                    fallback_prov,
                });
            }
        }

        if let Some(rt) = self.rts.get_mut(&rt_key) {
            rt.gpu_dirty = true;
        }
        if writes_color && self.has_valid_feedback_snap {
            let draw_rect = prim_screen_rect(&prim_verts[..vcount], scissor);
            self.mark_feedback_dirty(rt_key, draw_rect);
        }
    }

    /// Queues a raw VU1 geometry batch (`CODE_000`/`CODE_200`/`CODE_400`) for native
    /// GPU vertex transformation, lighting, fog, and culling in `vs_vu1`.
    /// Returns `false` if this batch requires CPU fallback (e.g. self-sampling RT feedback).
    pub fn draw_vu1_batch(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        regs: &[u64],
        prim: u64,
        desc: Vu1BatchDesc<'_>,
    ) -> bool {
        let kind = prim & 7;
        let num_tris = match kind {
            3 => desc.n_verts / 3,
            4 | 5 => desc.n_verts.saturating_sub(2),
            _ => return false,
        };
        if num_tris == 0 {
            return true;
        }
        let attributes = prim & !7;
        let uv_mode = attributes & (1 << 8) != 0;
        if uv_mode {
            return false;
        }
        let ctxt = ((attributes >> 9) & 1) as usize;
        let r = |base: u8| regs[usize::from(base) + ctxt];

        let frame = r(reg::FRAME_1);
        let zbuf = r(reg::ZBUF_1);
        let test = r(reg::TEST_1);
        if test & (1 << 14) != 0 {
            // Destination alpha test (DATE) needs screen-space dirty-rect tracking: fall back to CPU VU1.
            return false;
        }
        let alpha = r(reg::ALPHA_1);
        let xyoffset = r(reg::XYOFFSET_1);
        let scissor_reg = r(reg::SCISSOR_1);

        let fbp = frame as u32 & 0x1FF;
        let fbw = ((frame >> 16) as u32 & 0x3F).max(1);
        let fpsm = (frame >> 24) as u32 & 0x3F;
        let fbmsk = (frame >> 32) as u32;
        if psm::bits(fpsm) == 0 {
            return false;
        }
        let scissor = [
            scissor_reg as i32 & 0x7FF,
            (scissor_reg >> 16) as i32 & 0x7FF,
            (scissor_reg >> 32) as i32 & 0x7FF,
            (scissor_reg >> 48) as i32 & 0x7FF,
        ];
        if scissor[0] > scissor[1] || scissor[2] > scissor[3] {
            return true;
        }
        let ox = xyoffset as i32 & 0xFFFF;
        let oy = (xyoffset >> 32) as i32 & 0xFFFF;

        let rt_key = RtKey { fbp, fbw, psm: fpsm };
        let need_h = (scissor[3].max(0) as u32 + 1).max(1);
        let rt_fast = self.last_rt.is_some_and(|(k, h, gc)| k == rt_key && need_h <= h && gc == self.gen_clock);
        if !rt_fast {
            self.ensure_rt(mem, rt_key, need_h);
            let h = self.rts[&rt_key].height;
            self.last_rt = Some((rt_key, h, self.gen_clock));
        }
        if self.rts.get(&rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
            self.flush_rt_blits(mem, rt_key);
        }
        let (rt_w, rt_h) = {
            let rt = &self.rts[&rt_key];
            (rt.width, rt.height)
        };

        let (phys_w, phys_h) = (rt_w * self.scale, rt_h * self.scale);
        let sx0 = (scissor[0].max(0) as u32 * self.scale).min(phys_w);
        let sy0 = (scissor[2].max(0) as u32 * self.scale).min(phys_h);
        let sx1 = ((scissor[1] + 1).max(0) as u32 * self.scale).min(phys_w);
        let sy1 = ((scissor[3] + 1).max(0) as u32 * self.scale).min(phys_h);
        if sx0 >= sx1 || sy0 >= sy1 {
            return true;
        }
        let scissor_rect = [sx0, sy0, sx1 - sx0, sy1 - sy0];

        let ztest = if test & (1 << 16) != 0 { ((test >> 17) as u8) & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let zpsm = 0x30 | ((zbuf >> 24) as u32 & 0xF);
        let zbits = psm::bits(zpsm);
        let max_z = match zbits {
            32 => u32::MAX as f32,
            24 => 0xFF_FFFFu32 as f32,
            _ => 0xFFFFu32 as f32,
        };
        let dk = DepthKey { zbp: zbuf as u32 & 0x1FF, fbw };
        let depth_key = if ztest != 1 || zwrite {
            self.ensure_depth(dk, rt_w, rt_h);
            Some(dk)
        } else if let Some(prev_dk) = self.pending.last().filter(|d| d.rt == rt_key).and_then(|d| d.depth)
            && self.depths.get(&prev_dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h)
        {
            Some(prev_dk)
        } else if self.depths.get(&dk).is_some_and(|d| d.width >= rt_w && d.height >= rt_h) {
            Some(dk)
        } else {
            None
        };

        let textured = attributes & (1 << 4) != 0;
        let gouraud = attributes & (1 << 3) != 0;
        let fog_en = attributes & (1 << 5) != 0;
        let blend_en = attributes & (1 << 6) != 0;
        let fba = r(reg::FBA_1) & 1 != 0;
        let pabe = regs[usize::from(reg::PABE)] & 1 != 0;
        let colclamp = regs[usize::from(reg::COLCLAMP)] & 1 != 0;

        // Flush before binding textures if the VU1 batch buffers would overflow, so
        // `in_flight_flush` is stamped for the batch that actually contains this draw.
        if self.vu1_batches.len() >= MAX_VU1_BATCHES
            || self.vu1_raw_verts.len() + desc.raw_verts.len() > MAX_VU1_RAW_VERTS
        {
            self.flush();
        }

        let (tex0, tw, th, tw_f, th_f) = if textured {
            let tex0 = r(reg::TEX0_1);
            let (tw_log, th_log) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
            let (tw, th) = (1i32 << tw_log.min(10), 1i32 << th_log.min(10));
            (tex0, tw, th, tw as f32, th as f32)
        } else {
            (0, 1, 1, 1.0, 1.0)
        };

        let mut flags_bits = 0u32;
        if textured {
            flags_bits |= FLAG_STQ;
        }
        if fog_en {
            flags_bits |= FLAG_FOG;
        }
        if fba {
            flags_bits |= FLAG_FBA;
        }
        if colclamp {
            flags_bits |= FLAG_COLCLAMP;
        }

        let (tex_source, wrap_u, wrap_v, tex_dim, tex_off, tex_scale) = if textured {
            let (tex1, clamp, texa) = (r(reg::TEX1_1), r(reg::CLAMP_1), regs[usize::from(reg::TEXA)]);
            let mag = tex1 & (1 << 5) != 0;
            let min_f = matches!((tex1 >> 6) & 7, 1 | 3 | 5);
            let bilinear = if mag == min_f {
                mag
            } else {
                let k = f32::from(((tex1 >> 32) as i16) << 4 >> 4) / 16.0;
                let lod = if tex1 & 1 != 0 {
                    k
                } else {
                    (1.0 / desc.q_last.abs().max(1e-20)).log2() * (1 << ((tex1 >> 19) & 3)) as f32 + k
                };
                if lod > 0.0 { min_f } else { mag }
            };
            flags_bits |= FLAG_TEXTURED;
            if bilinear {
                flags_bits |= FLAG_BILINEAR;
            }
            if tex0 & (1 << 34) != 0 {
                flags_bits |= FLAG_TCC;
            }
            let tfx = ((tex0 >> 35) as u32) & 3;
            flags_bits |= tfx << FLAG_TFX_SHIFT;

            let wrap_axis = |mode: u64, min: u64, max: u64, size: i32| -> [i32; 4] {
                [mode as i32 & 3, size, min as i32 & 0x3FF, max as i32 & 0x3FF]
            };
            let mut wu = wrap_axis(clamp, clamp >> 4, clamp >> 14, tw);
            let mut wv = wrap_axis(clamp >> 2, clamp >> 24, clamp >> 34, th);

            let tbp = tex0 as u32 & 0x3FFF;
            let tbw = ((tex0 >> 14) as u32 & 0x3F).max(1);
            let tpsm = (tex0 >> 20) as u32 & 0x3F;
            let decode_w = match wu[0] {
                2 => (wu[3] + 1).max(tw),
                3 => ((wu[2] | wu[3]) + 1).max(tw),
                _ => tw,
            }
            .min(1024) as u32;
            let decode_h = match wv[0] {
                2 => (wv[3] + 1).max(th),
                3 => ((wv[2] | wv[3]) + 1).max(th),
                _ => th,
            }
            .min(1024) as u32;
            let tex_pages = memory::pages(tpsm, tbp, tbw, decode_w, decode_h);

            let matching_rt = if tbp.is_multiple_of(32) {
                let t_page = tbp / 32;
                let (page_w, page_h) = if psm::bits(tpsm) == 16 { (64u32, 64u32) } else { (64u32, 32u32) };
                self.rts.iter().find_map(|(&rk, rt)| {
                    if !rt.gpu_dirty || rk.psm != tpsm || t_page < rk.fbp || t_page >= rk.fbp + rt.pages.1 {
                        return None;
                    }
                    let rel = t_page - rk.fbp;
                    let x_off = (rel % rk.fbw) * page_w;
                    let y_off = (rel / rk.fbw) * page_h;
                    let same_stride = rk.fbw == tbw && x_off == 0 && y_off + decode_h <= rt.height;
                    let single_page = decode_w <= page_w
                        && decode_h <= page_h
                        && x_off + decode_w <= rt.width
                        && y_off + decode_h <= rt.height;
                    (same_stride || single_page).then_some((rk, x_off, y_off))
                })
            } else {
                None
            };

            if let Some((src_rt_key, x_off, y_off)) = matching_rt {
                if src_rt_key == rt_key {
                    // Self-sampling feedback requires screen-space dirty-rect tracking: fall back to CPU VU1.
                    return false;
                }
                if self.rts.get(&src_rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
                    self.flush_rt_blits(mem, src_rt_key);
                }
                if self.pending.iter().any(|d| d.rt == src_rt_key) {
                    self.flush();
                }
                let s = self.scale;
                let si = s as i32;
                wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                let src_rt = &self.rts[&src_rt_key];
                let (rt_phys_w, rt_phys_h) = ((src_rt.width * s) as i32, (src_rt.height * s) as i32);
                (
                    TexSource::Rt(src_rt_key),
                    wu,
                    wv,
                    [rt_phys_w, rt_phys_h, 0, 0],
                    [(x_off * s) as i32, (y_off * s) as i32, 0, 0],
                    s as f32,
                )
            } else {
                if self.rts.values().any(|rt| rt.gpu_dirty && pages_overlap(rt.pages, tex_pages)) {
                    self.sync_to_mem(mem, tex_pages);
                }
                let is_indexed = tpsm & 7 >= 3;
                let is_8bit = tpsm & 7 == 3;
                let cpsm = if is_indexed { (tex0 >> 51) as u32 & 0xF } else { 0 };
                let csa_blocks = if is_indexed { (tex0 >> 56) as u32 & 0x1F } else { 0 };
                let clut_hash = if is_indexed { clut.content_hash(cpsm, csa_blocks, is_8bit) } else { 0 };
                let texa_key = if is_indexed && cpsm == psm::CT32 || tpsm == psm::CT32 { 0 } else { texa };
                let cache_key =
                    TexCacheKey { tbp, tbw, psm: tpsm, decode_w, decode_h, clut_hash, cpsm, texa: texa_key };

                let can_hw_filter = bilinear && wu[0] < 2 && wv[0] < 2;
                let want_hw_sample = self.anisotropy > 1 && can_hw_filter;
                let (tex_id, tex_bg, hd, has_mips) =
                    self.bind_texture(mem, clut, cache_key, csa_blocks, tex_pages, want_hw_sample, can_hw_filter);
                if want_hw_sample || (can_hw_filter && (hd[0] > 1 || hd[1] > 1) && has_mips) {
                    flags_bits |= FLAG_HW_SAMPLE;
                }
                let dim = [decode_w as i32 * hd[0], decode_h as i32 * hd[1], hd[0], hd[1]];
                (TexSource::Bound(tex_id, tex_bg), wu, wv, dim, [0, 0, 0, 0], 1.0)
            }
        } else {
            (TexSource::Dummy, [0; 4], [0; 4], [1, 1, 0, 0], [0, 0, 0, 0], 1.0)
        };

        let (blend_kind, premul_mode, fix_val) = if blend_en {
            let a = (alpha as u32) & 3;
            let b = ((alpha >> 2) as u32) & 3;
            let c = ((alpha >> 4) as u32) & 3;
            let d = ((alpha >> 6) as u32) & 3;
            let fix = ((alpha >> 32) as u32) & 0xFF;
            let (bk, pm) = classify_blend(a, b, c, d);
            (bk, pm, fix)
        } else {
            (BlendKind::Replace, PREMUL_NONE, 0)
        };
        flags_bits |= premul_mode << FLAG_PREMUL_SHIFT;

        let alpha_test = (test & 1 != 0).then_some((
            ((test >> 1) as u32) & 7,
            ((test >> 4) as u32) & 0xFF,
            ((test >> 12) as u32) & 3,
        ));
        let (alpha_always_pass, alpha_always_fail) = match alpha_test {
            None => (true, false),
            Some((1, _, _)) => (true, false),
            Some((0, _, _)) => (false, true),
            Some((2, 0, _)) | Some((6, 255, _)) => (false, true),
            Some((3, 255, _)) | Some((5, 0, _)) => (true, false),
            _ => (false, false),
        };
        let (atst, aref, afail) = if alpha_always_pass { (1, 0, 0) } else { alpha_test.unwrap_or((1, 0, 0)) };
        if !alpha_always_pass && !alpha_always_fail {
            flags_bits |= FLAG_ALPHA_TEST;
            flags_bits |= atst << FLAG_ATST_SHIFT;
        }

        let fog_rgb = regs[usize::from(reg::FOGCOL)] as u32 & 0xFF_FFFF;
        let color_mask = color_mask_from_fbmsk(fbmsk, fpsm);
        let params = DrawParams {
            viewport: [rt_w as f32, rt_h as f32, max_z, tex_scale],
            flags: [flags_bits, aref, fix_val, fog_rgb],
            wrap_u,
            wrap_v,
            tex_dim: [tex_dim[0], tex_dim[1], self.scale as i32, i32::from(self.msaa > 1)],
            tex_off: [tex_off[0], tex_off[1], ox, oy],
            tex_hd: [tex_dim[2].max(1), tex_dim[3].max(1), 0, 0],
        };
        let blend_const = if premul_mode == PREMUL_ALPHA_SCALE {
            128.0_f32 / 255.0
        } else {
            (fix_val as f32 / 128.0).clamp(0.0, 1.0)
        };

        let raw_base = self.vu1_raw_verts.len() as u32;
        self.vu1_raw_verts.extend_from_slice(desc.raw_verts);
        let batch_idx = self.vu1_batches.len() as u32;
        let prov = if self.provenance != 0 {
            self.provenance
        } else if ztest != 1 {
            1
        } else {
            0
        };
        let meta_y = (desc.variant as u32)
            | ((kind as u32) << 2)
            | (u32::from(desc.fan_flag) << 5)
            | (u32::from(gouraud) << 6)
            | (u32::from(textured) << 7);
        self.vu1_batches.push(Vu1BatchUniform {
            c_mat: desc.c_mat,
            n_mat: desc.n_mat,
            light_col: desc.light_col,
            ambient: desc.ambient,
            point_pos: desc.point_pos,
            point_col: desc.point_col,
            fog_tex: [desc.fog_zw[0], desc.fog_zw[1], tw_f, th_f],
            meta: [raw_base, meta_y, prov, desc.n_verts],
        });

        let vert_count = num_tris * 3;
        let emit_vu1_raw = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            let u_off = this.uniforms.len() as u32;
            this.uniforms.resize(this.uniforms.len() + UNIFORM_STRIDE, 0);
            this.uniforms[u_off as usize..u_off as usize + std::mem::size_of::<DrawParams>()]
                .copy_from_slice(bytemuck::bytes_of(&p_params));
            this.last_draw_params = Some(p_params);
            this.pending.push(PendingDraw {
                rt: rt_key,
                depth: depth_key,
                pipeline: p_key,
                scissor: scissor_rect,
                blend_const,
                tex,
                date_rt: None,
                uniform_offset: u_off,
                vertex_start: batch_idx,
                vertex_end: vert_count,
                sampler_idx: sampler_index(&p_params) as u8,
            });
        };
        let alpha_bit = wgpu::ColorWrites::ALPHA.bits();
        let emit_vu1_fba = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            let pm = (p_params.flags[0] >> FLAG_PREMUL_SHIFT) & 7;
            if fba && pm == PREMUL_ALPHA_SCALE && (p_key.color_mask & alpha_bit) != 0 {
                emit_vu1_raw(
                    this,
                    PipelineKey { color_mask: p_key.color_mask & !alpha_bit, ..p_key },
                    p_params,
                    tex.clone(),
                );
                let mut a_params = p_params;
                a_params.flags[0] &= !(7 << FLAG_PREMUL_SHIFT);
                let a_ztest = if p_key.ztest == 3 && p_key.zwrite { 2 } else { p_key.ztest };
                emit_vu1_raw(
                    this,
                    PipelineKey {
                        ztest: a_ztest,
                        zwrite: false,
                        blend: BlendKind::Replace,
                        color_mask: alpha_bit,
                        ..p_key
                    },
                    a_params,
                    tex,
                );
            } else {
                emit_vu1_raw(this, p_key, p_params, tex);
            }
        };
        let emit_vu1 = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource| {
            if pabe && blend_en && p_key.blend != BlendKind::Replace {
                let mut unblended_params = p_params;
                unblended_params.flags[0] = (unblended_params.flags[0] & !(7 << FLAG_PREMUL_SHIFT)) | FLAG_PABE_PASS;
                emit_vu1_raw(this, PipelineKey { blend: BlendKind::Replace, ..p_key }, unblended_params, tex.clone());
                let mut blended_params = p_params;
                blended_params.flags[0] |= FLAG_PABE_BLEND;
                emit_vu1_fba(this, p_key, blended_params, tex);
            } else {
                emit_vu1_fba(this, p_key, p_params, tex);
            }
        };

        let writes_color = match (alpha_always_fail, afail) {
            (true, 0 | 2) => false,
            _ => color_mask != 0,
        };
        let p1 =
            PipelineKey { ztest, zwrite, has_depth: depth_key.is_some(), blend: blend_kind, color_mask, vu1: true };
        if alpha_always_fail {
            match afail {
                0 => {}
                1 => emit_vu1(self, PipelineKey { zwrite: false, ..p1 }, params, tex_source),
                2 if zwrite => emit_vu1(self, PipelineKey { color_mask: 0, ..p1 }, params, tex_source),
                2 => {}
                _ => emit_vu1(
                    self,
                    PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                    params,
                    tex_source,
                ),
            }
        } else if !alpha_always_pass && afail != 0 {
            match afail {
                1 if zwrite => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    emit_vu1(self, PipelineKey { zwrite: false, ..p1 }, p2_params, tex_source);
                }
                1 => {
                    let mut no_atst = params;
                    no_atst.flags[0] &= !FLAG_ALPHA_TEST;
                    emit_vu1(self, p1, no_atst, tex_source);
                }
                2 => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    if zwrite {
                        let mut p2_params = params;
                        p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                        emit_vu1(self, PipelineKey { color_mask: 0, ..p1 }, p2_params, tex_source);
                    }
                }
                _ => {
                    emit_vu1(self, p1, params, tex_source.clone());
                    let mut p2_params = params;
                    p2_params.flags[0] |= FLAG_ALPHA_INVERT;
                    emit_vu1(
                        self,
                        PipelineKey { zwrite: false, color_mask: color_mask & !wgpu::ColorWrites::ALPHA.bits(), ..p1 },
                        p2_params,
                        tex_source,
                    );
                }
            }
        } else {
            emit_vu1(self, p1, params, tex_source);
        }

        if let Some(rt) = self.rts.get_mut(&rt_key) {
            rt.gpu_dirty = true;
            if writes_color && let Some(snap) = &mut rt.feedback_snap {
                snap.valid = false;
                snap.dirty_rect = None;
            }
        }
        self.fast_draw = None;
        self.stats.verts += u64::from(vert_count);
        if kind == 4 {
            self.stats.strip_verts += u64::from(vert_count);
        }
        true
    }

    /// Submits all queued GPU draws to the command queue.
    pub fn flush(&mut self) {
        self.flush_inner(None);
    }

    fn flush_inner(&mut self, present_copy: Option<(RtKey, u32, u32, wgpu::Texture, u32, u32)>) {
        if self.pending.is_empty()
            && self.pending_mips.is_empty()
            && self.pending_copies.is_empty()
            && present_copy.is_none()
        {
            return;
        }
        let t_flush = gs_stats_enabled().then(Instant::now);
        if !self.pending.is_empty() {
            // Ensure vertex, uniform & GPU-VU1 storage buffers are large enough.
            if self.vertices.len() > self.vertex_cap {
                self.vertex_cap = self.vertices.len().next_power_of_two();
                self.vertex_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vertices"),
                    size: (self.vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
            }
            if self.uniforms.len() > self.uniform_cap {
                self.uniform_cap = self.uniforms.len().next_power_of_two();
                self.uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_uniforms"),
                    size: self.uniform_cap as u64,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                self.uniform_bg = make_uniform_bg(&self.device, &self.uniform_bgl, &self.uniform_buf);
            }
            let mut rebuild_reproj_bg = false;
            if self.vu1_batches.len() > self.vu1_batch_cap {
                self.vu1_batch_cap = self.vu1_batches.len().next_power_of_two();
                self.vu1_batch_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vu1_batches"),
                    size: (self.vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                rebuild_reproj_bg = true;
            }
            if self.vu1_raw_verts.len() > self.vu1_raw_cap {
                self.vu1_raw_cap = self.vu1_raw_verts.len().next_power_of_two();
                self.vu1_raw_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("gs_vu1_raw_verts"),
                    size: (self.vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                });
                rebuild_reproj_bg = true;
            }
            if rebuild_reproj_bg {
                self.reproj_bg = make_reproj_bg(
                    &self.device,
                    &self.reproj_bgl,
                    &self.reproj_params_buf,
                    &self.reproj_corr_buf,
                    &self.vu1_batch_buf,
                    &self.vu1_raw_buf,
                    &self.dummy_view,
                );
                self.date_reproj_bgs.clear();
            }

            if !self.vertices.is_empty() {
                self.queue.write_buffer(&self.vertex_buf, 0, bytemuck::cast_slice(&self.vertices));
            }
            if !self.uniforms.is_empty() {
                self.queue.write_buffer(&self.uniform_buf, 0, &self.uniforms);
            }
            if !self.vu1_batches.is_empty() {
                self.queue.write_buffer(&self.vu1_batch_buf, 0, bytemuck::cast_slice(&self.vu1_batches));
            }
            if !self.vu1_raw_verts.is_empty() {
                self.queue.write_buffer(&self.vu1_raw_buf, 0, bytemuck::cast_slice(&self.vu1_raw_verts));
            }

            // Pre-compile any missing pipelines and DATE bind groups before borrowing in passes.
            for i in 0..self.pending.len() {
                let pk = self.pending[i].pipeline;
                self.ensure_pipeline(pk);
                if let Some(drk) = self.pending[i].date_rt
                    && let Some(snap) = self.rts.get(&drk).and_then(|r| r.feedback_snap.as_ref())
                {
                    let snap_id = snap.id;
                    if !self.date_reproj_bgs.contains_key(&snap_id) {
                        let bg = make_reproj_bg(
                            &self.device,
                            &self.reproj_bgl,
                            &self.reproj_params_buf,
                            &self.reproj_corr_buf,
                            &self.vu1_batch_buf,
                            &self.vu1_raw_buf,
                            &snap.view,
                        );
                        self.date_reproj_bgs.insert(snap_id, bg);
                    }
                }
            }
        }

        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_draw_encoder") });

        // Capture feedback copy RTs before draining `pending_copies`; geometry buffers
        // are moved (zero-clone) into `RecordedBatch` after command submission below.
        let rec_this_batch =
            self.record_replay && self.rec_replayable && (!self.pending.is_empty() || !self.pending_copies.is_empty());
        let rec_copies: Vec<RtKey> =
            if rec_this_batch { self.pending_copies.iter().map(|c| c.src_rt).collect() } else { Vec::new() };

        // 1. Feedback RT sub-rectangle copies needed by draws in this batch.
        for copy in self.pending_copies.drain(..) {
            if let Some(rt) = self.rts.get(&copy.src_rt) {
                let mut src = rt.texture.as_image_copy();
                src.origin = wgpu::Origin3d { x: copy.src_x, y: copy.src_y, z: 0 };
                encoder.copy_texture_to_texture(
                    src,
                    copy.dst.as_image_copy(),
                    wgpu::Extent3d { width: copy.width, height: copy.height, depth_or_array_layers: 1 },
                );
                self.stats.feedback_copies += 1;
            }
        }

        // 2. Batched compute-shader mipmap generation in a single compute pass.
        if !self.pending_mips.is_empty() {
            let mut cpass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label: Some("gs_mip_compute_pass"),
                timestamp_writes: None,
            });
            cpass.set_pipeline(&self.mip_pipeline);
            for mip in self.pending_mips.drain(..) {
                for (bg, w, h) in &mip.dispatches {
                    cpass.set_bind_group(0, bg, &[]);
                    cpass.dispatch_workgroups(w.div_ceil(8), h.div_ceil(8), 1);
                    self.stats.mip_passes += 1;
                }
            }
        }

        // 3. Draw passes grouped by `(rt, depth)`.
        let mut i = 0;
        while i < self.pending.len() {
            let rt_key = self.pending[i].rt;
            let depth_key = self.pending[i].depth;
            let mut end = i + 1;
            while end < self.pending.len() && self.pending[end].rt == rt_key && self.pending[end].depth == depth_key {
                end += 1;
            }
            let rt = &self.rts[&rt_key];
            let depth_attach = depth_key.map(|dk| wgpu::RenderPassDepthStencilAttachment {
                view: &self.depths[&dk].view,
                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store }),
                stencil_ops: None,
            });
            let (vp_w, vp_h) = ((rt.width * self.scale) as f32, (rt.height * self.scale) as f32);
            self.stats.render_passes += 1;
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_pass"),
                    color_attachments: &[Some(rt.color_attachment())],
                    depth_stencil_attachment: depth_attach,
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, vp_w, vp_h, 0.0, 1.0);
                pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
                pass.set_bind_group(3, &self.reproj_bg, &[]);

                let mut cur_pipeline: Option<PipelineKey> = None;
                let mut cur_scissor: Option<[u32; 4]> = None;
                let mut cur_blend_const: Option<u32> = None;
                let mut cur_sampler: Option<usize> = None;
                let mut cur_tex_id: Option<u64> = None;
                let mut cur_reproj_id: u64 = 0;

                for draw in &self.pending[i..end] {
                    if cur_pipeline != Some(draw.pipeline) {
                        pass.set_pipeline(&self.pipelines[&draw.pipeline]);
                        cur_pipeline = Some(draw.pipeline);
                    }
                    if cur_scissor != Some(draw.scissor) {
                        pass.set_scissor_rect(draw.scissor[0], draw.scissor[1], draw.scissor[2], draw.scissor[3]);
                        cur_scissor = Some(draw.scissor);
                    }
                    let bc_bits = draw.blend_const.to_bits();
                    if cur_blend_const != Some(bc_bits) {
                        let c = f64::from(draw.blend_const);
                        pass.set_blend_constant(wgpu::Color { r: c, g: c, b: c, a: c });
                        cur_blend_const = Some(bc_bits);
                    }
                    let want_reproj_id = draw
                        .date_rt
                        .and_then(|rk| self.rts.get(&rk))
                        .and_then(|r| r.feedback_snap.as_ref())
                        .map_or(0, |s| s.id);
                    if cur_reproj_id != want_reproj_id {
                        if want_reproj_id == 0 {
                            pass.set_bind_group(3, &self.reproj_bg, &[]);
                        } else if let Some(bg) = self.date_reproj_bgs.get(&want_reproj_id) {
                            pass.set_bind_group(3, bg, &[]);
                        }
                        cur_reproj_id = want_reproj_id;
                    }
                    pass.set_bind_group(0, &self.uniform_bg, &[draw.uniform_offset]);
                    match &draw.tex {
                        TexSource::Dummy => {
                            if cur_tex_id != Some(0) {
                                pass.set_bind_group(1, &self.dummy_tex_bg, &[]);
                                cur_tex_id = Some(0);
                            }
                        }
                        TexSource::Bound(id, bg) => {
                            if cur_tex_id != Some(*id) {
                                pass.set_bind_group(1, bg, &[]);
                                cur_tex_id = Some(*id);
                            }
                        }
                        TexSource::Rt(rk) => {
                            pass.set_bind_group(1, &self.rts[rk].tex_bind_group, &[]);
                            cur_tex_id = None;
                        }
                        TexSource::Feedback(rk) => {
                            let snap = self.rts[rk].feedback_snap.as_ref().unwrap();
                            if cur_tex_id != Some(snap.id) {
                                pass.set_bind_group(1, &snap.bind_group, &[]);
                                cur_tex_id = Some(snap.id);
                            }
                        }
                    }
                    let si = usize::from(draw.sampler_idx);
                    if cur_sampler != Some(si) {
                        pass.set_bind_group(2, &self.sampler_bgs[si], &[]);
                        cur_sampler = Some(si);
                    }
                    if draw.pipeline.vu1 {
                        pass.draw(0..draw.vertex_end, draw.vertex_start..(draw.vertex_start + 1));
                    } else {
                        pass.draw(draw.vertex_start..draw.vertex_end, 0..1);
                    }
                }
            }
            i = end;
        }

        // 4. Optional display snapshot copy folded into the exact same submit.
        if let Some((rt_key, src_x, src_y, dst_tex, copy_w, copy_h)) = present_copy
            && let Some(rt) = self.rts.get(&rt_key)
        {
            let mut src = rt.texture.as_image_copy();
            src.origin = wgpu::Origin3d { x: src_x, y: src_y, z: 0 };
            encoder.copy_texture_to_texture(
                src,
                dst_tex.as_image_copy(),
                wgpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
            );
        }

        self.stats.flushes += 1;
        self.stats.draws += self.pending.len() as u32;
        self.stats.verts += self.vertices.len() as u64;

        self.queue.submit([encoder.finish()]);
        if let Some(t0) = t_flush {
            self.stats.flush_ns += t0.elapsed().as_nanos() as u64;
        }
        if rec_this_batch {
            self.rec_batches.push(RecordedBatch {
                copies: rec_copies,
                draws: std::mem::take(&mut self.pending),
                vertices: std::mem::take(&mut self.vertices),
                uniforms: std::mem::take(&mut self.uniforms),
                vu1_batches: std::mem::take(&mut self.vu1_batches),
                vu1_raw_verts: std::mem::take(&mut self.vu1_raw_verts),
            });
        } else {
            self.pending.clear();
            self.vertices.clear();
            self.uniforms.clear();
            self.vu1_batches.clear();
            self.vu1_raw_verts.clear();
        }
        self.last_draw_params = None;
        self.flush_serial += 1;
        self.fast_draw = None;
        self.last_tex = None;

        // Recycle retired textures once safe: when recording for cross-thread replay,
        // wait 2 frames so any in-flight `RecordedFrame` on the window thread finishes.
        if !self.record_replay {
            let retired = std::mem::take(&mut self.retired_textures);
            for (_, res) in retired {
                self.recycle_texture(res);
            }
        }
    }

    fn apply_loaded_hd_packs(&mut self) {
        let mut upgraded = false;
        for entry in self.tex_cache.values_mut() {
            if entry.hd_pending {
                entry.built_gen = 0;
                entry.validated_clock = 0;
                entry.hd_pending = false;
                upgraded = true;
            }
        }
        if upgraded {
            self.last_tex = None;
            self.fast_draw = None;
        }
    }

    #[cfg(test)]
    fn wait_texture_packs(&mut self) {
        if let Some(packs) = &mut self.packs
            && packs.wait_idle()
        {
            self.apply_loaded_hd_packs();
        }
    }

    /// Flushes queued GPU work and returns a frozen GPU copy of the displayed
    /// framebuffer region so the window thread never races with the next
    /// frame's clear/draw commands on the live render target.
    pub fn display(&mut self, mem: &LocalMemory, shown: Shown) -> DisplayTexture {
        self.frame_clock += 1;
        if let Some(packs) = &mut self.packs
            && packs.poll_loaded()
        {
            self.apply_loaded_hd_packs();
        }
        let fbp = (shown.bp / 32) & 0x1FF;
        let fbw = shown.bw.max(1);
        let rt_key = RtKey { fbp, fbw, psm: shown.format };
        let need_h = (shown.at.1 + shown.size.1).max(1);
        self.ensure_rt(mem, rt_key, need_h);
        if self.rts.get(&rt_key).is_some_and(|rt| !rt.pending_blits.is_empty()) {
            self.flush_rt_blits(mem, rt_key);
        }
        let rt = &self.rts[&rt_key];
        let src_x = shown.at.0.min(rt.width.saturating_sub(1));
        let src_y = shown.at.1.min(rt.height.saturating_sub(1));
        let copy_w = shown.size.0.min(rt.width.saturating_sub(src_x)).max(1) * self.scale;
        let copy_h = shown.size.1.min(rt.height.saturating_sub(src_y)).max(1) * self.scale;

        let idx = self.present_idx;
        self.present_idx = (self.present_idx + 1) % self.present_ring.len();
        let need_alloc = self.present_ring[idx].as_ref().is_none_or(|s| s.width != copy_w || s.height != copy_h);
        if need_alloc {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_present"),
                size: wgpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.present_ring[idx] = Some(PresentSlot {
                id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
                texture,
                view,
                width: copy_w,
                height: copy_h,
            });
        }
        let (slot_id, slot_tex, slot_view) = {
            let slot = self.present_ring[idx].as_ref().unwrap();
            (slot.id, slot.texture.clone(), slot.view.clone())
        };
        let sx = src_x * self.scale;
        let sy = src_y * self.scale;
        self.flush_inner(Some((rt_key, sx, sy, slot_tex.clone(), copy_w, copy_h)));
        if self.record_replay {
            let drew_shown = self.rec_batches.iter().any(|b| b.draws.iter().any(|d| d.rt == rt_key));
            if !self.rec_replayable {
                self.rec_batches.clear();
                self.last_recorded = None;
                self.rec_replayable = true;
            } else if drew_shown {
                let batches = std::mem::take(&mut self.rec_batches);
                let rts = self.rts.iter().map(|(&k, r)| (k, r.width, r.height)).collect();
                let depths = self.depths.iter().map(|(&k, d)| (k, d.width, d.height)).collect();
                self.last_recorded = Some(std::sync::Arc::new(RecordedFrame {
                    id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
                    batches,
                    shown_rt: rt_key,
                    src_x: sx,
                    src_y: sy,
                    copy_w,
                    copy_h,
                    scale: self.scale,
                    msaa: self.msaa,
                    anisotropy: self.anisotropy,
                    rts,
                    depths,
                }));
            }
            let fc = self.frame_clock;
            let mut keep = Vec::new();
            for (retire_frame, res) in std::mem::take(&mut self.retired_textures) {
                if fc >= retire_frame + 2 {
                    self.recycle_texture(res);
                } else {
                    keep.push((retire_frame, res));
                }
            }
            self.retired_textures = keep;
        }
        self.stats.on_frame(shown.bp);
        DisplayTexture {
            id: slot_id,
            texture: slot_tex,
            view: slot_view,
            width: copy_w,
            height: copy_h,
            uv: [0.0, 0.0, 1.0, 1.0],
        }
    }

    fn ensure_rt(&mut self, mem: &LocalMemory, key: RtKey, need_h: u32) {
        if !self.rts.contains_key(&key) {
            let width = key.fbw * 64;
            let height = need_h;
            let pages = memory::pages(key.psm, key.fbp * 32, key.fbw, width, height);
            let mut rt = self.create_rt(width, height, pages);
            rt.cpu_gen = self.max_page_gen(pages);
            rt.pending_blits.push([0, 0, width, height]);
            self.rts.insert(key, rt);
            return;
        }
        self.ensure_rt_height(mem, key, need_h);
        // If LocalMemory pages were updated after our last sync (e.g. direct upload), refresh.
        let (pages, cpu_gen, width, height) = {
            let rt = &self.rts[&key];
            (rt.pages, rt.cpu_gen, rt.width, rt.height)
        };
        let cur_gen = self.max_page_gen(pages);
        if cur_gen != cpu_gen {
            self.queue_rt_blit(key, 0, 0, width, height);
            if let Some(rt) = self.rts.get_mut(&key) {
                rt.cpu_gen = cur_gen;
            }
        }
    }

    fn ensure_rt_height(&mut self, mem: &LocalMemory, key: RtKey, need_h: u32) {
        let Some(old) = self.rts.get(&key) else { return };
        if old.height >= need_h {
            return;
        }
        self.flush();
        self.flush_rt_blits(mem, key);
        let old = self.rts.remove(&key).unwrap();
        let new_h = need_h;
        let pages = memory::pages(key.psm, key.fbp * 32, key.fbw, old.width, new_h);
        let mut new_rt = self.create_rt(old.width, new_h, pages);
        new_rt.gpu_dirty = old.gpu_dirty;
        new_rt.cpu_gen = self.max_page_gen(pages);
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_rt_grow") });
        let (old_w, old_h) = (old.width * self.scale, old.height * self.scale);
        if new_rt.msaa_view.is_some() {
            // Multisampled textures cannot be copied in part: draw the old picture in instead.
            self.blit_view(&mut encoder, &old.view, &new_rt, [0.0, 0.0, old_w as f32, old_h as f32]);
        } else {
            encoder.copy_texture_to_texture(
                old.texture.as_image_copy(),
                new_rt.texture.as_image_copy(),
                wgpu::Extent3d { width: old_w, height: old_h, depth_or_array_layers: 1 },
            );
        }
        self.queue.submit([encoder.finish()]);
        new_rt.pending_blits.push([0, old.height, old.width, new_h - old.height]);
        self.rts.insert(key, new_rt);
        self.last_rt = None;
        self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
    }

    fn create_rt(&self, width: u32, height: u32, pages: (u32, u32)) -> RenderTarget {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_rt"),
            size: wgpu::Extent3d { width: width * self.scale, height: height * self.scale, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let tex_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_rt_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let msaa_view = (self.msaa > 1).then(|| {
            let msaa = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_rt_msaa"),
                size: texture.size(),
                mip_level_count: 1,
                sample_count: self.msaa,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            msaa.create_view(&wgpu::TextureViewDescriptor::default())
        });
        RenderTarget {
            texture,
            view,
            msaa_view,
            tex_bind_group,
            width,
            height,
            pages,
            gpu_dirty: false,
            cpu_gen: 0,
            pending_blits: Vec::new(),
            feedback_snap: None,
        }
    }

    fn ensure_depth(&mut self, key: DepthKey, width: u32, height: u32) {
        let needs_new = self.depths.get(&key).is_none_or(|d| d.width < width || d.height < height);
        if !needs_new {
            return;
        }
        self.flush();
        let old = self.depths.remove(&key);
        let new_w = old.as_ref().map_or(width, |d| d.width.max(width));
        let new_h = old.as_ref().map_or(height, |d| d.height.max(height));
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_depth"),
            size: wgpu::Extent3d { width: new_w * self.scale, height: new_h * self.scale, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: self.msaa,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::COPY_SRC
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        // Multisampled depth cannot be copied in part; it starts over cleared.
        if let Some(old) = old.filter(|_| self.msaa == 1) {
            let mut encoder =
                self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_depth_grow") });
            encoder.copy_texture_to_texture(
                old.texture.as_image_copy(),
                texture.as_image_copy(),
                wgpu::Extent3d {
                    width: old.width * self.scale,
                    height: old.height * self.scale,
                    depth_or_array_layers: 1,
                },
            );
            self.queue.submit([encoder.finish()]);
        }
        self.depths.insert(key, DepthTarget { texture, view, width: new_w, height: new_h });
    }

    /// Returns a reusable full-RT snapshot `(id, bind_group, phys_w, phys_h)` for
    /// self-sampling feedback draws. Consecutive draws whose sampled `sample_rect`
    /// does not overlap any region written since the last snapshot reuse the exact
    /// same snapshot with zero flush and zero copy.
    fn acquire_feedback_snapshot(&mut self, key: RtKey, sample_rect: [f32; 4]) -> (u64, wgpu::BindGroup, u32, u32) {
        let s = self.scale;
        let (rt_phys_w, rt_phys_h) = {
            let rt = &self.rts[&key];
            (rt.width * s, rt.height * s)
        };
        let reuse_state = self.rts.get(&key).and_then(|rt| rt.feedback_snap.as_ref()).map(|snap| {
            if !snap.valid {
                0u8 // invalidated
            } else if snap.dirty_rect.is_none_or(|d| !rects_overlap(d, sample_rect)) {
                2u8 // reusable
            } else {
                1u8 // overlapped
            }
        });
        if reuse_state == Some(2) {
            self.stats.feedback_reuses += 1;
            let snap = self.rts[&key].feedback_snap.as_ref().unwrap();
            return (snap.id, snap.bind_group.clone(), rt_phys_w, rt_phys_h);
        }
        if reuse_state == Some(1) {
            self.stats.fb_miss_overlap += 1;
        } else {
            self.stats.fb_miss_invalid += 1;
        }

        // Only flush pending draws if they write to the RT being sampled.
        if self.pending.iter().any(|d| d.rt == key) {
            self.flush();
        }
        let needs_alloc = self.rts[&key].feedback_snap.is_none();
        if needs_alloc {
            let size = wgpu::Extent3d { width: rt_phys_w, height: rt_phys_h, depth_or_array_layers: 1 };
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_rt_feedback"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_feedback_bg"),
                layout: &self.tex_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            self.stats.tex_allocs += 1;
            self.rts.get_mut(&key).unwrap().feedback_snap = Some(FeedbackSnapshot {
                id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
                texture,
                view,
                bind_group,
                valid: false,
                dirty_rect: None,
            });
        }
        let (id, tex, bg) = {
            let snap = self.rts.get_mut(&key).unwrap().feedback_snap.as_mut().unwrap();
            snap.valid = true;
            snap.dirty_rect = None;
            (snap.id, snap.texture.clone(), snap.bind_group.clone())
        };
        self.has_valid_feedback_snap = true;
        self.pending_copies.push(PendingCopy {
            src_rt: key,
            src_x: 0,
            src_y: 0,
            dst: tex,
            width: rt_phys_w,
            height: rt_phys_h,
        });
        (id, bg, rt_phys_w, rt_phys_h)
    }

    fn mark_feedback_dirty(&mut self, rt_key: RtKey, draw_rect: [f32; 4]) {
        if !self.has_valid_feedback_snap {
            return;
        }
        let mut invalidated = false;
        if let Some(rt) = self.rts.get_mut(&rt_key)
            && let Some(snap) = &mut rt.feedback_snap
            && snap.valid
        {
            let merged = match snap.dirty_rect {
                Some(cur) => [
                    cur[0].min(draw_rect[0]),
                    cur[1].min(draw_rect[1]),
                    cur[2].max(draw_rect[2]),
                    cur[3].max(draw_rect[3]),
                ],
                None => draw_rect,
            };
            if merged[0] <= 0.0 && merged[1] <= 0.0 && merged[2] >= rt.width as f32 && merged[3] >= rt.height as f32 {
                snap.valid = false;
                snap.dirty_rect = None;
                invalidated = true;
            } else {
                snap.dirty_rect = Some(merged);
            }
        }
        if invalidated {
            self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
        }
    }

    /// Queues a CPU->GPU upload rectangle `[x0, y0, w, h]` onto `key`, coalescing
    /// exact-adjacent strips (e.g. title screen's 8× `640×32` background uploads)
    /// without touching any pixels outside the uploaded areas.
    fn queue_rt_blit(&mut self, key: RtKey, x0: u32, y0: u32, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let mut invalidated = false;
        {
            let Some(rt) = self.rts.get_mut(&key) else { return };
            if let Some(snap) = &mut rt.feedback_snap
                && snap.valid
            {
                snap.valid = false;
                snap.dirty_rect = None;
                invalidated = true;
            }
        }
        if invalidated {
            self.has_valid_feedback_snap = self.rts.values().any(|r| r.feedback_snap.as_ref().is_some_and(|s| s.valid));
        }
        let Some(rt) = self.rts.get_mut(&key) else { return };
        let w = w.min(rt.width.saturating_sub(x0));
        let h = h.min(rt.height.saturating_sub(y0));
        if w == 0 || h == 0 {
            return;
        }
        let mut cur = [x0, y0, w, h];
        // Full-RT upload supersedes any prior queued partial rects.
        if cur[0] == 0 && cur[1] == 0 && cur[2] >= rt.width && cur[3] >= rt.height {
            self.stats.rt_strips_coalesced += rt.pending_blits.len() as u32;
            rt.pending_blits.clear();
            rt.pending_blits.push(cur);
            return;
        }
        while let Some(&last) = rt.pending_blits.last() {
            if let Some(merged) = try_exact_merge_rect(last, cur) {
                rt.pending_blits.pop();
                cur = merged;
                self.stats.rt_strips_coalesced += 1;
            } else {
                break;
            }
        }
        rt.pending_blits.push(cur);
    }

    fn acquire_blit_staging(&mut self, w: u32, h: u32) -> (wgpu::Texture, wgpu::BindGroup) {
        if let Some(list) = self.blit_staging_pool.get_mut(&(w, h))
            && let Some(item) = list.pop()
        {
            self.blit_staging_count -= 1;
            return item;
        }
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_upload_blit"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_upload_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_nearest) },
            ],
        });
        (texture, bg)
    }

    fn recycle_blit_staging(&mut self, w: u32, h: u32, item: (wgpu::Texture, wgpu::BindGroup)) {
        if self.blit_staging_count < MAX_BLIT_STAGING_POOL {
            self.blit_staging_pool.entry((w, h)).or_default().push(item);
            self.blit_staging_count += 1;
        }
    }

    /// Executes all queued CPU->GPU upload blits for `key` in a single render pass
    /// and single command buffer submission, reusing pooled staging textures.
    fn flush_rt_blits(&mut self, mem: &LocalMemory, key: RtKey) {
        let Some(rt) = self.rts.get_mut(&key) else { return };
        if rt.pending_blits.is_empty() {
            return;
        }
        self.rec_replayable = false;
        let blits = std::mem::take(&mut rt.pending_blits);
        let (rt_w, rt_h) = (rt.width, rt.height);

        // Preserve draw-before-upload order if any queued draw targets or reads this RT.
        if self.pending.iter().any(|d| d.rt == key || matches!(d.tex, TexSource::Rt(rk) if rk == key)) {
            self.flush();
        }

        let full_cover = blits.last().is_some_and(|&[x, y, w, h]| x == 0 && y == 0 && w >= rt_w && h >= rt_h);
        let active_blits: &[[u32; 4]] = if full_cover { &blits[blits.len() - 1..] } else { &blits };

        let sw = Swizzle::new(key.psm, key.fbp * 32, key.fbw);
        let s = self.scale;
        let mut staged: Vec<(u32, u32, wgpu::Texture, wgpu::BindGroup, [f32; 4])> =
            Vec::with_capacity(active_blits.len());
        for &[x0, y0, w, h] in active_blits {
            let w = w.min(rt_w.saturating_sub(x0));
            let h = h.min(rt_h.saturating_sub(y0));
            if w == 0 || h == 0 {
                continue;
            }
            let total = (w * h * 4) as usize;
            self.decode_buf.resize(total, 0);
            let mut dst_i = 0usize;
            for y in y0..y0 + h {
                sw.read_row_range(mem, x0, y, w, |raw| {
                    let rgba = fb_to_rgba(key.psm, raw).to_le_bytes();
                    self.decode_buf[dst_i..dst_i + 4].copy_from_slice(&rgba);
                    dst_i += 4;
                });
            }
            let (tex, bg) = self.acquire_blit_staging(w, h);
            self.queue.write_texture(
                tex.as_image_copy(),
                &self.decode_buf[..total],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
                wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            );
            let viewport = [(x0 * s) as f32, (y0 * s) as f32, (w * s) as f32, (h * s) as f32];
            staged.push((w, h, tex, bg, viewport));
        }
        if staged.is_empty() {
            return;
        }

        let load_op = if full_cover { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_upload_blit_enc") });
        {
            let rt = &self.rts[&key];
            let pipeline = match (&rt.msaa_view, &self.blit_pipeline_msaa) {
                (Some(_), Some(msaa)) => msaa,
                _ => &self.blit_pipeline,
            };
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("gs_blit_pass"),
                color_attachments: &[Some(rt.color_attachment_with(load_op))],
                depth_stencil_attachment: None,
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            for (_, _, _, bg, [x, y, w, h]) in &staged {
                pass.set_viewport(*x, *y, *w, *h, 0.0, 1.0);
                pass.set_bind_group(0, bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.stats.rt_blits += 1;

        for (w, h, tex, bg, _) in staged {
            self.recycle_blit_staging(w, h, (tex, bg));
        }
    }

    /// Draws `src` into `viewport` of `dst`, without filtering.
    fn blit_view(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        src: &wgpu::TextureView,
        dst: &RenderTarget,
        viewport: [f32; 4],
    ) {
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(src) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_nearest) },
            ],
        });
        self.blit_view_with(encoder, &bg, dst, viewport);
    }

    fn blit_view_with(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        bg: &wgpu::BindGroup,
        dst: &RenderTarget,
        [x, y, w, h]: [f32; 4],
    ) {
        let pipeline = match (&dst.msaa_view, &self.blit_pipeline_msaa) {
            (Some(_), Some(msaa)) => msaa,
            _ => &self.blit_pipeline,
        };
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("gs_blit_pass"),
            color_attachments: &[Some(dst.color_attachment())],
            depth_stencil_attachment: None,
            ..Default::default()
        });
        pass.set_viewport(x, y, w, h, 0.0, 1.0);
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bg, &[]);
        pass.draw(0..3, 0..1);
    }

    fn readback_rt_to_mem(&mut self, mem: &LocalMemory, key: RtKey) {
        let Some(rt) = self.rts.get(&key) else { return };
        self.rec_replayable = false;
        self.stats.readbacks += 1;
        let (w, h) = (rt.width, rt.height);
        let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let unpadded_row = w * 4;
        let padded_row = unpadded_row.div_ceil(align) * align;
        let buf_size = u64::from(padded_row) * u64::from(h);
        let staging = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_readback"),
            size: buf_size,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_readback_enc") });

        // Downsample to 1× if scaled.
        let copy_tex = if self.scale > 1 {
            let down = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_readback_1x"),
                size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let down_view = down.create_view(&wgpu::TextureViewDescriptor::default());
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_readback_blit_bg"),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&rt.view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_linear) },
                ],
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_readback_blit"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &down_view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
                pass.set_pipeline(&self.blit_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
            Some(down)
        } else {
            None
        };
        let src_tex = copy_tex.as_ref().unwrap_or(&rt.texture);
        encoder.copy_texture_to_buffer(
            src_tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &staging,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(padded_row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);

        let slice = staging.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        let _ = self.device.poll(wgpu::PollType::wait_indefinitely());
        if rx.recv().ok().and_then(Result::ok).is_some()
            && let Ok(data) = slice.get_mapped_range()
        {
            let sw = Swizzle::new(key.psm, key.fbp * 32, key.fbw);
            let is_16 = psm::bits(key.psm) == 16;
            for y in 0..h {
                let row = &data[(y * padded_row) as usize..(y * padded_row + unpadded_row) as usize];
                for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                    let rgba = u32::from_le_bytes(*px);
                    let val = if is_16 { rgba_to_rgb16(rgba) } else { rgba };
                    sw.write(mem, x as u32, y, val);
                }
            }
            drop(data);
        }
        staging.unmap();
        if let Some(rt_pages) = self.rts.get(&key).map(|rt| rt.pages) {
            let g = self.max_page_gen(rt_pages);
            if let Some(rt) = self.rts.get_mut(&key) {
                rt.gpu_dirty = false;
                rt.cpu_gen = g;
            }
        }
    }

    fn acquire_texture(&mut self, width: u32, height: u32, mip_level_count: u32) -> PooledTexture {
        let pool_key = (width, height, mip_level_count);
        if let Some(list) = self.tex_pool.get_mut(&pool_key)
            && let Some(res) = list.pop()
        {
            self.tex_pool_count -= 1;
            self.stats.tex_pool_hits += 1;
            return res;
        }
        self.stats.tex_allocs += 1;
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let extra =
            if mip_level_count > 1 { wgpu::TextureUsages::STORAGE_BINDING } else { wgpu::TextureUsages::empty() };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_cached_tex"),
            size,
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | extra,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_cached_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let mip_dispatches = if mip_level_count > 1 {
            let views: Vec<wgpu::TextureView> = (0..mip_level_count)
                .map(|level| {
                    texture.create_view(&wgpu::TextureViewDescriptor {
                        base_mip_level: level,
                        mip_level_count: Some(1),
                        ..Default::default()
                    })
                })
                .collect();
            (1..mip_level_count)
                .map(|level| {
                    let dst_w = (width >> level).max(1);
                    let dst_h = (height >> level).max(1);
                    let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        label: Some("gs_mip_compute_bg"),
                        layout: &self.mip_bgl,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: wgpu::BindingResource::TextureView(&views[(level - 1) as usize]),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(&views[level as usize]),
                            },
                        ],
                    });
                    (bg, dst_w, dst_h)
                })
                .collect()
        } else {
            Vec::new()
        };
        PooledTexture { id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed), texture, bind_group, mip_dispatches }
    }

    fn recycle_texture(&mut self, res: PooledTexture) {
        if self.tex_pool_count >= MAX_TEX_POOL {
            return;
        }
        let sz = res.texture.size();
        let pool_key = (sz.width, sz.height, res.texture.mip_level_count());
        self.tex_pool.entry(pool_key).or_default().push(res);
        self.tex_pool_count += 1;
    }

    fn retire_or_recycle(&mut self, prev_last_used: u64, in_flight: bool, res: PooledTexture) {
        if in_flight || (self.record_replay && prev_last_used + 2 > self.frame_clock) {
            self.retired_textures.push((self.frame_clock, res));
        } else {
            self.recycle_texture(res);
        }
    }

    fn queue_mip_gen(pending_mips: &mut Vec<PendingMip>, res: &PooledTexture) {
        if res.mip_dispatches.is_empty() {
            return;
        }
        pending_mips.push(PendingMip { _texture: res.texture.clone(), dispatches: res.mip_dispatches.clone() });
    }

    fn decode_into_buf(&mut self, mem: &LocalMemory, clut: &Clut, key: &TexCacheKey, csa: u32) {
        let t0 = gs_stats_enabled().then(Instant::now);
        decode_texture(mem, clut, key, csa, &mut self.decode_buf);
        self.stats.tex_decodes += 1;
        if let Some(t0) = t0 {
            self.stats.dec_ns += t0.elapsed().as_nanos() as u64;
        }
    }

    /// Sets up texture dumping and HD replacements; `None` turns both off.
    pub fn set_texture_packs(&mut self, packs: Option<TexturePacks>) {
        self.packs = packs;
        self.drop_texture_cache();
    }

    pub fn custom_textures(&self) -> bool {
        self.packs.as_ref().is_some_and(TexturePacks::replacing)
    }

    /// Turns HD replacements on (rescanning the folder) or off; cached
    /// textures are decoded again on their next use.
    pub fn set_custom_textures(&mut self, on: bool) {
        if let Some(packs) = &mut self.packs
            && packs.replacing() != on
        {
            packs.set_replace(on);
            self.drop_texture_cache();
        }
    }

    fn drop_texture_cache(&mut self) {
        self.flush();
        self.tex_cache.clear();
        self.last_tex = None;
        self.fast_draw = None;
    }

    /// The bind group for a VRAM texture, its HD scale `[sx, sy]`, and whether mipmaps are ready.
    #[allow(clippy::too_many_arguments)]
    fn bind_texture(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: TexCacheKey,
        csa_blocks: u32,
        pages: (u32, u32),
        need_mips: bool,
        hd_auto_mips: bool,
    ) -> (u64, wgpu::BindGroup, [i32; 2], bool) {
        if let Some((lk, lg, lm, lid, lbg, lhd)) = &self.last_tex
            && *lk == key
            && *lg == self.gen_clock
            && (!need_mips || *lm)
            && (!(hd_auto_mips && (lhd[0] > 1 || lhd[1] > 1)) || *lm)
        {
            return (*lid, lbg.clone(), *lhd, *lm);
        }
        let (id, bg, hd, has_mips) =
            self.ensure_texture(mem, clut, key, csa_blocks * 16, pages, need_mips, hd_auto_mips);
        self.last_tex = Some((key, self.gen_clock, has_mips, id, bg.clone(), hd));
        (id, bg, hd, has_mips)
    }

    /// Decodes `key` into `decode_buf`, dumps it, and returns its HD
    /// replacement (non-blocking) plus whether a background decode is pending.
    fn prepare_texels(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: &TexCacheKey,
        csa: u32,
    ) -> (Option<Arc<HdImage>>, bool) {
        self.decode_into_buf(mem, clut, key, csa);
        let Some(packs) = self.packs.as_mut() else {
            return (None, false);
        };
        match packs.process_nonblocking(key.decode_w, key.decode_h, &self.decode_buf) {
            LookupState::Ready(img) => (Some(img), false),
            LookupState::Pending => (None, true),
            LookupState::None => (None, false),
        }
    }

    /// Uploads what [`Self::prepare_texels`] produced to mip 0 of `texture`.
    fn write_texels(&self, texture: &wgpu::Texture, key: &TexCacheKey, hd: Option<&HdImage>) {
        let (data, w, h) = match hd {
            Some(img) => (&img.rgba[..], img.width, img.height),
            None => (&self.decode_buf[..], key.decode_w, key.decode_h),
        };
        self.queue.write_texture(
            texture.as_image_copy(),
            data,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn ensure_texture(
        &mut self,
        mem: &LocalMemory,
        clut: &Clut,
        key: TexCacheKey,
        csa: u32,
        pages: (u32, u32),
        need_mips: bool,
        hd_auto_mips: bool,
    ) -> (u64, wgpu::BindGroup, [i32; 2], bool) {
        if let Some(entry) = self.tex_cache.get_mut(&key) {
            let valid = if entry.validated_clock == self.gen_clock {
                true
            } else {
                let mut cur_gen = 0u64;
                for_each_page(pages, |p| cur_gen = cur_gen.max(self.page_gen[p]));
                if entry.built_gen == cur_gen {
                    entry.validated_clock = self.gen_clock;
                    true
                } else {
                    false
                }
            };
            if valid {
                let want_mips = need_mips || (hd_auto_mips && (entry.hd[0] > 1 || entry.hd[1] > 1));
                let full_mips = entry.res.texture.size().max_mips(wgpu::TextureDimension::D2);
                let settling = entry.res.texture.mip_level_count() == 1 && entry.volatile(self.frame_clock);
                if !want_mips || entry.mips_valid || full_mips <= 1 || settling {
                    entry.last_used = self.frame_clock;
                    entry.in_flight_flush = self.flush_serial;
                    return (entry.res.id, entry.res.bind_group.clone(), entry.hd, entry.mips_valid);
                }
                if entry.res.texture.mip_level_count() > 1 {
                    Self::queue_mip_gen(&mut self.pending_mips, &entry.res);
                    entry.mips_valid = true;
                    entry.last_used = self.frame_clock;
                    entry.in_flight_flush = self.flush_serial;
                    return (entry.res.id, entry.res.bind_group.clone(), entry.hd, true);
                }
            }
        }

        let cur_gen = self.max_page_gen(pages);
        if let Some(mut entry) = self.tex_cache.remove(&key) {
            let prev_last_used = entry.last_used;
            entry.last_used = self.frame_clock;
            if entry.built_gen == cur_gen {
                // Upgrade from 1-mip to mipmapped texture lazily when first drawn with AF or HD mips.
                let old_in_flight = entry.in_flight_flush == self.flush_serial;
                let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
                let (w, h) = texel_size(&key, hd.as_deref());
                let new_res = self.acquire_texture(w, h, full_mip_count(w, h));
                self.write_texels(&new_res.texture, &key, hd.as_deref());
                Self::queue_mip_gen(&mut self.pending_mips, &new_res);
                let old_res = std::mem::replace(&mut entry.res, new_res);
                self.retire_or_recycle(prev_last_used, old_in_flight, old_res);
                entry.hd = hd_scale(&key, hd.as_deref());
                entry.hd_pending = hd_pending;
                entry.mips_valid = true;
                entry.validated_clock = self.gen_clock;
                entry.in_flight_flush = self.flush_serial;
                let out = (entry.res.id, entry.res.bind_group.clone(), entry.hd, true);
                self.tex_cache.insert(key, entry);
                return out;
            }

            // Stale entry: if an earlier un-flushed draw (or a recently recorded replay frame)
            // still binds `entry.res`, swap in a pooled texture instead of overwriting in place.
            let volatile = entry.volatile(self.frame_clock);
            entry.last_rebuild = Some(self.frame_clock);
            let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
            let (w, h) = texel_size(&key, hd.as_deref());
            let is_hd = hd.is_some();
            let effective_need_mips = need_mips || (hd_auto_mips && is_hd);
            let wants_mips = effective_need_mips || (self.anisotropy > 1 && entry.res.texture.mip_level_count() > 1);
            let want_mips = if wants_mips && !volatile { full_mip_count(w, h) } else { 1 };
            let in_flight = entry.in_flight_flush == self.flush_serial;
            let in_use = in_flight || (self.record_replay && prev_last_used + 2 > self.frame_clock);
            let size = entry.res.texture.size();
            let need_swap =
                in_use || entry.res.texture.mip_level_count() != want_mips || (size.width, size.height) != (w, h);
            if need_swap {
                let new_res = self.acquire_texture(w, h, want_mips);
                let old_res = std::mem::replace(&mut entry.res, new_res);
                self.retire_or_recycle(prev_last_used, in_flight, old_res);
            }

            self.write_texels(&entry.res.texture, &key, hd.as_deref());
            entry.hd = hd_scale(&key, hd.as_deref());
            entry.hd_pending = hd_pending;
            entry.built_gen = cur_gen;
            entry.validated_clock = self.gen_clock;
            entry.in_flight_flush = self.flush_serial;
            if effective_need_mips && entry.res.texture.mip_level_count() > 1 {
                Self::queue_mip_gen(&mut self.pending_mips, &entry.res);
                entry.mips_valid = true;
            } else {
                entry.mips_valid = false;
            }
            let out = (entry.res.id, entry.res.bind_group.clone(), entry.hd, entry.mips_valid);
            self.tex_cache.insert(key, entry);
            return out;
        }

        // Evict stale non-in-flight entries without flushing when cache grows large.
        if self.tex_cache.len() >= MAX_TEX_CACHE {
            let cutoff = self.frame_clock.saturating_sub(120);
            let serial = self.flush_serial;
            let stale: Vec<TexCacheKey> = self
                .tex_cache
                .iter()
                .filter(|(_, e)| e.in_flight_flush != serial && e.last_used < cutoff)
                .map(|(&k, _)| k)
                .collect();
            for k in stale {
                if let Some(e) = self.tex_cache.remove(&k) {
                    self.retire_or_recycle(e.last_used, false, e.res);
                }
            }
            if self.tex_cache.len() >= MAX_TEX_CACHE {
                let evict: Vec<TexCacheKey> =
                    self.tex_cache.iter().filter(|(_, e)| e.in_flight_flush != serial).map(|(&k, _)| k).collect();
                for k in evict {
                    if let Some(e) = self.tex_cache.remove(&k) {
                        self.retire_or_recycle(e.last_used, false, e.res);
                    }
                }
            }
            if self.tex_cache.len() >= MAX_TEX_CACHE {
                self.flush();
                let all: Vec<CachedTexture> = self.tex_cache.drain().map(|(_, e)| e).collect();
                for e in all {
                    self.retire_or_recycle(e.last_used, false, e.res);
                }
            }
            self.last_tex = None;
        }

        let (hd, hd_pending) = self.prepare_texels(mem, clut, &key, csa);
        let (w, h) = texel_size(&key, hd.as_deref());
        let is_hd = hd.is_some();
        let effective_need_mips = need_mips || (hd_auto_mips && is_hd);
        let full_mips = full_mip_count(w, h);
        let mip_level_count = if effective_need_mips { full_mips } else { 1 };
        let res = self.acquire_texture(w, h, mip_level_count);
        self.write_texels(&res.texture, &key, hd.as_deref());
        let mips_valid = if effective_need_mips && mip_level_count > 1 {
            Self::queue_mip_gen(&mut self.pending_mips, &res);
            true
        } else {
            false
        };
        let hd = hd_scale(&key, hd.as_deref());
        let out = (res.id, res.bind_group.clone(), hd, mips_valid);
        self.tex_cache.insert(
            key,
            CachedTexture {
                res,
                built_gen: cur_gen,
                validated_clock: self.gen_clock,
                last_used: self.frame_clock,
                in_flight_flush: self.flush_serial,
                mips_valid,
                last_rebuild: None,
                hd,
                hd_pending,
            },
        );
        out
    }

    fn ensure_pipeline(&mut self, key: PipelineKey) {
        if self.pipelines.contains_key(&key) {
            return;
        }
        let pipeline = create_gs_pipeline(&self.device, &self.pipeline_layout, &self.shader, self.msaa, key);
        self.pipelines.insert(key, pipeline);
    }

    pub fn max_page_gen(&self, pages: (u32, u32)) -> u64 {
        let mut best = 0u64;
        for_each_page(pages, |p| best = best.max(self.page_gen[p]));
        best
    }
}

struct ReplayRt {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    msaa_view: Option<wgpu::TextureView>,
    tex_bind_group: wgpu::BindGroup,
    feedback_tex: Option<wgpu::Texture>,
    feedback_view: Option<wgpu::TextureView>,
    feedback_bg: Option<wgpu::BindGroup>,
    feedback_populated: bool,
    width: u32,
    height: u32,
}

impl ReplayRt {
    fn color_attachment(&self, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPassColorAttachment<'_> {
        let (view, resolve_target) = match &self.msaa_view {
            Some(msaa) => (msaa, Some(&self.view)),
            None => (&self.view, None),
        };
        wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load, store: wgpu::StoreOp::Store },
        }
    }
}

/// Standalone high-refresh GPU replayer for [`RecordedFrame`] snapshots.
///
/// Runs on the window/presentation thread using its own private render targets
/// and depth buffers on the shared `wgpu::Device`/`Queue`, so it never touches
/// [`GpuGs`]'s live render targets or GS local memory.
pub struct SceneReplayer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    shader: wgpu::ShaderModule,
    pipeline_layout: wgpu::PipelineLayout,
    uniform_bgl: wgpu::BindGroupLayout,
    tex_bgl: wgpu::BindGroupLayout,
    sampler_bgl: wgpu::BindGroupLayout,
    sampler_bgs: [wgpu::BindGroup; 4],
    anisotropy: u16,
    reproj_bgl: wgpu::BindGroupLayout,
    reproj_params_buf: wgpu::Buffer,
    reproj_corr_buf: wgpu::Buffer,
    reproj_corr_cap: usize,
    vu1_batch_buf: wgpu::Buffer,
    vu1_batch_cap: usize,
    vu1_raw_buf: wgpu::Buffer,
    vu1_raw_cap: usize,
    reproj_bg: wgpu::BindGroup,
    date_reproj_bgs: HashMap<RtKey, wgpu::BindGroup>,
    dummy_view: wgpu::TextureView,
    dummy_tex_bg: wgpu::BindGroup,
    pipelines: HashMap<PipelineKey, wgpu::RenderPipeline>,
    rts: HashMap<RtKey, ReplayRt>,
    depths: HashMap<DepthKey, DepthTarget>,
    scale: u32,
    msaa: u32,
    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    uniform_buf: wgpu::Buffer,
    uniform_cap: usize,
    uniform_bg: wgpu::BindGroup,
    staging_verts: Vec<GpuVertex>,
    staging_uniforms: Vec<u8>,
    staging_vu1_batches: Vec<Vu1BatchUniform>,
    staging_vu1_raw: Vec<[f32; 4]>,
    batch_offsets: Vec<(u32, u32, u32)>,
    uploaded_frame_id: Option<u64>,
    present_ring: [Option<PresentSlot>; 3],
    present_idx: usize,
}

impl SceneReplayer {
    pub fn new(device: wgpu::Device, queue: wgpu::Queue) -> Self {
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gs_replay_shader"),
            source: wgpu::ShaderSource::Wgsl(GS_SHADER.into()),
        });
        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_replay_uniform_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<DrawParams>() as u64),
                },
                count: None,
            }],
        });
        let tex_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_replay_tex_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let sampler_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("gs_replay_sampler_bgl"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            }],
        });
        let sampler_bgs = make_sampler_bgs(&device, &sampler_bgl, 1);
        let reproj_bgl = make_reproj_bgl(&device);
        let reproj_corr_cap = 256usize;
        let vu1_batch_cap = 256usize;
        let vu1_raw_cap = 4096usize;
        let reproj_params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_reproj_params"),
            size: std::mem::size_of::<ReprojParams>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let reproj_corr_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_reproj_corr"),
            size: (reproj_corr_cap * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vu1_batch_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_vu1_batches"),
            size: (vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vu1_raw_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_vu1_raw_verts"),
            size: (vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_replay_dummy_tex"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            dummy_tex.as_image_copy(),
            &[255, 255, 255, 255],
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4), rows_per_image: None },
            wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
        );
        let dummy_view = dummy_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let dummy_tex_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_replay_dummy_bg"),
            layout: &tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&dummy_view) }],
        });
        let reproj_bg = make_reproj_bg(
            &device,
            &reproj_bgl,
            &reproj_params_buf,
            &reproj_corr_buf,
            &vu1_batch_buf,
            &vu1_raw_buf,
            &dummy_view,
        );
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gs_replay_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl), Some(&sampler_bgl), Some(&reproj_bgl)],
            immediate_size: 0,
        });

        let vertex_cap = 4096;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_vertices"),
            size: (vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_cap = 256 * UNIFORM_STRIDE;
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("gs_replay_uniforms"),
            size: uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = make_uniform_bg(&device, &uniform_bgl, &uniform_buf);

        SceneReplayer {
            device,
            queue,
            shader,
            pipeline_layout,
            uniform_bgl,
            tex_bgl,
            sampler_bgl,
            sampler_bgs,
            anisotropy: 1,
            reproj_bgl,
            reproj_params_buf,
            reproj_corr_buf,
            reproj_corr_cap,
            vu1_batch_buf,
            vu1_batch_cap,
            vu1_raw_buf,
            vu1_raw_cap,
            reproj_bg,
            date_reproj_bgs: HashMap::new(),
            dummy_view,
            dummy_tex_bg,
            pipelines: HashMap::new(),
            rts: HashMap::new(),
            depths: HashMap::new(),
            scale: 1,
            msaa: 1,
            vertex_buf,
            vertex_cap,
            uniform_buf,
            uniform_cap,
            uniform_bg,
            staging_verts: Vec::new(),
            staging_uniforms: Vec::new(),
            staging_vu1_batches: Vec::new(),
            staging_vu1_raw: Vec::new(),
            batch_offsets: Vec::new(),
            uploaded_frame_id: None,
            present_ring: [None, None, None],
            present_idx: 0,
        }
    }

    /// Replays `frame` with the given correction matrices (`corrections[0]` = identity 2D,
    /// `corrections[1]` = camera-only, `corrections[2]` = identity viewmodel, `corrections[3..]` = per-object/part) into a
    /// presentation-only texture and returns it for immediate swapchain display.
    pub fn replay(
        &mut self,
        frame: &RecordedFrame,
        az: f32,
        cz: f32,
        active: bool,
        corrections: &[[[f32; 4]; 4]],
    ) -> DisplayTexture {
        if self.scale != frame.scale || self.msaa != frame.msaa {
            self.scale = frame.scale;
            self.msaa = frame.msaa;
            self.rts.clear();
            self.depths.clear();
            self.pipelines.clear();
            self.date_reproj_bgs.clear();
            self.present_ring = [None, None, None];
            self.uploaded_frame_id = None;
        }
        if self.anisotropy != frame.anisotropy {
            self.anisotropy = frame.anisotropy;
            self.sampler_bgs = make_sampler_bgs(&self.device, &self.sampler_bgl, self.anisotropy);
        }

        // Ensure RTs and depths match the recorded frame's dimensions.
        for &(rk, w, h) in &frame.rts {
            let needs_new = self.rts.get(&rk).is_none_or(|r| r.width != w || r.height != h);
            if needs_new {
                let rt = self.create_rt(w, h);
                self.rts.insert(rk, rt);
            }
        }
        for &(dk, w, h) in &frame.depths {
            let needs_new = self.depths.get(&dk).is_none_or(|d| d.width != w || d.height != h);
            if needs_new {
                let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("gs_replay_depth"),
                    size: wgpu::Extent3d { width: w * self.scale, height: h * self.scale, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: self.msaa,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Depth32Float,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                    view_formats: &[],
                });
                let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
                self.depths.insert(dk, DepthTarget { texture, view, width: w, height: h });
            }
        }

        // Ensure feedback snapshot textures exist for any RT copied or sampled via
        // `TexSource::Feedback` / `TEST.DATE` (including cached snapshots reused across frames).
        let ensure_fb = |rts: &mut HashMap<RtKey, ReplayRt>,
                         device: &wgpu::Device,
                         tex_bgl: &wgpu::BindGroupLayout,
                         scale: u32,
                         rk: RtKey| {
            let needs_fb = rts.get(&rk).is_some_and(|r| r.feedback_tex.is_none());
            if !needs_fb {
                return;
            }
            let (pw, ph) = {
                let r = &rts[&rk];
                (r.width * scale, r.height * scale)
            };
            let fb_tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_replay_feedback"),
                size: wgpu::Extent3d { width: pw, height: ph, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let fb_view = fb_tex.create_view(&wgpu::TextureViewDescriptor::default());
            let fb_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_replay_feedback_bg"),
                layout: tex_bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&fb_view) }],
            });
            let rt = rts.get_mut(&rk).unwrap();
            rt.feedback_tex = Some(fb_tex);
            rt.feedback_view = Some(fb_view);
            rt.feedback_bg = Some(fb_bg);
            rt.feedback_populated = false;
        };
        for batch in &frame.batches {
            for &rk in &batch.copies {
                ensure_fb(&mut self.rts, &self.device, &self.tex_bgl, self.scale, rk);
            }
            for draw in &batch.draws {
                if let TexSource::Feedback(rk) = draw.tex {
                    ensure_fb(&mut self.rts, &self.device, &self.tex_bgl, self.scale, rk);
                }
                if let Some(rk) = draw.date_rt {
                    ensure_fb(&mut self.rts, &self.device, &self.tex_bgl, self.scale, rk);
                }
            }
        }

        // Upload reprojection uniforms and correction matrix table.
        let mats = if corrections.is_empty() { &[IDENTITY_MAT4][..] } else { corrections };
        let mut rebuild_reproj_bg = false;
        if mats.len() > self.reproj_corr_cap {
            self.reproj_corr_cap = mats.len().next_power_of_two();
            self.reproj_corr_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("gs_replay_reproj_corr"),
                size: (self.reproj_corr_cap * std::mem::size_of::<[[f32; 4]; 4]>()) as u64,
                usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            rebuild_reproj_bg = true;
        }
        let rp = ReprojParams { proj: [az, cz, if active { 1.0 } else { 0.0 }, mats.len() as f32] };
        self.queue.write_buffer(&self.reproj_params_buf, 0, bytemuck::bytes_of(&rp));
        self.queue.write_buffer(&self.reproj_corr_buf, 0, bytemuck::cast_slice(mats));

        // Upload static batch vertices/uniforms/VU1 buffers once per unique RecordedFrame.
        // Single-batch frames (the common case) upload directly without staging Vec copies.
        if self.uploaded_frame_id != Some(frame.id) {
            for batch in &frame.batches {
                for draw in &batch.draws {
                    if !self.pipelines.contains_key(&draw.pipeline) {
                        let p = create_gs_pipeline(
                            &self.device,
                            &self.pipeline_layout,
                            &self.shader,
                            self.msaa,
                            draw.pipeline,
                        );
                        self.pipelines.insert(draw.pipeline, p);
                    }
                }
            }
            self.batch_offsets.clear();
            let (verts, uniforms, vu1_batches, vu1_raw) = if frame.batches.len() == 1 {
                self.batch_offsets.push((0, 0, 0));
                let b = &frame.batches[0];
                (&b.vertices[..], &b.uniforms[..], &b.vu1_batches[..], &b.vu1_raw_verts[..])
            } else {
                self.staging_verts.clear();
                self.staging_uniforms.clear();
                self.staging_vu1_batches.clear();
                self.staging_vu1_raw.clear();
                self.batch_offsets.reserve(frame.batches.len());
                for batch in &frame.batches {
                    let v_base = self.staging_verts.len() as u32;
                    let u_base = self.staging_uniforms.len() as u32;
                    let b_base = self.staging_vu1_batches.len() as u32;
                    let r_base = self.staging_vu1_raw.len() as u32;
                    self.batch_offsets.push((v_base, u_base, b_base));
                    self.staging_verts.extend_from_slice(&batch.vertices);
                    self.staging_uniforms.extend_from_slice(&batch.uniforms);
                    for vb in &batch.vu1_batches {
                        let mut shifted = *vb;
                        shifted.meta[0] += r_base;
                        self.staging_vu1_batches.push(shifted);
                    }
                    self.staging_vu1_raw.extend_from_slice(&batch.vu1_raw_verts);
                }
                (
                    &self.staging_verts[..],
                    &self.staging_uniforms[..],
                    &self.staging_vu1_batches[..],
                    &self.staging_vu1_raw[..],
                )
            };
            if !verts.is_empty() {
                if verts.len() > self.vertex_cap {
                    self.vertex_cap = verts.len().next_power_of_two();
                    self.vertex_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("gs_replay_vertices"),
                        size: (self.vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
                        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                }
                self.queue.write_buffer(&self.vertex_buf, 0, bytemuck::cast_slice(verts));
            }
            if !uniforms.is_empty() {
                if uniforms.len() > self.uniform_cap {
                    self.uniform_cap = uniforms.len().next_power_of_two();
                    self.uniform_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("gs_replay_uniforms"),
                        size: self.uniform_cap as u64,
                        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    self.uniform_bg = make_uniform_bg(&self.device, &self.uniform_bgl, &self.uniform_buf);
                }
                self.queue.write_buffer(&self.uniform_buf, 0, uniforms);
            }
            if !vu1_batches.is_empty() {
                if vu1_batches.len() > self.vu1_batch_cap {
                    self.vu1_batch_cap = vu1_batches.len().next_power_of_two();
                    self.vu1_batch_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("gs_replay_vu1_batches"),
                        size: (self.vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    rebuild_reproj_bg = true;
                }
                self.queue.write_buffer(&self.vu1_batch_buf, 0, bytemuck::cast_slice(vu1_batches));
            }
            if !vu1_raw.is_empty() {
                if vu1_raw.len() > self.vu1_raw_cap {
                    self.vu1_raw_cap = vu1_raw.len().next_power_of_two();
                    self.vu1_raw_buf = self.device.create_buffer(&wgpu::BufferDescriptor {
                        label: Some("gs_replay_vu1_raw_verts"),
                        size: (self.vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
                        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                        mapped_at_creation: false,
                    });
                    rebuild_reproj_bg = true;
                }
                self.queue.write_buffer(&self.vu1_raw_buf, 0, bytemuck::cast_slice(vu1_raw));
            }
            self.uploaded_frame_id = Some(frame.id);
        }
        if rebuild_reproj_bg {
            self.reproj_bg = make_reproj_bg(
                &self.device,
                &self.reproj_bgl,
                &self.reproj_params_buf,
                &self.reproj_corr_buf,
                &self.vu1_batch_buf,
                &self.vu1_raw_buf,
                &self.dummy_view,
            );
            self.date_reproj_bgs.clear();
        }
        for batch in &frame.batches {
            for draw in &batch.draws {
                if let Some(rk) = draw.date_rt
                    && !self.date_reproj_bgs.contains_key(&rk)
                    && let Some(fb_view) = self.rts.get(&rk).and_then(|r| r.feedback_view.as_ref())
                {
                    let bg = make_reproj_bg(
                        &self.device,
                        &self.reproj_bgl,
                        &self.reproj_params_buf,
                        &self.reproj_corr_buf,
                        &self.vu1_batch_buf,
                        &self.vu1_raw_buf,
                        fb_view,
                    );
                    self.date_reproj_bgs.insert(rk, bg);
                }
            }
        }

        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_replay_encoder") });
        let mut cleared_rts: Vec<RtKey> = Vec::new();
        let mut cleared_depths: Vec<DepthKey> = Vec::new();

        for (bi, batch) in frame.batches.iter().enumerate() {
            let (v_base, u_base, b_base) = self.batch_offsets[bi];
            for &rk in &batch.copies {
                if let Some(rt) = self.rts.get_mut(&rk)
                    && let Some(fb_tex) = &rt.feedback_tex
                {
                    encoder.copy_texture_to_texture(
                        rt.texture.as_image_copy(),
                        fb_tex.as_image_copy(),
                        wgpu::Extent3d {
                            width: rt.width * self.scale,
                            height: rt.height * self.scale,
                            depth_or_array_layers: 1,
                        },
                    );
                    rt.feedback_populated = true;
                }
            }
            // If this batch reuses a cached feedback snapshot on a fresh/reset replayer,
            // seed the feedback texture from the current RT before sampling it.
            for draw in &batch.draws {
                let fb_rk = match draw.tex {
                    TexSource::Feedback(rk) => Some(rk),
                    _ => draw.date_rt,
                };
                if let Some(rk) = fb_rk
                    && let Some(rt) = self.rts.get_mut(&rk)
                    && !rt.feedback_populated
                    && let Some(fb_tex) = &rt.feedback_tex
                {
                    encoder.copy_texture_to_texture(
                        rt.texture.as_image_copy(),
                        fb_tex.as_image_copy(),
                        wgpu::Extent3d {
                            width: rt.width * self.scale,
                            height: rt.height * self.scale,
                            depth_or_array_layers: 1,
                        },
                    );
                    rt.feedback_populated = true;
                }
            }

            let mut i = 0;
            while i < batch.draws.len() {
                let rt_key = batch.draws[i].rt;
                let depth_key = batch.draws[i].depth;
                let mut end = i + 1;
                while end < batch.draws.len() && batch.draws[end].rt == rt_key && batch.draws[end].depth == depth_key {
                    end += 1;
                }
                let rt_load = if cleared_rts.contains(&rt_key) {
                    wgpu::LoadOp::Load
                } else {
                    cleared_rts.push(rt_key);
                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                };
                let depth_attach = depth_key.map(|dk| {
                    let d_load = if cleared_depths.contains(&dk) {
                        wgpu::LoadOp::Load
                    } else {
                        cleared_depths.push(dk);
                        wgpu::LoadOp::Clear(0.0)
                    };
                    wgpu::RenderPassDepthStencilAttachment {
                        view: &self.depths[&dk].view,
                        depth_ops: Some(wgpu::Operations { load: d_load, store: wgpu::StoreOp::Store }),
                        stencil_ops: None,
                    }
                });
                let rt = &self.rts[&rt_key];
                let (vp_w, vp_h) = ((rt.width * self.scale) as f32, (rt.height * self.scale) as f32);
                {
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("gs_replay_pass"),
                        color_attachments: &[Some(rt.color_attachment(rt_load))],
                        depth_stencil_attachment: depth_attach,
                        ..Default::default()
                    });
                    pass.set_viewport(0.0, 0.0, vp_w, vp_h, 0.0, 1.0);
                    pass.set_vertex_buffer(0, self.vertex_buf.slice(..));
                    pass.set_bind_group(3, &self.reproj_bg, &[]);

                    let mut cur_pipeline: Option<PipelineKey> = None;
                    let mut cur_scissor: Option<[u32; 4]> = None;
                    let mut cur_blend_const: Option<u32> = None;
                    let mut cur_sampler: Option<usize> = None;
                    let mut cur_tex_id: Option<u64> = None;
                    let mut cur_date_rt: Option<RtKey> = None;

                    for draw in &batch.draws[i..end] {
                        if cur_pipeline != Some(draw.pipeline) {
                            pass.set_pipeline(&self.pipelines[&draw.pipeline]);
                            cur_pipeline = Some(draw.pipeline);
                        }
                        if cur_scissor != Some(draw.scissor) {
                            pass.set_scissor_rect(draw.scissor[0], draw.scissor[1], draw.scissor[2], draw.scissor[3]);
                            cur_scissor = Some(draw.scissor);
                        }
                        let bc_bits = draw.blend_const.to_bits();
                        if cur_blend_const != Some(bc_bits) {
                            let c = f64::from(draw.blend_const);
                            pass.set_blend_constant(wgpu::Color { r: c, g: c, b: c, a: c });
                            cur_blend_const = Some(bc_bits);
                        }
                        if cur_date_rt != draw.date_rt {
                            match draw.date_rt.and_then(|rk| self.date_reproj_bgs.get(&rk)) {
                                Some(bg) => pass.set_bind_group(3, bg, &[]),
                                None => pass.set_bind_group(3, &self.reproj_bg, &[]),
                            }
                            cur_date_rt = draw.date_rt;
                        }
                        pass.set_bind_group(0, &self.uniform_bg, &[u_base + draw.uniform_offset]);
                        match &draw.tex {
                            TexSource::Dummy => {
                                if cur_tex_id != Some(0) {
                                    pass.set_bind_group(1, &self.dummy_tex_bg, &[]);
                                    cur_tex_id = Some(0);
                                }
                            }
                            TexSource::Bound(id, bg) => {
                                if cur_tex_id != Some(*id) {
                                    pass.set_bind_group(1, bg, &[]);
                                    cur_tex_id = Some(*id);
                                }
                            }
                            TexSource::Rt(rk) => {
                                pass.set_bind_group(1, &self.rts[rk].tex_bind_group, &[]);
                                cur_tex_id = None;
                            }
                            TexSource::Feedback(rk) => {
                                let fb_bg =
                                    self.rts.get(rk).and_then(|r| r.feedback_bg.as_ref()).unwrap_or(&self.dummy_tex_bg);
                                pass.set_bind_group(1, fb_bg, &[]);
                                cur_tex_id = None;
                            }
                        }
                        let si = usize::from(draw.sampler_idx);
                        if cur_sampler != Some(si) {
                            pass.set_bind_group(2, &self.sampler_bgs[si], &[]);
                            cur_sampler = Some(si);
                        }
                        if draw.pipeline.vu1 {
                            let inst = b_base + draw.vertex_start;
                            pass.draw(0..draw.vertex_end, inst..(inst + 1));
                        } else {
                            pass.draw((v_base + draw.vertex_start)..(v_base + draw.vertex_end), 0..1);
                        }
                    }
                }
                i = end;
            }
        }

        // Copy the displayed sub-rectangle into a presentation slot texture.
        let idx = self.present_idx;
        self.present_idx = (self.present_idx + 1) % self.present_ring.len();
        let need_alloc =
            self.present_ring[idx].as_ref().is_none_or(|s| s.width != frame.copy_w || s.height != frame.copy_h);
        if need_alloc {
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_replay_present"),
                size: wgpu::Extent3d { width: frame.copy_w, height: frame.copy_h, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_DST
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.present_ring[idx] = Some(PresentSlot {
                id: NEXT_TEXTURE_ID.fetch_add(1, Ordering::Relaxed),
                texture,
                view,
                width: frame.copy_w,
                height: frame.copy_h,
            });
        }
        let (slot_id, slot_tex, slot_view) = {
            let slot = self.present_ring[idx].as_ref().unwrap();
            (slot.id, slot.texture.clone(), slot.view.clone())
        };
        if let Some(rt) = self.rts.get(&frame.shown_rt) {
            let mut src = rt.texture.as_image_copy();
            src.origin = wgpu::Origin3d { x: frame.src_x, y: frame.src_y, z: 0 };
            encoder.copy_texture_to_texture(
                src,
                slot_tex.as_image_copy(),
                wgpu::Extent3d { width: frame.copy_w, height: frame.copy_h, depth_or_array_layers: 1 },
            );
        }
        self.queue.submit([encoder.finish()]);
        DisplayTexture {
            id: slot_id,
            texture: slot_tex,
            view: slot_view,
            width: frame.copy_w,
            height: frame.copy_h,
            uv: [0.0, 0.0, 1.0, 1.0],
        }
    }

    fn create_rt(&self, width: u32, height: u32) -> ReplayRt {
        let size = wgpu::Extent3d { width: width * self.scale, height: height * self.scale, depth_or_array_layers: 1 };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_replay_rt"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let tex_bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_replay_rt_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        let msaa_view = (self.msaa > 1).then(|| {
            let msaa = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("gs_replay_rt_msaa"),
                size,
                mip_level_count: 1,
                sample_count: self.msaa,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            msaa.create_view(&wgpu::TextureViewDescriptor::default())
        });
        ReplayRt {
            texture,
            view,
            msaa_view,
            tex_bind_group,
            feedback_tex: None,
            feedback_view: None,
            feedback_bg: None,
            feedback_populated: false,
            width,
            height,
        }
    }
}

fn create_gs_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    msaa: u32,
    key: PipelineKey,
) -> wgpu::RenderPipeline {
    let depth_stencil = key.has_depth.then(|| wgpu::DepthStencilState {
        format: wgpu::TextureFormat::Depth32Float,
        depth_write_enabled: Some(key.zwrite),
        depth_compare: Some(match key.ztest {
            0 => wgpu::CompareFunction::Never,
            1 => wgpu::CompareFunction::Always,
            2 => wgpu::CompareFunction::GreaterEqual,
            _ => wgpu::CompareFunction::Greater,
        }),
        stencil: wgpu::StencilState::default(),
        bias: wgpu::DepthBiasState::default(),
    });
    let vertex_layout = [Some(wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<GpuVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &[
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 32, shader_location: 2 },
            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 44, shader_location: 3 },
        ],
    })];
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(if key.vu1 { "gs_vu1_pipeline" } else { "gs_pipeline" }),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some(if key.vu1 { "vs_vu1" } else { "vs_main" }),
            compilation_options: Default::default(),
            buffers: if key.vu1 { &[] } else { &vertex_layout },
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
        depth_stencil,
        multisample: wgpu::MultisampleState { count: msaa, ..Default::default() },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: blend_state(key.blend),
                write_mask: wgpu::ColorWrites::from_bits_truncate(key.color_mask),
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

fn make_reproj_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("gs_reproj_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<ReprojParams>() as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<[[f32; 4]; 4]>() as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<Vu1BatchUniform>() as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(std::mem::size_of::<[f32; 4]>() as u64),
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

fn make_reproj_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    params_buf: &wgpu::Buffer,
    corr_buf: &wgpu::Buffer,
    vu1_batch_buf: &wgpu::Buffer,
    vu1_raw_buf: &wgpu::Buffer,
    dst_view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gs_reproj_bg"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: params_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 1, resource: corr_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 2, resource: vu1_batch_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 3, resource: vu1_raw_buf.as_entire_binding() },
            wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(dst_view) },
        ],
    })
}

fn make_identity_reproj(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
    vu1_batch_buf: &wgpu::Buffer,
    vu1_raw_buf: &wgpu::Buffer,
    dummy_view: &wgpu::TextureView,
) -> (wgpu::Buffer, wgpu::Buffer, wgpu::BindGroup) {
    let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gs_identity_reproj_params"),
        size: std::mem::size_of::<ReprojParams>() as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let corr_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("gs_identity_reproj_corr"),
        size: std::mem::size_of::<[[f32; 4]; 4]>() as u64,
        usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let rp = ReprojParams { proj: [0.0, 0.0, 0.0, 1.0] };
    queue.write_buffer(&params_buf, 0, bytemuck::bytes_of(&rp));
    queue.write_buffer(&corr_buf, 0, bytemuck::cast_slice(&[IDENTITY_MAT4]));
    queue.write_buffer(vu1_batch_buf, 0, bytemuck::cast_slice(&[Vu1BatchUniform::ZERO]));
    queue.write_buffer(vu1_raw_buf, 0, bytemuck::cast_slice(&[[0.0f32; 4]]));
    let bg = make_reproj_bg(device, layout, &params_buf, &corr_buf, vu1_batch_buf, vu1_raw_buf, dummy_view);
    (params_buf, corr_buf, bg)
}

fn make_mip_pipeline(device: &wgpu::Device) -> (wgpu::BindGroupLayout, wgpu::ComputePipeline) {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("gs_mip_shader"),
        source: wgpu::ShaderSource::Wgsl(MIP_SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("gs_mip_bgl"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::COMPUTE,
                ty: wgpu::BindingType::StorageTexture {
                    access: wgpu::StorageTextureAccess::WriteOnly,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    view_dimension: wgpu::TextureViewDimension::D2,
                },
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("gs_mip_layout"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("gs_mip_pipeline"),
        layout: Some(&layout),
        module: &shader,
        entry_point: Some("cs_mip"),
        compilation_options: Default::default(),
        cache: None,
    });
    (bgl, pipeline)
}

fn make_blit_pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    samples: u32,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("gs_blit_pipeline"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_blit"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState { count: samples, ..Default::default() },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_blit"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: wgpu::TextureFormat::Rgba8Unorm,
                blend: None,
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}

/// Which of the four `(Repeat|ClampToEdge)²` samplers a draw's wrap modes use.
fn sampler_index(params: &DrawParams) -> usize {
    usize::from(params.wrap_u[0] == 1) | usize::from(params.wrap_v[0] == 1) << 1
}

fn make_sampler_bgs(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, anisotropy: u16) -> [wgpu::BindGroup; 4] {
    std::array::from_fn(|i| {
        let mode = |clamp: bool| {
            if clamp { wgpu::AddressMode::ClampToEdge } else { wgpu::AddressMode::Repeat }
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("gs_aniso_sampler"),
            address_mode_u: mode(i & 1 != 0),
            address_mode_v: mode(i & 2 != 0),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: anisotropy,
            ..Default::default()
        });
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_sampler_bg"),
            layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Sampler(&sampler) }],
        })
    })
}

fn make_uniform_bg(device: &wgpu::Device, layout: &wgpu::BindGroupLayout, buffer: &wgpu::Buffer) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("gs_uniform_bg"),
        layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer,
                offset: 0,
                size: wgpu::BufferSize::new(std::mem::size_of::<DrawParams>() as u64),
            }),
        }],
    })
}

fn tex_source_eq(a: &TexSource, b: &TexSource) -> bool {
    match (a, b) {
        (TexSource::Dummy, TexSource::Dummy) => true,
        (TexSource::Bound(x, _), TexSource::Bound(y, _)) => x == y,
        (TexSource::Rt(x), TexSource::Rt(y)) => x == y,
        (TexSource::Feedback(x), TexSource::Feedback(y)) => x == y,
        _ => false,
    }
}

/// Returns `Some(merged)` if two `[x, y, w, h]` rectangles can be merged without
/// covering any pixel outside their exact set union (adjacent strips or containment).
fn try_exact_merge_rect(a: [u32; 4], b: [u32; 4]) -> Option<[u32; 4]> {
    let [ax, ay, aw, ah] = a;
    let [bx, by, bw, bh] = b;
    let (ax1, ay1) = (ax + aw, ay + ah);
    let (bx1, by1) = (bx + bw, by + bh);
    // Containment.
    if ax <= bx && ay <= by && ax1 >= bx1 && ay1 >= by1 {
        return Some(a);
    }
    if bx <= ax && by <= ay && bx1 >= ax1 && by1 >= ay1 {
        return Some(b);
    }
    // Same X span, vertically adjacent or overlapping.
    if ax == bx && aw == bw && ay <= by1 && by <= ay1 {
        let y0 = ay.min(by);
        let y1 = ay1.max(by1);
        return Some([ax, y0, aw, y1 - y0]);
    }
    // Same Y span, horizontally adjacent or overlapping.
    if ay == by && ah == bh && ax <= bx1 && bx <= ax1 {
        let x0 = ax.min(bx);
        let x1 = ax1.max(bx1);
        return Some([x0, ay, x1 - x0, ah]);
    }
    None
}

/// Whether a 2D `SPRITE` primitive (`kind == 6`) minifies its texture at the
/// current internal resolution `scale`, making mipmaps/AF relevant.
#[inline]
fn sprite_is_minified(v: &[Vertex; 3], uv_mode: bool, tw: f32, th: f32, scale: u32) -> bool {
    let s = scale as f32;
    let dx = ((v[1].x - v[0].x).abs() as f32 / 16.0) * s;
    let dy = ((v[1].y - v[0].y).abs() as f32 / 16.0) * s;
    let (du, dv) = if uv_mode {
        ((v[1].u - v[0].u).abs(), (v[1].v - v[0].v).abs())
    } else {
        let q = v[1].q.abs();
        if q == 0.0 {
            return false;
        }
        (((v[1].s - v[0].s) * tw / q).abs(), ((v[1].t - v[0].t) * th / q).abs())
    };
    du > dx * 1.01 || dv > dy * 1.01
}

#[inline]
fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// Logical screen-space bounding box `[min_x, min_y, max_x, max_y]` of a primitive,
/// clipped to the active GS scissor `[x0, x1, y0, y1]`.
fn prim_screen_rect(verts: &[GpuVertex], scissor: [i32; 4]) -> [f32; 4] {
    let mut min_x = f32::INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for v in verts {
        min_x = min_x.min(v.pos[0]);
        min_y = min_y.min(v.pos[1]);
        max_x = max_x.max(v.pos[0]);
        max_y = max_y.max(v.pos[1]);
    }
    let sx0 = scissor[0].max(0) as f32;
    let sy0 = scissor[2].max(0) as f32;
    let sx1 = (scissor[1] + 1).max(0) as f32;
    let sy1 = (scissor[3] + 1).max(0) as f32;
    [min_x.max(sx0), min_y.max(sy0), max_x.min(sx1), max_y.min(sy1)]
}

/// Logical RT pixel bounds `[min_x, min_y, max_x, max_y]` sampled by `verts`
/// when reading from the current RT at page offset `(x_off, y_off)`.
#[allow(clippy::too_many_arguments)]
fn feedback_sample_rect(
    verts: &[GpuVertex],
    x_off: f32,
    y_off: f32,
    tw: f32,
    th: f32,
    decode_w: f32,
    decode_h: f32,
    wrap_u: [i32; 4],
    wrap_v: [i32; 4],
    bilinear: bool,
) -> [f32; 4] {
    let mut u_min = f32::INFINITY;
    let mut u_max = f32::NEG_INFINITY;
    let mut v_min = f32::INFINITY;
    let mut v_max = f32::NEG_INFINITY;
    for v in verts {
        if v.tex[2] == 0.0 || !v.tex[2].is_finite() {
            return [x_off, y_off, x_off + decode_w, y_off + decode_h];
        }
        let u = v.tex[0] / v.tex[2];
        let vt = v.tex[1] / v.tex[2];
        u_min = u_min.min(u);
        u_max = u_max.max(u);
        v_min = v_min.min(vt);
        v_max = v_max.max(vt);
    }
    let pad = if bilinear { 1.0 } else { 0.0 };
    let axis = |min_c: f32, max_c: f32, off: f32, size: f32, dec: f32, wrap: [i32; 4]| -> (f32, f32) {
        match wrap[0] {
            1 => (off + (min_c - pad).clamp(0.0, size), off + (max_c + pad).clamp(0.0, size)),
            2 => {
                let lo = wrap[2] as f32;
                let hi = (wrap[3] + 1) as f32;
                (off + (min_c - pad).clamp(lo, hi), off + (max_c + pad).clamp(lo, hi))
            }
            0 if min_c >= 0.0 && max_c <= size => {
                (off + (min_c - pad).clamp(0.0, size), off + (max_c + pad).clamp(0.0, size))
            }
            _ => (off, off + dec),
        }
    };
    let (x0, x1) = axis(u_min, u_max, x_off, tw, decode_w, wrap_u);
    let (y0, y1) = axis(v_min, v_max, y_off, th, decode_h, wrap_v);
    [x0, y0, x1, y1]
}

fn for_each_page((first, count): (u32, u32), mut f: impl FnMut(usize)) {
    let n = count.min(memory::PAGES);
    for i in 0..n {
        f(((first + i) % memory::PAGES) as usize);
    }
}

fn pages_overlap((a0, an): (u32, u32), (b0, bn): (u32, u32)) -> bool {
    if an == 0 || bn == 0 {
        return false;
    }
    if an >= memory::PAGES || bn >= memory::PAGES {
        return true;
    }
    let a0 = a0 % memory::PAGES;
    let b0 = b0 % memory::PAGES;
    let d_ab = (b0 + memory::PAGES - a0) % memory::PAGES;
    let d_ba = (a0 + memory::PAGES - b0) % memory::PAGES;
    d_ab < an || d_ba < bn
}

/// Size of the texture uploaded for `key`: the replacement's, else the decoded one.
fn texel_size(key: &TexCacheKey, hd: Option<&HdImage>) -> (u32, u32) {
    hd.map_or((key.decode_w, key.decode_h), |img| (img.width, img.height))
}

fn hd_scale(key: &TexCacheKey, hd: Option<&HdImage>) -> [i32; 2] {
    hd.and_then(|img| img.scale_for(key.decode_w, key.decode_h)).map_or([1, 1], |(sx, sy)| [sx as i32, sy as i32])
}

fn full_mip_count(w: u32, h: u32) -> u32 {
    wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 }.max_mips(wgpu::TextureDimension::D2)
}

fn decode_texture(mem: &LocalMemory, clut: &Clut, key: &TexCacheKey, csa: u32, out: &mut Vec<u8>) {
    let sw = Swizzle::new(key.psm, key.tbp, key.tbw);
    let texa = Texa::new(key.texa);
    let is_indexed = key.psm & 7 >= 3;
    let bits = psm::bits(key.psm);
    let total = (key.decode_w * key.decode_h * 4) as usize;
    out.resize(total, 0);
    let dst = out.as_chunks_mut::<4>().0;
    let mut i = 0usize;
    if is_indexed {
        if key.cpsm == psm::CT32 {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    dst[i] = clut.colour32((csa + v) as usize).to_le_bytes();
                    i += 1;
                });
            }
        } else {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    dst[i] = texa.rgb16(u32::from(clut.half16((csa + v) as usize))).to_le_bytes();
                    i += 1;
                });
            }
        }
    } else {
        match bits {
            24 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = texa.rgb24(v).to_le_bytes();
                        i += 1;
                    });
                }
            }
            16 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = texa.rgb16(v).to_le_bytes();
                        i += 1;
                    });
                }
            }
            _ => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        dst[i] = v.to_le_bytes();
                        i += 1;
                    });
                }
            }
        }
    }
}

fn fb_to_rgba(fpsm: u32, value: u32) -> u32 {
    match psm::bits(fpsm) {
        24 => (value & 0xFF_FFFF) | 0x8000_0000,
        16 => {
            let ch = |shift: u32| ((value >> shift) & 0x1F) << 3;
            ch(0) | ch(5) << 8 | ch(10) << 16 | ((value >> 15) & 1) << 31
        }
        _ => value,
    }
}

fn rgba_to_rgb16(c: u32) -> u32 {
    ((c >> 3) & 0x1F) | ((c >> 11) & 0x1F) << 5 | ((c >> 19) & 0x1F) << 10 | ((c >> 31) & 1) << 15
}

fn color_mask_from_fbmsk(fbmsk: u32, fpsm: u32) -> u32 {
    let mut mask = wgpu::ColorWrites::empty();
    if fbmsk & 0x0000_00FF != 0x0000_00FF {
        mask |= wgpu::ColorWrites::RED;
    }
    if fbmsk & 0x0000_FF00 != 0x0000_FF00 {
        mask |= wgpu::ColorWrites::GREEN;
    }
    if fbmsk & 0x00FF_0000 != 0x00FF_0000 {
        mask |= wgpu::ColorWrites::BLUE;
    }
    if psm::bits(fpsm) != 24 && fbmsk & 0xFF00_0000 != 0xFF00_0000 {
        mask |= wgpu::ColorWrites::ALPHA;
    }
    mask.bits()
}

fn unpack_rgba(c: u32) -> [f32; 4] {
    [(c & 0xFF) as f32, ((c >> 8) & 0xFF) as f32, ((c >> 16) & 0xFF) as f32, ((c >> 24) & 0xFF) as f32]
}

#[allow(clippy::too_many_arguments)]
fn build_vertices(
    out: &mut [GpuVertex; 6],
    kind: u64,
    v: &[Vertex; 3],
    offset: (i32, i32),
    textured: bool,
    uv_mode: bool,
    gouraud: bool,
    tw: f32,
    th: f32,
    max_z: f32,
    prov: f32,
) -> usize {
    let make_v = |vert: &Vertex, flat_rgba: u32| -> GpuVertex {
        let x = (vert.x - offset.0) as f32 / 16.0;
        let y = (vert.y - offset.1) as f32 / 16.0;
        let z = (vert.z as f32).min(max_z);
        let tex = if !textured {
            [0.0, 0.0, 1.0]
        } else if uv_mode {
            [vert.u, vert.v, 1.0]
        } else {
            [vert.s * tw, vert.t * th, vert.q]
        };
        GpuVertex {
            pos: [x, y, z, prov],
            color: unpack_rgba(if gouraud { vert.rgba } else { flat_rgba }),
            tex,
            fog: f32::from(vert.fog),
        }
    };

    match kind {
        0 => {
            let mut v0 = make_v(&v[0], v[0].rgba);
            v0.pos[0] = ((v[0].x - offset.0 + 8) >> 4) as f32;
            v0.pos[1] = ((v[0].y - offset.1 + 8) >> 4) as f32;
            let (x0, y0) = (v0.pos[0], v0.pos[1]);
            let mut v1 = v0;
            v1.pos[0] = x0 + 1.0;
            let mut v2 = v0;
            v2.pos[1] = y0 + 1.0;
            let mut v3 = v0;
            v3.pos[0] = x0 + 1.0;
            v3.pos[1] = y0 + 1.0;
            out[0] = v0;
            out[1] = v1;
            out[2] = v2;
            out[3] = v1;
            out[4] = v3;
            out[5] = v2;
            6
        }
        1 | 2 => {
            let a = make_v(&v[0], v[1].rgba);
            let b = make_v(&v[1], v[1].rgba);
            let dx = b.pos[0] - a.pos[0];
            let dy = b.pos[1] - a.pos[1];
            let len = (dx * dx + dy * dy).sqrt();
            if len == 0.0 {
                return 0;
            }
            let nx = -dy / len * 0.5;
            let ny = dx / len * 0.5;
            let shift = |mut vert: GpuVertex, sx: f32, sy: f32| {
                vert.pos[0] += sx;
                vert.pos[1] += sy;
                vert
            };
            let a0 = shift(a, -nx, -ny);
            let a1 = shift(a, nx, ny);
            let b0 = shift(b, -nx, -ny);
            let b1 = shift(b, nx, ny);
            out[0] = a0;
            out[1] = b0;
            out[2] = a1;
            out[3] = b0;
            out[4] = b1;
            out[5] = a1;
            6
        }
        3..=5 => {
            let flat = v[2].rgba;
            out[0] = make_v(&v[0], flat);
            out[1] = make_v(&v[1], flat);
            out[2] = make_v(&v[2], flat);
            3
        }
        6 => {
            let (a, b) = (&v[0], &v[1]);
            let x0 = (a.x - offset.0) as f32 / 16.0;
            let y0 = (a.y - offset.1) as f32 / 16.0;
            let x1 = (b.x - offset.0) as f32 / 16.0;
            let y1 = (b.y - offset.1) as f32 / 16.0;
            if x0 == x1 || y0 == y1 {
                return 0;
            }
            // A sprite takes Q, colour, Z and fog from its second vertex.
            let (u0, v0, u1, v1) = if !textured {
                (0.0, 0.0, 0.0, 0.0)
            } else if uv_mode {
                (a.u, a.v, b.u, b.v)
            } else {
                let q = b.q;
                (a.s * tw / q, a.t * th / q, b.s * tw / q, b.t * th / q)
            };
            let z = (b.z as f32).min(max_z);
            let color = unpack_rgba(b.rgba);
            let fog = f32::from(b.fog);
            let tl = GpuVertex { pos: [x0, y0, z, prov], color, tex: [u0, v0, 1.0], fog };
            let tr = GpuVertex { pos: [x1, y0, z, prov], color, tex: [u1, v0, 1.0], fog };
            let bl = GpuVertex { pos: [x0, y1, z, prov], color, tex: [u0, v1, 1.0], fog };
            let br = GpuVertex { pos: [x1, y1, z, prov], color, tex: [u1, v1, 1.0], fog };
            out[0] = tl;
            out[1] = tr;
            out[2] = bl;
            out[3] = tr;
            out[4] = br;
            out[5] = bl;
            6
        }
        _ => 0,
    }
}

/// Maps PS2 GS `(A - B) * C / 128 + D` blend parameters to a hardware blend
/// pipeline state and shader premultiplication mode.
fn classify_blend(a: u32, b: u32, c: u32, d: u32) -> (BlendKind, u32) {
    let a = a.min(2);
    let b = b.min(2);
    let c = c.min(2);
    let d = d.min(2);
    if a == b {
        return match d {
            0 => (BlendKind::Replace, PREMUL_NONE),
            1 => (BlendKind::KeepDst, PREMUL_NONE),
            _ => (BlendKind::Zero, PREMUL_NONE),
        };
    }
    match (a, b, c, d) {
        (0, 1, 0, 1) => (BlendKind::AlphaBlend, PREMUL_ALPHA_SCALE),
        (0, 1, 1, 1) => (BlendKind::DstAlphaBlend, PREMUL_NONE),
        (0, 1, 2, 1) => (BlendKind::ConstBlend, PREMUL_NONE),
        (0, 2, 0, 1) => (BlendKind::Additive, PREMUL_SRC_ALPHA),
        (0, 2, 1, 1) => (BlendKind::DstAlphaAdd, PREMUL_NONE),
        (0, 2, 2, 1) => (BlendKind::Additive, PREMUL_FIX),
        (2, 0, 0, 1) => (BlendKind::Subtractive, PREMUL_SRC_ALPHA),
        (2, 0, 1, 1) => (BlendKind::DstAlphaSub, PREMUL_NONE),
        (2, 0, 2, 1) => (BlendKind::Subtractive, PREMUL_FIX),
        (0, 2, 0, 2) => (BlendKind::Replace, PREMUL_SRC_ALPHA),
        (0, 2, 2, 2) => (BlendKind::Replace, PREMUL_FIX),
        (0, 2, 0, 0) => (BlendKind::Replace, PREMUL_ONE_PLUS_ALPHA),
        (1, 0, 0, 0) => (BlendKind::InvAlphaBlend, PREMUL_ALPHA_SCALE),
        (1, 0, 1, 0) => (BlendKind::InvDstAlphaBlend, PREMUL_NONE),
        (1, 0, 2, 0) => (BlendKind::InvConstBlend, PREMUL_NONE),
        (1, 2, 0, 0) => (BlendKind::OnePlusDstSrcAlpha, PREMUL_ALPHA_SCALE),
        (1, 2, 2, 0) => (BlendKind::OnePlusDstConst, PREMUL_NONE),
        (1, 2, 0, 2) => (BlendKind::DstMulSrcAlpha, PREMUL_ALPHA_SCALE),
        (1, 2, 2, 2) => (BlendKind::DstMulConst, PREMUL_NONE),
        (2, 1, 0, 1) => (BlendKind::DstMulInvSrcAlpha, PREMUL_ALPHA_SCALE),
        (2, 1, 2, 1) => (BlendKind::DstMulInvConst, PREMUL_NONE),
        _ => (BlendKind::AlphaBlend, PREMUL_ALPHA_SCALE),
    }
}

fn blend_state(kind: BlendKind) -> Option<wgpu::BlendState> {
    use wgpu::{BlendComponent, BlendFactor, BlendOperation, BlendState};
    // `PREMUL_ALPHA_SCALE` blends output `a_out = clamp(col.a / 128, 0, 1)` for
    // hardware `SrcAlpha` color blending. Multiplying the alpha channel by the
    // blend constant `128 / 255` restores the exact un-doubled PS2 alpha byte
    // in the framebuffer without requiring dual-source blending.
    let alpha = match kind {
        BlendKind::AlphaBlend
        | BlendKind::InvAlphaBlend
        | BlendKind::OnePlusDstSrcAlpha
        | BlendKind::DstMulSrcAlpha
        | BlendKind::DstMulInvSrcAlpha => BlendComponent {
            src_factor: BlendFactor::Constant,
            dst_factor: BlendFactor::Zero,
            operation: BlendOperation::Add,
        },
        _ => BlendComponent::REPLACE,
    };
    let color = match kind {
        BlendKind::Replace => return None,
        BlendKind::AlphaBlend => BlendComponent {
            src_factor: BlendFactor::SrcAlpha,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::InvAlphaBlend => BlendComponent {
            src_factor: BlendFactor::OneMinusSrcAlpha,
            dst_factor: BlendFactor::SrcAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::Additive => BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Add,
        },
        BlendKind::Subtractive => BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::ReverseSubtract,
        },
        BlendKind::ConstBlend => BlendComponent {
            src_factor: BlendFactor::Constant,
            dst_factor: BlendFactor::OneMinusConstant,
            operation: BlendOperation::Add,
        },
        BlendKind::InvConstBlend => BlendComponent {
            src_factor: BlendFactor::OneMinusConstant,
            dst_factor: BlendFactor::Constant,
            operation: BlendOperation::Add,
        },
        BlendKind::OnePlusDstSrcAlpha => BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::SrcAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::OnePlusDstConst => BlendComponent {
            src_factor: BlendFactor::One,
            dst_factor: BlendFactor::Constant,
            operation: BlendOperation::Add,
        },
        BlendKind::DstMulSrcAlpha => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::SrcAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::DstMulConst => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::Constant,
            operation: BlendOperation::Add,
        },
        BlendKind::DstMulInvSrcAlpha => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::OneMinusSrcAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::DstMulInvConst => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::OneMinusConstant,
            operation: BlendOperation::Add,
        },
        BlendKind::DstAlphaBlend => BlendComponent {
            src_factor: BlendFactor::DstAlpha,
            dst_factor: BlendFactor::OneMinusDstAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::InvDstAlphaBlend => BlendComponent {
            src_factor: BlendFactor::OneMinusDstAlpha,
            dst_factor: BlendFactor::DstAlpha,
            operation: BlendOperation::Add,
        },
        BlendKind::DstAlphaAdd => BlendComponent {
            src_factor: BlendFactor::DstAlpha,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Add,
        },
        BlendKind::DstAlphaSub => BlendComponent {
            src_factor: BlendFactor::DstAlpha,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::ReverseSubtract,
        },
        BlendKind::KeepDst => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::One,
            operation: BlendOperation::Add,
        },
        BlendKind::Zero => BlendComponent {
            src_factor: BlendFactor::Zero,
            dst_factor: BlendFactor::Zero,
            operation: BlendOperation::Add,
        },
    };
    Some(BlendState { color, alpha })
}

const GS_SHADER: &str = r"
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
";

const MIP_SHADER: &str = r"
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
";

const BLIT_SHADER: &str = r"
@group(0) @binding(0) var blit_tex: texture_2d<f32>;
@group(0) @binding(1) var blit_sampler: sampler;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

@vertex
fn vs_blit(@builtin(vertex_index) i: u32) -> Varyings {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Varyings;
    out.position = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    out.uv = uv;
    return out;
}

@fragment
fn fs_blit(in: Varyings) -> @location(0) vec4<f32> {
    return textureSample(blit_tex, blit_sampler, in.uv);
}
";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gs::Gs;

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
                assert!(
                    (r - (x as i32 - 32) * 4).abs() <= 4 && (g - y as i32 * 4).abs() <= 4,
                    "AF at ({x}, {y}): {p:06X}"
                );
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
                    layout: wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(padded),
                        rows_per_image: Some(h),
                    },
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
            let p =
                [project(m, [x0, y0, z]), project(m, [x1, y0, z]), project(m, [x0, y1, z]), project(m, [x1, y1, z])];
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
            [
                [m[0], m[1], m[2], m[3]],
                [m[4], m[5], m[6], m[7]],
                [m[8], m[9], m[10], m[11]],
                [m[12], m[13], m[14], m[15]],
            ]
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
                raw_verts: &unlit_raw,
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
                raw_verts: &lit_raw,
            },
            (0.0, 0.0, 1.0 / 500.0),
            0x8064_7800,
        ));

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
                raw_verts: &view_verts,
            },
            (0.0, 0.0, 1.0 / 500.0),
            0x80F0_DC00,
        ));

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
}
