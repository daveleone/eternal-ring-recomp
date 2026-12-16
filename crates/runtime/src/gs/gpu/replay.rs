use super::pipeline::{GsCoreResources, create_gs_pipeline, make_reproj_bg, make_sampler_bgs, make_uniform_bg};
use super::types::*;
use std::collections::HashMap;
use std::sync::atomic::Ordering;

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
        let core = GsCoreResources::new(&device, &queue, "gs_replay");
        let reproj_corr_cap = 256usize;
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
        let reproj_bg = make_reproj_bg(
            &device,
            &core.reproj_bgl,
            &reproj_params_buf,
            &reproj_corr_buf,
            &core.vu1_batch_buf,
            &core.vu1_raw_buf,
            &core.dummy_view,
        );

        SceneReplayer {
            device,
            queue,
            shader: core.shader,
            pipeline_layout: core.pipeline_layout,
            uniform_bgl: core.uniform_bgl,
            tex_bgl: core.tex_bgl,
            sampler_bgl: core.sampler_bgl,
            sampler_bgs: core.sampler_bgs,
            anisotropy: 1,
            reproj_bgl: core.reproj_bgl,
            reproj_params_buf,
            reproj_corr_buf,
            reproj_corr_cap,
            vu1_batch_buf: core.vu1_batch_buf,
            vu1_batch_cap: core.vu1_batch_cap,
            vu1_raw_buf: core.vu1_raw_buf,
            vu1_raw_cap: core.vu1_raw_cap,
            reproj_bg,
            date_reproj_bgs: HashMap::new(),
            dummy_view: core.dummy_view,
            dummy_tex_bg: core.dummy_tex_bg,
            pipelines: HashMap::new(),
            rts: HashMap::new(),
            depths: HashMap::new(),
            scale: 1,
            msaa: 1,
            vertex_buf: core.vertex_buf,
            vertex_cap: core.vertex_cap,
            uniform_buf: core.uniform_buf,
            uniform_cap: core.uniform_cap,
            uniform_bg: core.uniform_bg,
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
                    let mut cur_uniform_off: Option<u32> = None;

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
                        let u_off = u_base + draw.uniform_offset;
                        if cur_uniform_off != Some(u_off) {
                            pass.set_bind_group(0, &self.uniform_bg, &[u_off]);
                            cur_uniform_off = Some(u_off);
                        }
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
                            pass.draw(0..draw.vertex_end, inst..(inst + u32::from(draw.instances)));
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
