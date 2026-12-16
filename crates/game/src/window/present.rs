use super::*;

struct PictureBgs {
    linear: wgpu::BindGroup,
    nearest: wgpu::BindGroup,
}

struct CpuPicture {
    texture: wgpu::Texture,
    bgs: PictureBgs,
    width: u32,
    height: u32,
}

struct MoviePicture {
    textures: [wgpu::Texture; 3],
    group: wgpu::BindGroup,
    sizes: [(u32, u32); 3],
}
enum ActivePicture {
    Movie,
    Cpu { aspect: f32 },
    Gpu { id: u64, _texture: wgpu::Texture, width: u32, height: u32, uv: [f32; 4], aspect: f32 },
}

pub(super) struct Gpu {
    surface: wgpu::Surface<'static>,
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    pub(super) config: wgpu::SurfaceConfiguration,
    present_modes: Vec<wgpu::PresentMode>,
    pipeline: wgpu::RenderPipeline,
    movie_pipeline: wgpu::RenderPipeline,
    movie: Option<MoviePicture>,
    sampler_linear: wgpu::Sampler,
    sampler_nearest: wgpu::Sampler,
    params_buf: wgpu::Buffer,
    cpu_picture: Option<CpuPicture>,
    gpu_bgs: HashMap<u64, PictureBgs>,
    active: Option<ActivePicture>,
    upload_buf: Vec<u8>,
    overlay_pipeline: wgpu::RenderPipeline,
    overlay_tex: wgpu::Texture,
    overlay_bg: wgpu::BindGroup,
    fps_tex: wgpu::Texture,
    fps_bg: wgpu::BindGroup,
}

