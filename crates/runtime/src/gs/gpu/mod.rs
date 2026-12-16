//! Hardware-accelerated PS2 GS renderer built on `wgpu`.
//!
//! Draws primitives into per-framebuffer `Rgba8Unorm` render targets (with
//! optional integer resolution scaling `1×..=4×` and 4× MSAA) and
//! `Depth32Float` depth buffers, decoding textures lazily from [`LocalMemory`] + [`Clut`] into a
//! page-generation-tracked GPU texture cache. With anisotropic filtering on,
//! decoded textures also get a mip chain and bilinear draws that wrap the way
//! hardware samplers do use them.

mod draw;
mod pipeline;
mod replay;
mod targets;
mod textures;
mod types;

#[cfg(test)]
mod tests;

pub use replay::SceneReplayer;
pub(crate) use types::gs_stats_enabled;
pub use types::{DisplayTexture, RecordedFrame, Vu1BatchDesc, Vu1Variant};

use super::display::Shown;
use super::memory::{self, LocalMemory};
use super::texpack::TexturePacks;
use pipeline::{
    BLIT_SHADER, GsCoreResources, make_blit_pipeline, make_identity_reproj, make_mip_pipeline, make_sampler_bgs,
};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use types::*;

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
    /// Reusable GPU textures keyed by `(width, height, mip_level_count)`, paired with last-hit `frame_clock`.
    tex_pool: HashMap<(u32, u32, u32), (u64, Vec<PooledTexture>)>,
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
    last_vu1_tex: Option<LastVu1Tex>,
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
        let core = GsCoreResources::new(&device, &queue, "gs");
        let blit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("gs_blit_shader"),
            source: wgpu::ShaderSource::Wgsl(BLIT_SHADER.into()),
        });
        let (reproj_params_buf, reproj_corr_buf, reproj_bg) = make_identity_reproj(
            &device,
            &queue,
            &core.reproj_bgl,
            &core.vu1_batch_buf,
            &core.vu1_raw_buf,
            &core.dummy_view,
        );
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

        GpuGs {
            device,
            queue,
            scale,
            msaa: 1,
            shader: core.shader,
            pipeline_layout: core.pipeline_layout,
            uniform_bgl: core.uniform_bgl,
            tex_bgl: core.tex_bgl,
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
            sampler_bgl: core.sampler_bgl,
            sampler_bgs: core.sampler_bgs,
            reproj_bgl: core.reproj_bgl,
            reproj_params_buf,
            reproj_corr_buf,
            reproj_bg,
            date_reproj_bgs: HashMap::new(),
            vu1_batches: Vec::with_capacity(256),
            vu1_raw_verts: Vec::with_capacity(8192),
            vu1_batch_buf: core.vu1_batch_buf,
            vu1_batch_cap: core.vu1_batch_cap,
            vu1_raw_buf: core.vu1_raw_buf,
            vu1_raw_cap: core.vu1_raw_cap,
            dummy_view: core.dummy_view,
            dummy_tex_bg: core.dummy_tex_bg,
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
            vertex_buf: core.vertex_buf,
            vertex_cap: core.vertex_cap,
            uniform_buf: core.uniform_buf,
            uniform_cap: core.uniform_cap,
            uniform_bg: core.uniform_bg,
            decode_buf: Vec::new(),
            last_rt: None,
            last_tex: None,
            last_vu1_tex: None,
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
            self.last_vu1_tex = None;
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

    /// Invalidates the per-primitive fast-path draw cache when GS registers or
    /// the CLUT change.
    #[inline(always)]
    pub fn invalidate_state(&mut self) {
        if let Some(tex) = &mut self.last_vu1_tex {
            tex.reusable_prim = None;
        }
        self.fast_draw = None;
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
}
