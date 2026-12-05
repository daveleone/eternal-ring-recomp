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
use super::texture::{Clut, Texa};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

const UNIFORM_STRIDE: usize = 256;
const MAX_BATCH_VERTICES: usize = 65_536;
const MAX_TEX_CACHE: usize = 1024;

static NEXT_TEXTURE_ID: AtomicU64 = AtomicU64::new(1);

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
#[derive(Clone, Copy)]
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

const PREMUL_NONE: u32 = 0;
const PREMUL_SRC_ALPHA: u32 = 1;
const PREMUL_FIX: u32 = 2;
const PREMUL_ALPHA_SCALE: u32 = 3;
const PREMUL_ONE_PLUS_ALPHA: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, PartialEq)]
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
}

const _: () = assert!(std::mem::size_of::<DrawParams>() == 96);

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct RtKey {
    fbp: u32,
    fbw: u32,
    psm: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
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

struct CachedTexture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
    pages: (u32, u32),
    built_gen: u64,
    last_used: u64,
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
}

impl RenderTarget {
    fn color_attachment(&self) -> wgpu::RenderPassColorAttachment<'_> {
        let (view, resolve_target) = match &self.msaa_view {
            Some(msaa) => (msaa, Some(&self.view)),
            None => (&self.view, None),
        };
        wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target,
            ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store },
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
    Cached(TexCacheKey),
    Rt(RtKey),
    Feedback(wgpu::BindGroup),
}