impl Gpu {
    pub(super) fn new(window: Arc<Window>, vsync: bool) -> Result<Self> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let surface = instance.create_surface(window)?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            compatible_surface: Some(&surface),
            ..Default::default()
        }))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default()))?;
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .context("the GPU cannot draw to this window")?;
        // A plain format: the picture's values go to the screen unchanged.
        let caps = surface.get_capabilities(&adapter);
        config.format = caps.formats.iter().copied().find(|f| !f.is_srgb()).unwrap_or(config.format);
        config.present_mode = choose_present_mode(&caps.present_modes, vsync);
        let present_modes = caps.present_modes;
        surface.configure(&device, &config);

        let make_pipeline = |label: &'static str, source: &'static str| {
            let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(label),
                source: wgpu::ShaderSource::Wgsl(source.into()),
            });
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(label),
                layout: None,
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState::default(),
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(config.format.into())],
                }),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipeline = make_pipeline("picture", PRESENT_SHADER);
        let movie_pipeline = make_pipeline("movie", crate::fxaa::YCBCR_SHADER);
        let sampler_linear = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let sampler_nearest = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("picture_params"),
            size: 32,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        write_present_params(&queue, &params_buf, [0.0, 0.0, 1.0, 1.0], [1.0, 1.0, 0.0, 0.0]);

        let overlay_mod = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("overlay"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SHADER.into()),
        });
        let overlay_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("overlay"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &overlay_mod,
                entry_point: Some("vs_overlay"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState {
                module: &overlay_mod,
                entry_point: Some("fs_overlay"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        let overlay_format =
            if config.format.is_srgb() { wgpu::TextureFormat::Rgba8UnormSrgb } else { wgpu::TextureFormat::Rgba8Unorm };
        let overlay_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("options_overlay"),
            size: wgpu::Extent3d { width: MENU_W, height: MENU_H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: overlay_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let overlay_view = overlay_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let overlay_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("options_overlay"),
            layout: &overlay_pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&overlay_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler_linear) },
            ],
        });
        let fps_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("fps_badge"),
            size: wgpu::Extent3d { width: FPS_BADGE_W, height: FPS_BADGE_H, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: overlay_format,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let fps_view = fps_tex.create_view(&wgpu::TextureViewDescriptor::default());
        // Linear, like the menu: the badge scales with the window as the menu does.
        let fps_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("fps_badge"),
            layout: &overlay_pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&fps_view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&sampler_linear) },
            ],
        });

        Ok(Gpu {
            surface,
            device,
            queue,
            config,
            present_modes,
            pipeline,
            movie_pipeline,
            movie: None,
            sampler_linear,
            sampler_nearest,
            params_buf,
            cpu_picture: None,
            gpu_bgs: HashMap::new(),
            active: None,
            upload_buf: Vec::new(),
            overlay_pipeline,
            overlay_tex,
            overlay_bg,
            fps_tex,
            fps_bg,
        })
    }

    pub(super) fn set_fps_badge(&self, pixels: &[u8]) {
        self.queue.write_texture(
            self.fps_tex.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(FPS_BADGE_W * 4), rows_per_image: None },
            wgpu::Extent3d { width: FPS_BADGE_W, height: FPS_BADGE_H, depth_or_array_layers: 1 },
        );
    }

    pub(super) fn set_vsync(&mut self, vsync: bool) {
        let mode = choose_present_mode(&self.present_modes, vsync);
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            if self.config.width > 0 && self.config.height > 0 {
                self.surface.configure(&self.device, &self.config);
            }
        }
    }

    pub(super) fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    pub(super) fn upload_movie(&mut self, frame: &crate::fmv::Frame) {
        if self.movie.as_ref().is_none_or(|m| m.sizes != frame.sizes) {
            let textures = frame.sizes.map(|(width, height)| {
                self.device.create_texture(&wgpu::TextureDescriptor {
                    label: Some("movie plane"),
                    size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::R8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                })
            });
            let views = textures.each_ref().map(|t| t.create_view(&Default::default()));
            let plane = |i: usize| wgpu::BindGroupEntry {
                binding: i as u32,
                resource: wgpu::BindingResource::TextureView(&views[i]),
            };
            let group = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("movie"),
                layout: &self.movie_pipeline.get_bind_group_layout(0),
                entries: &[
                    plane(0),
                    plane(1),
                    plane(2),
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(&self.sampler_linear) },
                ],
            });
            self.movie = Some(MoviePicture { textures, group, sizes: frame.sizes });
        }
        for (tex, bytes) in self.movie.as_ref().unwrap().textures.iter().zip(&frame.planes) {
            self.queue.write_texture(
                tex.as_image_copy(),
                bytes,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(tex.width()), rows_per_image: None },
                tex.size(),
            );
        }
        self.active = Some(ActivePicture::Movie);
    }
    pub(super) fn upload(&mut self, frame: &Frame, aspect: f32) {
        let size = wgpu::Extent3d { width: frame.width, height: frame.height, depth_or_array_layers: 1 };
        if frame.width == 0 || frame.height == 0 {
            return;
        }
        if self.cpu_picture.as_ref().is_none_or(|p| p.texture.size() != size) {
            let format = if self.config.format.is_srgb() {
                wgpu::TextureFormat::Rgba8UnormSrgb
            } else {
                wgpu::TextureFormat::Rgba8Unorm
            };
            let texture = self.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("picture"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bgs = self.make_bind_groups(&view);
            self.cpu_picture = Some(CpuPicture { texture, bgs, width: frame.width, height: frame.height });
        }
        let picture = self.cpu_picture.as_ref().expect("created above");
        self.upload_buf.clear();
        self.upload_buf.reserve(frame.pixels.len() * 4);
        for &p in &frame.pixels {
            self.upload_buf.extend_from_slice(&p.to_le_bytes());
        }
        self.queue.write_texture(
            picture.texture.as_image_copy(),
            &self.upload_buf,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(4 * frame.width), rows_per_image: None },
            size,
        );
        self.active = Some(ActivePicture::Cpu { aspect });
    }

    pub(super) fn set_gpu_texture(&mut self, tex: DisplayTexture, aspect: f32) {
        if self.gpu_bgs.len() > 16 {
            self.gpu_bgs.clear();
        }
        let id = tex.id;
        if !self.gpu_bgs.contains_key(&id) {
            let bgs = self.make_bind_groups(&tex.view);
            self.gpu_bgs.insert(id, bgs);
        }
        self.active = Some(ActivePicture::Gpu {
            id,
            _texture: tex.texture,
            width: tex.width,
            height: tex.height,
            uv: tex.uv,
            aspect,
        });
    }

    fn make_bind_groups(&self, view: &wgpu::TextureView) -> PictureBgs {
        let make = |sampler: &wgpu::Sampler| {
            self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("picture"),
                layout: &self.pipeline.get_bind_group_layout(0),
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
                    wgpu::BindGroupEntry { binding: 2, resource: self.params_buf.as_entire_binding() },
                ],
            })
        };
        PictureBgs { linear: make(&self.sampler_linear), nearest: make(&self.sampler_nearest) }
    }

    pub(super) fn draw(
        &mut self,
        fxaa: bool,
        sharp_filter: bool,
        show_fps: bool,
        overlay: Option<Option<&[u8]>>,
    ) -> Result<()> {
        if let Some(Some(pixels)) = overlay {
            self.queue.write_texture(
                self.overlay_tex.as_image_copy(),
                pixels,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(MENU_W * 4), rows_per_image: None },
                wgpu::Extent3d { width: MENU_W, height: MENU_H, depth_or_array_layers: 1 },
            );
        }
        let draw_info = match &self.active {
            Some(ActivePicture::Cpu { aspect }) => self.cpu_picture.as_ref().map(|p| {
                (
                    if sharp_filter && !fxaa { &p.bgs.nearest } else { &p.bgs.linear },
                    *aspect,
                    [0.0, 0.0, 1.0, 1.0],
                    p.width,
                    p.height,
                )
            }),
            Some(ActivePicture::Gpu { id, width, height, uv, aspect, .. }) => self.gpu_bgs.get(id).map(|bgs| {
                (if sharp_filter && !fxaa { &bgs.nearest } else { &bgs.linear }, *aspect, *uv, *width, *height)
            }),
            Some(ActivePicture::Movie) | None => None,
        };
        if let Some((_, _, uv, tw, th)) = draw_info {
            let rcp_x = 1.0 / tw.max(1) as f32;
            let rcp_y = 1.0 / th.max(1) as f32;
            write_present_params(&self.queue, &self.params_buf, uv, [rcp_x, rcp_y, if fxaa { 1.0 } else { 0.0 }, 0.0]);
        }

        let output = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => return Ok(()),
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                self.surface.configure(&self.device, &self.config);
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Validation => return Err(anyhow!("the window's surface failed validation")),
        };
        let view = output.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("picture"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            if matches!(self.active, Some(ActivePicture::Movie))
                && let Some(movie) = &self.movie
            {
                let (x, y, w, h) = letterbox(self.config.width as f32, self.config.height as f32, FMV_ASPECT);
                pass.set_viewport(x, y, w, h, 0., 1.);
                pass.set_pipeline(&self.movie_pipeline);
                pass.set_bind_group(0, &movie.group, &[]);
                pass.draw(0..3, 0..1);
            }
            if let Some((bind_group, aspect, _, _, _)) = draw_info {
                let (x, y, w, h) = letterbox(self.config.width as f32, self.config.height as f32, aspect);
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
            if show_fps {
                let (x, y, w, h) = fps_badge_rect(self.config.width as f32, self.config.height as f32);
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.overlay_pipeline);
                pass.set_bind_group(0, &self.fps_bg, &[]);
                pass.draw(0..3, 0..1);
            }
            if overlay.is_some() {
                let (x, y, w, h) = letterbox(self.config.width as f32, self.config.height as f32, MENU_ASPECT);
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.overlay_pipeline);
                pass.set_bind_group(0, &self.overlay_bg, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
        Ok(())
    }
}

