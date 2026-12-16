use std::sync::OnceLock;
use std::sync::atomic::AtomicU64;
use std::time::Instant;

pub(super) const UNIFORM_STRIDE: usize = 256;
pub(super) const MAX_BATCH_VERTICES: usize = 262_144;
pub(super) const MAX_VU1_BATCHES: usize = 8192;
const _: () = assert!(MAX_VU1_BATCHES <= u16::MAX as usize);
pub(super) const MAX_VU1_RAW_VERTS: usize = 262_144;
pub(super) const MAX_TEX_CACHE: usize = 1024;
pub(super) const MAX_TEX_POOL: usize = 256;
pub(super) const MAX_BLIT_STAGING_POOL: usize = 32;

pub(super) static NEXT_TEXTURE_ID: AtomicU64 = AtomicU64::new(1);

pub(crate) fn gs_stats_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("ER_GS_STATS").is_some_and(|v| v != "0" && !v.is_empty()))
}

#[derive(Default)]
pub(super) struct GsStats {
    pub(super) window_start: Option<Instant>,
    pub(super) vblanks: u32,
    pub(super) flips: u32,
    pub(super) last_shown_bp: Option<u32>,
    pub(super) flushes: u32,
    pub(super) render_passes: u32,
    pub(super) draws: u32,
    pub(super) verts: u64,
    pub(super) mip_passes: u32,
    pub(super) rt_blits: u32,
    pub(super) rt_strips_coalesced: u32,
    pub(super) readbacks: u32,
    pub(super) tex_allocs: u32,
    pub(super) tex_pool_hits: u32,
    pub(super) tex_decodes: u32,
    pub(super) feedback_copies: u32,
    pub(super) feedback_reuses: u32,
    pub(super) fb_miss_invalid: u32,
    pub(super) fb_miss_overlap: u32,
    pub(super) strip_verts: u64,
    pub(super) flush_ns: u64,
    pub(super) dec_ns: u64,
}