struct PendingDraw {
    rt: RtKey,
    depth: Option<DepthKey>,
    pipeline: PipelineKey,
    scissor: [u32; 4],
    blend_const: f64,
    tex: TexSource,
    uniform_offset: u32,
    vertex_start: u32,
    vertex_end: u32,
    params: DrawParams,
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
}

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
    /// 1 (off), 2, 4, 8 or 16.
    anisotropy: u16,
    sampler_bgl: wgpu::BindGroupLayout,
    /// Anisotropic samplers indexed by [`sampler_index`].
    sampler_bgs: [wgpu::BindGroup; 4],
    dummy_tex_bg: wgpu::BindGroup,
    pipelines: HashMap<PipelineKey, wgpu::RenderPipeline>,
    rts: HashMap<RtKey, RenderTarget>,
    depths: HashMap<DepthKey, DepthTarget>,
    tex_cache: HashMap<TexCacheKey, CachedTexture>,
    page_gen: [u64; memory::PAGES as usize],
    gen_clock: u64,
    frame_clock: u64,
    vertices: Vec<GpuVertex>,
    uniforms: Vec<u8>,
    pending: Vec<PendingDraw>,
    vertex_buf: wgpu::Buffer,
    vertex_cap: usize,
    uniform_buf: wgpu::Buffer,
    uniform_cap: usize,
    uniform_bg: wgpu::BindGroup,
    decode_buf: Vec<u8>,
    last_rt: Option<(RtKey, u32, u64)>,
    last_tex: Option<(TexCacheKey, u64)>,
    fast_draw: Option<FastDrawCache>,
    /// Ring of frozen display snapshots so the window thread never samples an
    /// active render target while the game thread clears or redraws it.
    present_ring: [Option<PresentSlot>; 3],
    present_idx: usize,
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
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("gs_pipeline_layout"),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl), Some(&sampler_bgl)],
            immediate_size: 0,
        });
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
            anisotropy: 1,
            sampler_bgl,
            sampler_bgs,
            dummy_tex_bg,
            pipelines: HashMap::new(),
            rts: HashMap::new(),
            depths: HashMap::new(),
            tex_cache: HashMap::new(),
            page_gen: [1; memory::PAGES as usize],
            gen_clock: 1,
            frame_clock: 0,
            vertices: Vec::with_capacity(4096),
            uniforms: Vec::with_capacity(64 * UNIFORM_STRIDE),
            pending: Vec::with_capacity(256),
            vertex_buf,
            vertex_cap,
            uniform_buf,
            uniform_cap,
            uniform_bg,
            decode_buf: Vec::new(),
            last_rt: None,
            last_tex: None,
            fast_draw: None,
            present_ring: [None, None, None],
            present_idx: 0,
        }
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
        self.present_ring = [None, None, None];
        self.last_rt = None;
        self.last_tex = None;
        self.fast_draw = None;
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
                self.readback_rt_to_mem(mem, key);
            }
        }
    }

    /// Bumps VRAM page generation counters and updates any overlapping GPU
    /// render targets after a host-to-local upload or local-to-local copy into
    /// `mem`.
    pub fn notify_mem_write(
        &mut self,
        mem: &LocalMemory,
        pages: (u32, u32),
        rect: Option<(u32, u32, u32, u32, u32, u32, u32)>,
    ) {
        self.fast_draw = None;
        let overlapping: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        let pending_uses = !overlapping.is_empty()
            || self.pending.iter().any(|d| match &d.tex {
                TexSource::Cached(k) => self.tex_cache.get(k).is_some_and(|e| pages_overlap(e.pages, pages)),
                TexSource::Rt(rk) => self.rts.get(rk).is_some_and(|rt| pages_overlap(rt.pages, pages)),
                _ => false,
            });
        if pending_uses {
            self.flush();
        }
        self.gen_clock += 1;
        let g = self.gen_clock;
        for_each_page(pages, |p| self.page_gen[p] = g);

        // Update any existing render targets whose pages overlap the upload.
        for key in overlapping {
            if let Some((up_psm, dbp, dbw, x0, y0, w, h)) = rect
                && up_psm == key.psm
                && dbp == key.fbp * 32
                && dbw == key.fbw
                && w > 0
                && h > 0
            {
                self.ensure_rt_height(mem, key, y0 + h);
                self.blit_mem_rect_to_rt(mem, key, x0, y0, w, h);
                let rt_pages = self.rts[&key].pages;
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            } else if let Some(rt) = self.rts.get(&key) {
                let (w, h, rt_pages) = (rt.width, rt.height, rt.pages);
                self.blit_mem_rect_to_rt(mem, key, 0, 0, w, h);
                let g = self.max_page_gen(rt_pages);
                self.rts.get_mut(&key).unwrap().cpu_gen = g;
            }
        }
    }

    /// Reads back any `gpu_dirty` render targets overlapping `pages` into `mem`.
    pub fn sync_to_mem(&mut self, mem: &LocalMemory, pages: (u32, u32)) {
        let dirty: Vec<RtKey> =
            self.rts.iter().filter(|(_, rt)| rt.gpu_dirty && pages_overlap(rt.pages, pages)).map(|(&k, _)| k).collect();
        if dirty.is_empty() {
            return;
        }
        self.flush();
        for key in dirty {
            self.readback_rt_to_mem(mem, key);
        }
    }

    /// Reads back every `gpu_dirty` render target into `mem` (used by `Tab` GS memory view).
    pub fn sync_all_to_mem(&mut self, mem: &LocalMemory) {
        self.sync_to_mem(mem, (0, memory::PAGES));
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
        {
            if matches!(kind, 3..=5) {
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
                        pos: [x, y, z, 1.0],
                        color: unpack_rgba(if fc.gouraud { vert.rgba } else { flat }),
                        tex,
                        fog: f32::from(vert.fog),
                    }
                };
                self.vertices.push(make_v(&v[0]));
                self.vertices.push(make_v(&v[1]));
                self.vertices.push(make_v(&v[2]));
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
                return;
            }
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
            );
            if vcount > 0 {
                self.vertices.extend_from_slice(&prim_verts[..vcount]);
                self.pending.last_mut().unwrap().vertex_end = self.vertices.len() as u32;
            }
            return;
        }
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
        let (rt_w, rt_h, rt_pages) = {
            let rt = &self.rts[&rt_key];
            (rt.width, rt.height, rt.pages)
        };

        let ztest = if test & (1 << 16) != 0 { ((test >> 17) as u8) & 3 } else { 1 };
        let zwrite = zbuf & (1 << 32) == 0;
        let zpsm = 0x30 | ((zbuf >> 24) as u32 & 0xF);
        let zbits = psm::bits(zpsm);
        let max_z = match zbits {
            32 => u32::MAX as f32,
            24 => 0xFF_FFFFu32 as f32,
            _ => 0xFFFFu32 as f32,
        };
        let depth_key = (ztest != 1 || zwrite).then(|| {
            let dk = DepthKey { zbp: zbuf as u32 & 0x1FF, fbw };
            self.ensure_depth(dk, rt_w, rt_h);
            dk
        });

        let textured = attributes & (1 << 4) != 0;
        let uv_mode = attributes & (1 << 8) != 0;
        let gouraud = attributes & (1 << 3) != 0;
        let fog_en = attributes & (1 << 5) != 0;
        let blend_en = attributes & (1 << 6) != 0;
        let fba = r(reg::FBA_1) & 1 != 0;
        let colclamp = regs[usize::from(reg::COLCLAMP)] & 1 != 0;

        let mut flags_bits = 0u32;
        if fog_en {
            flags_bits |= FLAG_FOG;
        }
        if fba {
            flags_bits |= FLAG_FBA;
        }
        if colclamp {
            flags_bits |= FLAG_COLCLAMP;
        }

        let mut q_dependent = false;
        let (tex_source, tex_w_f, tex_h_f, wrap_u, wrap_v, tex_dim, tex_off, tex_scale) = if textured {
            let (tex0, tex1, clamp, texa) =
                (r(reg::TEX0_1), r(reg::TEX1_1), r(reg::CLAMP_1), regs[usize::from(reg::TEXA)]);
            let (tw_log, th_log) = ((tex0 >> 26) as u32 & 0xF, (tex0 >> 30) as u32 & 0xF);
            let (tw, th) = (1i32 << tw_log.min(10), 1i32 << th_log.min(10));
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
                // Only flush pending draws if they write to the RT being sampled.
                if self.pending.iter().any(|d| d.rt == src_rt_key) {
                    self.flush();
                }
                let s = self.scale;
                let si = s as i32;
                wu = [wu[0], wu[1] * si, wu[2] * si, wu[3] * si];
                wv = [wv[0], wv[1] * si, wv[2] * si, wv[3] * si];
                let src_rt = &self.rts[&src_rt_key];
                let (rt_phys_w, rt_phys_h) = ((src_rt.width * s) as i32, (src_rt.height * s) as i32);
                if src_rt_key == rt_key {
                    // Self-sampling feedback loop: snapshot just the sampled sub-rectangle.
                    let copy_w = (decode_w.min(src_rt.width - x_off) * s).max(1);
                    let copy_h = (decode_h.min(src_rt.height - y_off) * s).max(1);
                    let bg = self.snapshot_rt_rect(src_rt_key, x_off * s, y_off * s, copy_w, copy_h);
                    (
                        TexSource::Feedback(bg),
                        tw as f32,
                        th as f32,
                        wu,
                        wv,
                        [copy_w as i32, copy_h as i32, 0, 0],
                        [0, 0, 0, 0],
                        s as f32,
                    )
                } else {
                    (
                        TexSource::Rt(src_rt_key),
                        tw as f32,
                        th as f32,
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
                if self.last_tex != Some((cache_key, self.gen_clock)) {
                    self.ensure_texture(mem, clut, cache_key, csa_blocks * 16, tex_pages);
                    self.last_tex = Some((cache_key, self.gen_clock));
                }
                // REGION_CLAMP/REGION_REPEAT have no sampler equivalent; they stay exact.
                if self.anisotropy > 1 && bilinear && wu[0] < 2 && wv[0] < 2 {
                    flags_bits |= FLAG_HW_SAMPLE;
                }
                (
                    TexSource::Cached(cache_key),
                    tw as f32,
                    th as f32,
                    wu,
                    wv,
                    [decode_w as i32, decode_h as i32, 0, 0],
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

        // Build triangle-list vertices for this primitive.
        let mut prim_verts = [GpuVertex { pos: [0.0; 4], color: [0.0; 4], tex: [0.0; 3], fog: 0.0 }; 6];
        let vcount =
            build_vertices(&mut prim_verts, kind, &v, (ox, oy), textured, uv_mode, gouraud, tex_w_f, tex_h_f, max_z);
        if vcount == 0 {
            return;
        }

        // Physical scissor rectangle, clamped to render target dimensions.
        let (phys_w, phys_h) = (rt_w * self.scale, rt_h * self.scale);
        let sx0 = (scissor[0].max(0) as u32 * self.scale).min(phys_w);
        let sy0 = (scissor[2].max(0) as u32 * self.scale).min(phys_h);
        let sx1 = ((scissor[1] + 1).max(0) as u32 * self.scale).min(phys_w);
        let sy1 = ((scissor[3] + 1).max(0) as u32 * self.scale).min(phys_h);
        if sx0 >= sx1 || sy0 >= sy1 {
            return;
        }
        let scissor_rect = [sx0, sy0, sx1 - sx0, sy1 - sy0];

        let params = DrawParams {
            viewport: [rt_w as f32, rt_h as f32, max_z, tex_scale],
            flags: [flags_bits, aref, fix_val, fog_rgb],
            wrap_u,
            wrap_v,
            tex_dim: [tex_dim[0], tex_dim[1], self.scale as i32, i32::from(self.msaa > 1)],
            tex_off,
        };
        let blend_const = (f64::from(fix_val) / 128.0).clamp(0.0, 1.0);

        // Emit pass 1 (and pass 2 if alpha test fails with non-KEEP action).
        let emit = |this: &mut Self, p_key: PipelineKey, p_params: DrawParams, tex: TexSource, verts: &[GpuVertex]| {
            if this.vertices.len() + verts.len() > MAX_BATCH_VERTICES {
                this.flush();
            }
            // Merge with the last pending draw if all state matches.
            let can_merge = this.pending.last().is_some_and(|last| {
                last.rt == rt_key
                    && last.depth == depth_key
                    && last.pipeline == p_key
                    && last.scissor == scissor_rect
                    && last.blend_const.to_bits() == blend_const.to_bits()
                    && last.params == p_params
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
                    .copy_from_slice(params_as_bytes(&p_params));
                this.pending.push(PendingDraw {
                    rt: rt_key,
                    depth: depth_key,
                    pipeline: p_key,
                    scissor: scissor_rect,
                    blend_const,
                    tex,
                    uniform_offset: u_off,
                    vertex_start: v_start,
                    vertex_end: v_end,
                    params: p_params,
                });
            }
        };

        let p1 = PipelineKey { ztest, zwrite, has_depth: depth_key.is_some(), blend: blend_kind, color_mask };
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
            let can_cache = !matches!(tex_source, TexSource::Feedback(_));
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
                });
            }
        }

        if let Some(rt) = self.rts.get_mut(&rt_key) {
            rt.gpu_dirty = true;
        }
        // Invalidate any other RTs whose pages overlap what we just drew into.
        let _ = rt_pages;
    }

    /// Submits all queued GPU draws to the command queue.
    pub fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        // Ensure vertex & uniform GPU buffers are large enough.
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

        self.queue.write_buffer(&self.vertex_buf, 0, vertices_as_bytes(&self.vertices));
        self.queue.write_buffer(&self.uniform_buf, 0, &self.uniforms);

        // Pre-compile any missing pipelines before borrowing `self.pipelines` in passes.
        for i in 0..self.pending.len() {
            let pk = self.pending[i].pipeline;
            self.ensure_pipeline(pk);
        }

        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_draw_encoder") });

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
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_pass"),
                    color_attachments: &[Some(rt.color_attachment())],
                    depth_stencil_attachment: depth_attach,
                    ..Default::default()
                });
                pass.set_viewport(0.0, 0.0, vp_w, vp_h, 0.0, 1.0);
                pass.set_vertex_buffer(0, self.vertex_buf.slice(..));

                let mut cur_pipeline: Option<PipelineKey> = None;
                let mut cur_scissor: Option<[u32; 4]> = None;
                let mut cur_blend_const: Option<u64> = None;
                let mut cur_sampler: Option<usize> = None;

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
                        let c = draw.blend_const;
                        pass.set_blend_constant(wgpu::Color { r: c, g: c, b: c, a: c });
                        cur_blend_const = Some(bc_bits);
                    }
                    pass.set_bind_group(0, &self.uniform_bg, &[draw.uniform_offset]);
                    let tex_bg = match &draw.tex {
                        TexSource::Dummy => &self.dummy_tex_bg,
                        TexSource::Cached(k) => &self.tex_cache[k].bind_group,
                        TexSource::Rt(rk) => &self.rts[rk].tex_bind_group,
                        TexSource::Feedback(bg) => bg,
                    };
                    pass.set_bind_group(1, tex_bg, &[]);
                    let si = sampler_index(&draw.params);
                    if cur_sampler != Some(si) {
                        pass.set_bind_group(2, &self.sampler_bgs[si], &[]);
                        cur_sampler = Some(si);
                    }
                    pass.draw(draw.vertex_start..draw.vertex_end, 0..1);
                }
            }
            i = end;
        }

        self.queue.submit([encoder.finish()]);
        self.pending.clear();
        self.vertices.clear();
        self.uniforms.clear();
        self.fast_draw = None;
    }

    /// Flushes queued GPU work and returns a frozen GPU copy of the displayed
    /// framebuffer region so the window thread never races with the next
    /// frame's clear/draw commands on the live render target.
    pub fn display(&mut self, mem: &LocalMemory, shown: Shown) -> DisplayTexture {
        self.frame_clock += 1;
        self.flush();
        let fbp = (shown.bp / 32) & 0x1FF;
        let fbw = shown.bw.max(1);
        let rt_key = RtKey { fbp, fbw, psm: shown.format };
        let need_h = (shown.at.1 + shown.size.1).max(1);
        self.ensure_rt(mem, rt_key, need_h);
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
        let slot = self.present_ring[idx].as_ref().unwrap();
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_present_copy") });
        let mut src = rt.texture.as_image_copy();
        src.origin = wgpu::Origin3d { x: src_x * self.scale, y: src_y * self.scale, z: 0 };
        encoder.copy_texture_to_texture(
            src,
            slot.texture.as_image_copy(),
            wgpu::Extent3d { width: copy_w, height: copy_h, depth_or_array_layers: 1 },
        );
        self.queue.submit([encoder.finish()]);
        DisplayTexture {
            id: slot.id,
            texture: slot.texture.clone(),
            view: slot.view.clone(),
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
            let rt = self.create_rt(width, height, pages);
            self.rts.insert(key, rt);
            // Initialise from LocalMemory in case pixels were uploaded before first draw/display.
            self.blit_mem_rect_to_rt(mem, key, 0, 0, width, height);
            let g = self.max_page_gen(pages);
            self.rts.get_mut(&key).unwrap().cpu_gen = g;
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
            self.blit_mem_rect_to_rt(mem, key, 0, 0, width, height);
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
        self.rts.insert(key, new_rt);
        // Initialise only the newly grown bottom rows from LocalMemory.
        self.blit_mem_rect_to_rt(mem, key, 0, old.height, old.width, new_h - old.height);
        self.last_rt = None;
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
        RenderTarget { texture, view, msaa_view, tex_bind_group, width, height, pages, gpu_dirty: false, cpu_gen: 0 }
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

    fn snapshot_rt_rect(&self, key: RtKey, x: u32, y: u32, width: u32, height: u32) -> wgpu::BindGroup {
        let rt = &self.rts[&key];
        let size = wgpu::Extent3d { width, height, depth_or_array_layers: 1 };
        let copy = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_rt_feedback"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_feedback_copy") });
        let mut src = rt.texture.as_image_copy();
        src.origin = wgpu::Origin3d { x, y, z: 0 };
        encoder.copy_texture_to_texture(src, copy.as_image_copy(), size);
        self.queue.submit([encoder.finish()]);
        let view = copy.create_view(&wgpu::TextureViewDescriptor::default());
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_feedback_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        })
    }

    fn blit_mem_rect_to_rt(&mut self, mem: &LocalMemory, key: RtKey, x0: u32, y0: u32, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        let Some(rt) = self.rts.get(&key) else { return };
        let w = w.min(rt.width.saturating_sub(x0));
        let h = h.min(rt.height.saturating_sub(y0));
        if w == 0 || h == 0 {
            return;
        }
        let sw = Swizzle::new(key.psm, key.fbp * 32, key.fbw);
        self.decode_buf.clear();
        self.decode_buf.reserve((w * h * 4) as usize);
        for y in y0..y0 + h {
            for x in x0..x0 + w {
                let raw = sw.read(mem, x, y);
                let rgba = fb_to_rgba(key.psm, raw);
                self.decode_buf.extend_from_slice(&rgba.to_le_bytes());
            }
        }
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let staging = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_upload_blit"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            staging.as_image_copy(),
            &self.decode_buf,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: None },
            size,
        );
        let sview = staging.create_view(&wgpu::TextureViewDescriptor::default());
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_upload_blit_bg"),
            layout: &self.blit_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&sview) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_nearest) },
            ],
        });
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_upload_blit_enc") });
        let s = self.scale;
        let viewport = [(x0 * s) as f32, (y0 * s) as f32, (w * s) as f32, (h * s) as f32];
        self.blit_view_with(&mut encoder, &bg, &self.rts[&key], viewport);
        self.queue.submit([encoder.finish()]);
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

    fn ensure_texture(&mut self, mem: &LocalMemory, clut: &Clut, key: TexCacheKey, csa: u32, pages: (u32, u32)) {
        let cur_gen = self.max_page_gen(pages);
        if let Some(entry) = self.tex_cache.get_mut(&key) {
            entry.last_used = self.frame_clock;
            if entry.built_gen == cur_gen {
                return;
            }
            // Stale entry: decode and upload in place without reallocating the GPU texture.
            decode_texture(mem, clut, &key, csa, &mut self.decode_buf);
            let size = wgpu::Extent3d { width: key.decode_w, height: key.decode_h, depth_or_array_layers: 1 };
            self.queue.write_texture(
                entry.texture.as_image_copy(),
                &self.decode_buf,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(key.decode_w * 4), rows_per_image: None },
                size,
            );
            entry.built_gen = cur_gen;
            if entry.texture.mip_level_count() > 1 {
                let texture = entry.texture.clone();
                self.generate_mips(&texture);
            }
            return;
        }

        // Evict oldest unused textures if cache grows large (only after flushing pending draws).
        if self.tex_cache.len() >= MAX_TEX_CACHE {
            self.flush();
            self.last_tex = None;
            let cutoff = self.frame_clock.saturating_sub(120);
            self.tex_cache.retain(|_, e| e.last_used >= cutoff);
            if self.tex_cache.len() >= MAX_TEX_CACHE {
                self.tex_cache.clear();
            }
        }

        decode_texture(mem, clut, &key, csa, &mut self.decode_buf);
        let size = wgpu::Extent3d { width: key.decode_w, height: key.decode_h, depth_or_array_layers: 1 };
        let (mip_level_count, usage) = if self.anisotropy > 1 {
            (size.max_mips(wgpu::TextureDimension::D2), wgpu::TextureUsages::RENDER_ATTACHMENT)
        } else {
            (1, wgpu::TextureUsages::empty())
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("gs_cached_tex"),
            size,
            mip_level_count,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | usage,
            view_formats: &[],
        });
        self.queue.write_texture(
            texture.as_image_copy(),
            &self.decode_buf,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(key.decode_w * 4), rows_per_image: None },
            size,
        );
        if mip_level_count > 1 {
            self.generate_mips(&texture);
        }
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind_group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("gs_cached_tex_bg"),
            layout: &self.tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
        });
        self.tex_cache
            .insert(key, CachedTexture { texture, bind_group, pages, built_gen: cur_gen, last_used: self.frame_clock });
    }

    /// Fills mip levels 1.. of `texture` by repeatedly halving level 0 with a
    /// linear blit.
    fn generate_mips(&self, texture: &wgpu::Texture) {
        let mut encoder =
            self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("gs_mip_gen") });
        let level_view = |level: u32| {
            texture.create_view(&wgpu::TextureViewDescriptor {
                base_mip_level: level,
                mip_level_count: Some(1),
                ..Default::default()
            })
        };
        let mut src = level_view(0);
        for level in 1..texture.mip_level_count() {
            let dst = level_view(level);
            let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("gs_mip_bg"),
                layout: &self.blit_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&src) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.blit_linear) },
                ],
            });
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("gs_mip_pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &dst,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    ..Default::default()
                });
                pass.set_pipeline(&self.blit_pipeline);
                pass.set_bind_group(0, &bg, &[]);
                pass.draw(0..3, 0..1);
            }
            src = dst;
        }
        self.queue.submit([encoder.finish()]);
    }

    fn ensure_pipeline(&mut self, key: PipelineKey) {
        if self.pipelines.contains_key(&key) {
            return;
        }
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
        let pipeline = self.device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("gs_pipeline"),
            layout: Some(&self.pipeline_layout),
            vertex: wgpu::VertexState {
                module: &self.shader,
                entry_point: Some("vs_main"),
                compilation_options: Default::default(),
                buffers: &[Some(wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GpuVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 0, shader_location: 0 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 16, shader_location: 1 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 32, shader_location: 2 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32, offset: 44, shader_location: 3 },
                    ],
                })],
            },
            primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, ..Default::default() },
            depth_stencil,
            multisample: wgpu::MultisampleState { count: self.msaa, ..Default::default() },
            fragment: Some(wgpu::FragmentState {
                module: &self.shader,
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
        });
        self.pipelines.insert(key, pipeline);
    }

    fn max_page_gen(&self, pages: (u32, u32)) -> u64 {
        let mut best = 0u64;
        for_each_page(pages, |p| best = best.max(self.page_gen[p]));
        best
    }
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
        (TexSource::Cached(x), TexSource::Cached(y)) => x == y,
        (TexSource::Rt(x), TexSource::Rt(y)) => x == y,
        _ => false,
    }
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