fn write_present_params(queue: &wgpu::Queue, buf: &wgpu::Buffer, uv: [f32; 4], texel_flags: [f32; 4]) {
    let mut bytes = [0u8; 32];
    for (dst, v) in bytes[..16].as_chunks_mut::<4>().0.iter_mut().zip(uv) {
        *dst = v.to_le_bytes();
    }
    for (dst, v) in bytes[16..].as_chunks_mut::<4>().0.iter_mut().zip(texel_flags) {
        *dst = v.to_le_bytes();
    }
    queue.write_buffer(buf, 0, &bytes);
}

/// Top-right, growing with the window as the menu does: one badge pixel per
/// screen pixel at 1920 × 1080.
fn fps_badge_rect(width: f32, height: f32) -> (f32, f32, f32, f32) {
    let scale = (width / MENU_W as f32).min(height / MENU_H as f32) / 2.0;
    let (margin, w, h) = (12.0 * scale, FPS_BADGE_W as f32 * scale, FPS_BADGE_H as f32 * scale);
    (width - margin - w, margin, w, h)
}

fn choose_present_mode(modes: &[wgpu::PresentMode], vsync: bool) -> wgpu::PresentMode {
    if vsync {
        wgpu::PresentMode::Fifo
    } else if modes.contains(&wgpu::PresentMode::Immediate) {
        wgpu::PresentMode::Immediate
    } else if modes.contains(&wgpu::PresentMode::Mailbox) {
        wgpu::PresentMode::Mailbox
    } else if modes.contains(&wgpu::PresentMode::FifoRelaxed) {
        wgpu::PresentMode::FifoRelaxed
    } else {
        wgpu::PresentMode::Fifo
    }
}

