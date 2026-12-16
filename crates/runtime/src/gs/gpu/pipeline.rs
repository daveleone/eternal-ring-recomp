use super::types::*;

pub(super) const GS_SHADER: &str = include_str!("gs.wgsl");
pub(super) const MIP_SHADER: &str = include_str!("mip.wgsl");
pub(super) const BLIT_SHADER: &str = include_str!("blit.wgsl");

/// Shared core GPU resources initialized identically by [`super::GpuGs`] and [`super::SceneReplayer`].
pub(super) struct GsCoreResources {
    pub(super) shader: wgpu::ShaderModule,
    pub(super) pipeline_layout: wgpu::PipelineLayout,
    pub(super) uniform_bgl: wgpu::BindGroupLayout,
    pub(super) tex_bgl: wgpu::BindGroupLayout,
    pub(super) sampler_bgl: wgpu::BindGroupLayout,
    pub(super) sampler_bgs: [wgpu::BindGroup; 4],
    pub(super) reproj_bgl: wgpu::BindGroupLayout,
    pub(super) vu1_batch_buf: wgpu::Buffer,
    pub(super) vu1_batch_cap: usize,
    pub(super) vu1_raw_buf: wgpu::Buffer,
    pub(super) vu1_raw_cap: usize,
    pub(super) dummy_view: wgpu::TextureView,
    pub(super) dummy_tex_bg: wgpu::BindGroup,
    pub(super) vertex_buf: wgpu::Buffer,
    pub(super) vertex_cap: usize,
    pub(super) uniform_buf: wgpu::Buffer,
    pub(super) uniform_cap: usize,
    pub(super) uniform_bg: wgpu::BindGroup,
}

impl GsCoreResources {
    pub(super) fn new(device: &wgpu::Device, queue: &wgpu::Queue, prefix: &str) -> Self {
        let lbl = |suffix: &str| format!("{prefix}_{suffix}");
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some(&lbl("shader")),
            source: wgpu::ShaderSource::Wgsl(GS_SHADER.into()),
        });
        let uniform_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some(&lbl("uniform_bgl")),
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
            label: Some(&lbl("tex_bgl")),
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
            label: Some(&lbl("sampler_bgl")),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            }],
        });
        let sampler_bgs = make_sampler_bgs(device, &sampler_bgl, 1);
        let reproj_bgl = make_reproj_bgl(device);
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some(&lbl("pipeline_layout")),
            bind_group_layouts: &[Some(&uniform_bgl), Some(&tex_bgl), Some(&sampler_bgl), Some(&reproj_bgl)],
            immediate_size: 0,
        });

        let vu1_batch_cap = 256usize;
        let vu1_raw_cap = 4096usize;
        let vu1_batch_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&lbl("vu1_batches")),
            size: (vu1_batch_cap * std::mem::size_of::<Vu1BatchUniform>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let vu1_raw_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&lbl("vu1_raw_verts")),
            size: (vu1_raw_cap * std::mem::size_of::<[f32; 4]>()) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let dummy_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some(&lbl("dummy_tex")),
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
            label: Some(&lbl("dummy_bg")),
            layout: &tex_bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&dummy_view) }],
        });

        let vertex_cap = 4096;
        let vertex_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&lbl("vertices")),
            size: (vertex_cap * std::mem::size_of::<GpuVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_cap = 256 * UNIFORM_STRIDE;
        let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(&lbl("uniforms")),
            size: uniform_cap as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let uniform_bg = make_uniform_bg(device, &uniform_bgl, &uniform_buf);

        GsCoreResources {
            shader,
            pipeline_layout,
            uniform_bgl,
            tex_bgl,
            sampler_bgl,
            sampler_bgs,
            reproj_bgl,
            vu1_batch_buf,
            vu1_batch_cap,
            vu1_raw_buf,
            vu1_raw_cap,
            dummy_view,
            dummy_tex_bg,
            vertex_buf,
            vertex_cap,
            uniform_buf,
            uniform_cap,
            uniform_bg,
        }
    }
}

pub(super) fn create_gs_pipeline(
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

pub(super) fn make_reproj_bgl(device: &wgpu::Device) -> wgpu::BindGroupLayout {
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

pub(super) fn make_reproj_bg(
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

pub(super) fn make_identity_reproj(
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

pub(super) fn make_mip_pipeline(device: &wgpu::Device) -> (wgpu::BindGroupLayout, wgpu::ComputePipeline) {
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

pub(super) fn make_blit_pipeline(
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
pub(super) fn sampler_index(params: &DrawParams) -> usize {
    usize::from(params.wrap_u[0] == 1) | usize::from(params.wrap_v[0] == 1) << 1
}

pub(super) fn make_sampler_bgs(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    anisotropy: u16,
) -> [wgpu::BindGroup; 4] {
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

pub(super) fn make_uniform_bg(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    buffer: &wgpu::Buffer,
) -> wgpu::BindGroup {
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

pub(super) fn classify_blend(a: u32, b: u32, c: u32, d: u32) -> (BlendKind, u32) {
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

pub(super) fn blend_state(kind: BlendKind) -> Option<wgpu::BlendState> {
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