fn decode_texture(mem: &LocalMemory, clut: &Clut, key: &TexCacheKey, csa: u32, out: &mut Vec<u8>) {
    let sw = Swizzle::new(key.psm, key.tbp, key.tbw);
    let texa = Texa::new(key.texa);
    let is_indexed = key.psm & 7 >= 3;
    let bits = psm::bits(key.psm);
    let total = (key.decode_w * key.decode_h * 4) as usize;
    out.clear();
    out.reserve(total);
    if is_indexed {
        if key.cpsm == psm::CT32 {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    let rgba = clut.colour32((csa + v) as usize);
                    out.extend_from_slice(&rgba.to_le_bytes());
                });
            }
        } else {
            for y in 0..key.decode_h {
                sw.read_row(mem, y, key.decode_w, |v| {
                    let rgba = texa.rgb16(u32::from(clut.half16((csa + v) as usize)));
                    out.extend_from_slice(&rgba.to_le_bytes());
                });
            }
        }
    } else {
        match bits {
            24 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        out.extend_from_slice(&texa.rgb24(v).to_le_bytes());
                    });
                }
            }
            16 => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        out.extend_from_slice(&texa.rgb16(v).to_le_bytes());
                    });
                }
            }
            _ => {
                for y in 0..key.decode_h {
                    sw.read_row(mem, y, key.decode_w, |v| {
                        out.extend_from_slice(&v.to_le_bytes());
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
            pos: [x, y, z, 1.0],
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
            let tl = GpuVertex { pos: [x0, y0, z, 1.0], color, tex: [u0, v0, 1.0], fog };
            let tr = GpuVertex { pos: [x1, y0, z, 1.0], color, tex: [u1, v0, 1.0], fog };
            let bl = GpuVertex { pos: [x0, y1, z, 1.0], color, tex: [u0, v1, 1.0], fog };
            let br = GpuVertex { pos: [x1, y1, z, 1.0], color, tex: [u1, v1, 1.0], fog };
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
    let alpha = BlendComponent::REPLACE;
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

fn vertices_as_bytes(verts: &[GpuVertex]) -> &[u8] {
    // SAFETY: `GpuVertex` is `#[repr(C)]` containing only `f32` fields with no padding.
    unsafe { std::slice::from_raw_parts(verts.as_ptr().cast::<u8>(), std::mem::size_of_val(verts)) }
}

fn params_as_bytes(params: &DrawParams) -> &[u8] {
    // SAFETY: `DrawParams` is `#[repr(C)]` containing only `[f32; 4]`/`[u32; 4]`/`[i32; 4]` with no padding.
    unsafe { std::slice::from_raw_parts((params as *const DrawParams).cast::<u8>(), std::mem::size_of::<DrawParams>()) }
}

const GS_SHADER: &str = r"
struct DrawParams {
    viewport: vec4<f32>,
    flags: vec4<u32>,
    wrap_u: vec4<i32>,
    wrap_v: vec4<i32>,
    tex_dim: vec4<i32>,
    tex_off: vec4<i32>,
}

@group(0) @binding(0) var<uniform> params: DrawParams;
@group(1) @binding(0) var src_tex: texture_2d<f32>;
@group(2) @binding(0) var hw_sampler: sampler;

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

fn load_texel(u: i32, v: i32) -> vec4<f32> {
    let x = clamp(wrap_coord(u, params.wrap_u) + params.tex_off.x, 0, params.tex_dim.x - 1);
    let y = clamp(wrap_coord(v, params.wrap_v) + params.tex_off.y, 0, params.tex_dim.y - 1);
    return textureLoad(src_tex, vec2<i32>(x, y), 0) * 255.0;
}

fn sample_tex(uv_in: vec2<f32>) -> vec4<f32> {
    let uv = uv_in * params.viewport.w;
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
    // at the GS sample point, is exact.
    let corner = select(0.0, 0.5, params.tex_dim.w != 0);
    let color = in.color - (dpdx(in.color) + dpdy(in.color)) * corner;
    let tex = in.tex - (dpdx(in.tex) + dpdy(in.tex)) * corner;
    let fog = in.fog - (dpdx(in.fog) + dpdy(in.fog)) * corner;
    var col = clamp(floor(color + 0.5), vec4<f32>(0.0), vec4<f32>(255.0));
    // Normalised coordinates for the hardware sampler; their derivatives are
    // taken here, in uniform control flow, and passed to textureSampleGrad.
    let uv_hw = (tex.xy / tex.z) * params.viewport.w / vec2<f32>(max(params.tex_dim.xy, vec2<i32>(1)));
    let uv_dx = dpdx(uv_hw);
    let uv_dy = dpdy(uv_hw);

    if (flags & 1u) != 0u {
        let uv = tex.xy / tex.z;
        var texel: vec4<f32>;
        if (flags & 65536u) != 0u {
            texel = floor(textureSampleGrad(src_tex, hw_sampler, uv_hw, uv_dx, uv_dy) * 255.0 + 0.5);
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

    var rgb_out = col.rgb / 255.0;
    var a_val = col.a;
    if (flags & 16u) != 0u {
        a_val = f32(u32(a_val) | 128u);
    }
    var a_out = a_val / 255.0;

    let premul = (flags >> 13u) & 7u;
    if premul == 1u {
        rgb_out = rgb_out * (col.a / 128.0);
    } else if premul == 2u {
        rgb_out = rgb_out * (f32(params.flags.z) / 128.0);
    } else if premul == 3u {
        a_out = clamp(col.a / 128.0, 0.0, 1.0);
    } else if premul == 4u {
        rgb_out = rgb_out * (1.0 + col.a / 128.0);
    }

    return vec4<f32>(rgb_out, a_out);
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
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            compatible_surface: None,
            force_fallback_adapter: false,
            ..Default::default()
        }))
        .ok()?;
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).ok()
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
        gs.gpu.as_ref().unwrap().tex_cache.values().map(|t| t.texture.mip_level_count()).collect()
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
}