pub(super) fn letterbox(width: f32, height: f32, aspect: f32) -> (f32, f32, f32, f32) {
    let (w, h) = if width / height > aspect { (height * aspect, height) } else { (width, width / aspect) };
    ((width - w) / 2.0, (height - h) / 2.0, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letterbox_keeps_the_aspect() {
        assert_eq!(letterbox(1600.0, 900.0, 4.0 / 3.0), (200.0, 0.0, 1200.0, 900.0));
        assert_eq!(letterbox(800.0, 900.0, 4.0 / 3.0), (0.0, 150.0, 800.0, 600.0));
    }

    #[test]
    fn fps_badge_grows_with_the_window_and_stays_inside_it() {
        assert_eq!(fps_badge_rect(1920.0, 1080.0), (1772.0, 12.0, 136.0, 44.0));
        assert_eq!(fps_badge_rect(3840.0, 2160.0), (3544.0, 24.0, 272.0, 88.0));
        // Ultrawide: sized by the height, still in the right corner.
        assert_eq!(fps_badge_rect(2560.0, 1080.0), (2412.0, 12.0, 136.0, 44.0));
        // Narrow: sized by the width, so it always fits.
        for (width, height) in [(1280.0, 720.0), (320.0, 240.0), (400.0, 1200.0)] {
            let (x, y, w, h) = fps_badge_rect(width, height);
            assert!(x > 0.0 && (x + w + y - width).abs() < 1e-3 && y + h < height, "{width}x{height}");
        }
    }

    #[test]
    fn present_mode_respects_vsync_and_capabilities() {
        use wgpu::PresentMode::*;
        assert_eq!(choose_present_mode(&[Fifo, Immediate, Mailbox], true), Fifo);
        assert_eq!(choose_present_mode(&[Fifo, Immediate, Mailbox], false), Immediate);
        assert_eq!(choose_present_mode(&[Fifo, Mailbox], false), Mailbox);
        assert_eq!(choose_present_mode(&[Fifo, FifoRelaxed], false), FifoRelaxed);
        assert_eq!(choose_present_mode(&[Fifo], false), Fifo);
    }
}