impl GsStats {
    pub(super) fn on_frame(&mut self, shown_bp: u32) {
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
pub(super) struct GpuVertex {
    pub(super) pos: [f32; 4],
    pub(super) color: [f32; 4],
    pub(super) tex: [f32; 3],
    pub(super) fog: f32,
}

const _: () = assert!(std::mem::size_of::<GpuVertex>() == 48);

pub(super) const FLAG_TEXTURED: u32 = 1 << 0;
pub(super) const FLAG_BILINEAR: u32 = 1 << 1;
pub(super) const FLAG_FOG: u32 = 1 << 2;
pub(super) const FLAG_TCC: u32 = 1 << 3;
pub(super) const FLAG_FBA: u32 = 1 << 4;
pub(super) const FLAG_ALPHA_TEST: u32 = 1 << 5;
pub(super) const FLAG_ALPHA_INVERT: u32 = 1 << 6;
pub(super) const FLAG_COLCLAMP: u32 = 1 << 7;
pub(super) const FLAG_TFX_SHIFT: u32 = 8;
pub(super) const FLAG_ATST_SHIFT: u32 = 10;
pub(super) const FLAG_PREMUL_SHIFT: u32 = 13;
/// Sample with the hardware anisotropic sampler instead of PS2 bilinear.
pub(super) const FLAG_HW_SAMPLE: u32 = 1 << 16;
/// Textured draw using perspective `STQ` (so `in.tex.z` is genuine `Q = 1/w`).
pub(super) const FLAG_STQ: u32 = 1 << 17;
/// Destination alpha test enabled (`TEST.DATE`).
pub(super) const FLAG_DATE: u32 = 1 << 18;
/// Destination alpha test match value (`TEST.DATM`).
pub(super) const FLAG_DATM: u32 = 1 << 19;
/// PABE unblended pass: discard pixels with source alpha bit 7 set (`a >= 128`).
pub(super) const FLAG_PABE_PASS: u32 = 1 << 20;
/// PABE blended pass: discard pixels with source alpha bit 7 clear (`a < 128`).
pub(super) const FLAG_PABE_BLEND: u32 = 1 << 21;

pub(super) const PREMUL_NONE: u32 = 0;
pub(super) const PREMUL_SRC_ALPHA: u32 = 1;
pub(super) const PREMUL_FIX: u32 = 2;
pub(super) const PREMUL_ALPHA_SCALE: u32 = 3;
pub(super) const PREMUL_ONE_PLUS_ALPHA: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct DrawParams {
    /// `[rt_w, rt_h, max_z, tex_scale]`
    pub(super) viewport: [f32; 4],
    /// `[flags, aref, fix, fog_rgb]`
    pub(super) flags: [u32; 4],
    /// `[mode, size, min, max]`
    pub(super) wrap_u: [i32; 4],
    /// `[mode, size, min, max]`
    pub(super) wrap_v: [i32; 4],
    /// `[tex_w, tex_h, res_scale, msaa]`
    pub(super) tex_dim: [i32; 4],
    /// `[x_off, y_off, 0, 0]` in physical texels (for sampling a sub-region of an RT).
    pub(super) tex_off: [i32; 4],
    /// `[sx, sy, 0, 0]`: texels per PS2 texel of an HD replacement, else 1.
    pub(super) tex_hd: [i32; 4],
}

const _: () = assert!(std::mem::size_of::<DrawParams>() == 112);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct RtKey {
    pub(super) fbp: u32,
    pub(super) fbw: u32,
    pub(super) psm: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct DepthKey {
    pub(super) zbp: u32,
    pub(super) fbw: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum BlendKind {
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
pub(super) struct PipelineKey {
    pub(super) ztest: u8,
    pub(super) zwrite: bool,
    pub(super) has_depth: bool,
    pub(super) blend: BlendKind,
    pub(super) color_mask: u32,
    /// True for the native GPU `vs_vu1` vertex-pulling pipeline (`CODE_000`/`200`/`400`).
    pub(super) vu1: bool,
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
    /// Raw VU1 input quadwords (`n_verts * stride`, unconverted VU float bits).
    pub raw_verts: &'a [[u32; 4]],
}

/// GPU storage layout for one `vs_vu1` batch (240 bytes, matches WGSL `Vu1Batch`).
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub(super) struct Vu1BatchUniform {
    pub(super) c_mat: [[f32; 4]; 4],
    pub(super) n_mat: [[f32; 4]; 3],
    pub(super) light_col: [[f32; 4]; 3],
    pub(super) ambient: [f32; 4],
    pub(super) point_pos: [f32; 4],
    pub(super) point_col: [f32; 4],
    pub(super) fog_tex: [f32; 4],
    /// `[raw_base_qword, variant | (kind << 2) | (fan << 5) | (gouraud << 6) | (textured << 7), prov, n_verts]`
    pub(super) meta: [u32; 4],
}

const _: () = assert!(std::mem::size_of::<Vu1BatchUniform>() == 240);

impl Vu1BatchUniform {
    pub(super) const ZERO: Self = Vu1BatchUniform {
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
pub(super) struct TexCacheKey {
    pub(super) tbp: u32,
    pub(super) tbw: u32,
    pub(super) psm: u32,
    pub(super) decode_w: u32,
    pub(super) decode_h: u32,
    pub(super) clut_hash: u64,
    pub(super) cpsm: u32,
    pub(super) texa: u64,
}

pub(super) struct PooledTexture {
    pub(super) id: u64,
    pub(super) texture: wgpu::Texture,
    pub(super) bind_group: wgpu::BindGroup,
    /// Pre-built compute mipmap bind groups (`level - 1 -> level`) and target dimensions.
    pub(super) mip_dispatches: Vec<(wgpu::BindGroup, u32, u32)>,
}

pub(super) struct CachedTexture {
    pub(super) res: PooledTexture,
    pub(super) built_gen: u64,
    /// Last `gen_clock` at which `built_gen == max_page_gen(pages)` was confirmed.
    pub(super) validated_clock: u64,
    pub(super) last_used: u64,
    /// `flush_serial` of the batch that last bound `res.bind_group`.
    pub(super) in_flight_flush: u64,
    /// Whether mip levels `1..` match the current level-0 pixels.
    pub(super) mips_valid: bool,
    /// `frame_clock` when its pages last changed under it and it was decoded again.
    pub(super) last_rebuild: Option<u64>,
    /// Texels per PS2 texel `[sx, sy]`: above 1 for an HD replacement.
    pub(super) hd: [i32; 2],
    /// True while a background HD texture pack decode is in flight for this texture.
    pub(super) hd_pending: bool,
}

impl CachedTexture {
    /// Rebuilt on consecutive frames (an animated texture): mip chains are
    /// skipped until it settles, instead of regenerating them every frame.
    pub(super) fn volatile(&self, frame_clock: u64) -> bool {
        self.last_rebuild.is_some_and(|f| f + 2 > frame_clock)
    }
}

pub(super) struct PendingMip {
    pub(super) _texture: wgpu::Texture,
    pub(super) dispatches: Vec<(wgpu::BindGroup, u32, u32)>,
}

pub(super) struct PendingCopy {
    pub(super) src_rt: RtKey,
    pub(super) src_x: u32,
    pub(super) src_y: u32,
    pub(super) dst: wgpu::Texture,
    pub(super) width: u32,
    pub(super) height: u32,
}

pub(super) struct LastVu1Tex {
    /// Set only for a single-pass draw with Q-independent texture state.
    pub(super) reusable_prim: Option<u64>,
    pub(super) tex0: u64,
    pub(super) tex1: u64,
    pub(super) clamp: u64,
    pub(super) texa: u64,
    pub(super) clut_hash: u64,
    pub(super) gen_clock: u64,
    pub(super) flags_bits: u32,
    pub(super) tex_source: TexSource,
    pub(super) wrap_u: [i32; 4],
    pub(super) wrap_v: [i32; 4],
    pub(super) tex_dim: [i32; 4],
}

pub(super) struct FeedbackSnapshot {
    pub(super) id: u64,
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    pub(super) bind_group: wgpu::BindGroup,
    /// True while this snapshot reflects the RT prior to the current run of feedback draws.
    pub(super) valid: bool,
    /// Logical GS pixel bounds `[min_x, min_y, max_x, max_y]` written to the RT since
    /// this snapshot was captured (`None` = nothing written yet).
    pub(super) dirty_rect: Option<[f32; 4]>,
}

pub(super) struct RenderTarget {
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    /// With MSAA, where drawing goes; it resolves into `view` after every pass,
    /// so whatever writes `texture` must write this too.
    pub(super) msaa_view: Option<wgpu::TextureView>,
    pub(super) tex_bind_group: wgpu::BindGroup,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pages: (u32, u32),
    pub(super) gpu_dirty: bool,
    pub(super) cpu_gen: u64,
    /// Deferred CPU->GPU upload rects `[x0, y0, w, h]`, coalesced across adjacent strips.
    pub(super) pending_blits: Vec<[u32; 4]>,
    /// Reusable full-RT snapshot for self-sampling feedback loops (coalesces non-overlapping strips).
    pub(super) feedback_snap: Option<FeedbackSnapshot>,
}

impl RenderTarget {
    pub(super) fn color_attachment(&self) -> wgpu::RenderPassColorAttachment<'_> {
        self.color_attachment_with(wgpu::LoadOp::Load)
    }

    pub(super) fn color_attachment_with(&self, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPassColorAttachment<'_> {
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

pub(super) struct DepthTarget {
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    pub(super) width: u32,
    pub(super) height: u32,
}

#[derive(Clone)]
pub(super) enum TexSource {
    Dummy,
    /// Bound GPU texture (`(unique_id, bind_group)`), safe across mid-frame VRAM overwrites.
    Bound(u64, wgpu::BindGroup),
    Rt(RtKey),
    /// Reusable full-RT snapshot for self-sampling feedback draws.
    Feedback(RtKey),
}

#[derive(Clone)]
pub(super) struct PendingDraw {
    pub(super) rt: RtKey,
    pub(super) depth: Option<DepthKey>,
    pub(super) pipeline: PipelineKey,
    pub(super) scissor: [u32; 4],
    pub(super) blend_const: f32,
    pub(super) tex: TexSource,
    /// When `TEST.DATE` is active, the RT whose feedback snapshot provides destination alpha.
    pub(super) date_rt: Option<RtKey>,
    pub(super) uniform_offset: u32,
    pub(super) vertex_start: u32,
    pub(super) vertex_end: u32,
    /// Consecutive VU1 batches sharing a draw. Ordinary draws use one.
    pub(super) instances: u16,
    pub(super) sampler_idx: u8,
}

pub(super) struct FastDrawCache {
    pub(super) attributes: u64,
    pub(super) offset: (i32, i32),
    pub(super) textured: bool,
    pub(super) uv_mode: bool,
    pub(super) gouraud: bool,
    pub(super) tex_w_f: f32,
    pub(super) tex_h_f: f32,
    pub(super) max_z: f32,
    pub(super) q_dependent: bool,
    /// Set when AF is on and bilinear `REPEAT`/`CLAMP` sprites may need mipmaps if minified.
    pub(super) check_sprite_min: bool,
    pub(super) hw_sample_active: bool,
    pub(super) rt_key: RtKey,
    pub(super) scissor: [i32; 4],
    pub(super) writes_color: bool,
    /// Fallback provenance when `self.provenance == 0` (`1.0` for depth-tested 3D, `0.0` for 2D/sprites).
    pub(super) fallback_prov: f32,
}

/// One flushed batch of GPU commands captured for high-refresh presentation replay.
pub(super) struct RecordedBatch {
    pub(super) copies: Vec<RtKey>,
    pub(super) draws: Vec<PendingDraw>,
    pub(super) vertices: Vec<GpuVertex>,
    pub(super) uniforms: Vec<u8>,
    pub(super) vu1_batches: Vec<Vu1BatchUniform>,
    pub(super) vu1_raw_verts: Vec<[f32; 4]>,
}

/// An immutable, self-contained 60 Hz frame captured by [`GpuGs`] for interpolated
/// high-refresh replay on the window thread via [`SceneReplayer`].
pub struct RecordedFrame {
    pub(super) id: u64,
    pub(super) batches: Vec<RecordedBatch>,
    pub(super) shown_rt: RtKey,
    pub(super) src_x: u32,
    pub(super) src_y: u32,
    pub(super) copy_w: u32,
    pub(super) copy_h: u32,
    pub(super) scale: u32,
    pub(super) msaa: u32,
    pub(super) anisotropy: u16,
    pub(super) rts: Vec<(RtKey, u32, u32)>,
    pub(super) depths: Vec<(DepthKey, u32, u32)>,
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
pub(super) struct ReprojParams {
    /// `[az, cz, active (0.0/1.0), matrix_count]`
    pub(super) proj: [f32; 4],
}

pub(super) const IDENTITY_MAT4: [[f32; 4]; 4] =
    [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]];

pub(super) struct PresentSlot {
    pub(super) id: u64,
    pub(super) texture: wgpu::Texture,
    pub(super) view: wgpu::TextureView,
    pub(super) width: u32,
    pub(super) height: u32,
}
