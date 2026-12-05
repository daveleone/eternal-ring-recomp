//! The game's window. The game runs on its own thread and hands the picture
//! over at every vblank. The keyboard plays the controller; Tab switches to a
//! view of all of GS memory.

use anyhow::{Context, Result, anyhow};
use runtime::VblankHook;
use runtime::gs::{DisplayTexture, Frame, Gs};
use runtime::sif::pad::{Input, State, button};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::keyboard::{Key, KeyCode, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

const TITLE: &str = "Eternal Ring";
/// Pre-rendered `.PSS` movies are encoded for 4:3 displays.
const FMV_ASPECT: f32 = 4.0 / 3.0;

/// Shared `wgpu` handles created with the window so the GS can render on the
/// same GPU device and present without CPU readbacks.
pub struct GpuContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
}

enum Presented {
    Cpu(Frame, f32),
    Gpu(DisplayTexture, f32),
}

#[derive(Default)]
struct Screen {
    frame: Mutex<Option<Presented>>,
    memory_view: AtomicBool,
    /// Set when an external source (such as FMV playback) replaces the display,
    /// forcing the next vblank to refresh even if GS memory has not changed.
    dirty: AtomicBool,
}

/// Thread-safe handle for pushing rendered frames (e.g. cutscenes) to the window.
#[derive(Clone)]
pub struct FrameSender {
    screen: Arc<Screen>,
    proxy: EventLoopProxy<Wake>,
}

impl FrameSender {
    pub fn present(&self, frame: Frame) {
        *self.screen.frame.lock().unwrap() = Some(Presented::Cpu(frame, FMV_ASPECT));
        self.screen.dirty.store(true, Ordering::Relaxed);
        let _ = self.proxy.send_event(Wake::Frame);
    }
}

enum Wake {
    Frame,
    Exited(Result<(), String>),
}

type GameStart = Box<dyn FnOnce(VblankHook, FrameSender, GpuContext) -> Result<()> + Send + 'static>;

pub fn run(
    keyboard: Arc<Input>,
    aspect: f32,
    game: impl FnOnce(VblankHook, FrameSender, GpuContext) -> Result<()> + Send + 'static,
) -> Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event().build().context("opening the window")?;
    let screen = Arc::new(Screen::default());
    let proxy = event_loop.create_proxy();
    let mut app = App {
        screen,
        proxy,
        aspect,
        game: Some(Box::new(game)),
        keyboard,
        held: 0,
        window: None,
        gpu: None,
        outcome: Ok(()),
    };
    event_loop.run_app(&mut app)?;
    app.outcome
}

fn vblank_hook(screen: Arc<Screen>, proxy: EventLoopProxy<Wake>, aspect: f32) -> impl FnMut(&mut Gs) + Send + 'static {
    let mut was_memory_view = false;
    move |gs: &mut Gs| {
        let memory_view = screen.memory_view.load(Ordering::Relaxed);
        let forced = screen.dirty.swap(false, Ordering::Relaxed);
        let picture = if memory_view {
            Some(Presented::Cpu(gs.memory_view(), 1.0))
        } else if gs.has_gpu() {
            gs.display_texture().map(|tex| Presented::Gpu(tex, aspect))
        } else {
            // Coming back from the memory view or a cutscene, the picture is needed even unchanged.
            let frame = if was_memory_view || forced { gs.display() } else { gs.display_if_changed() };
            frame.map(|f| Presented::Cpu(f, aspect))
        };
        was_memory_view = memory_view;
        if let Some(picture) = picture {
            *screen.frame.lock().unwrap() = Some(picture);
            let _ = proxy.send_event(Wake::Frame);
        }
    }
}

struct App {
    screen: Arc<Screen>,
    proxy: EventLoopProxy<Wake>,
    aspect: f32,
    game: Option<GameStart>,
    keyboard: Arc<Input>,
    held: u16,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    outcome: Result<()>,
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let init_h = 720.0;
        let init_w = (init_h * self.aspect).round();
        let attributes =
            Window::default_attributes().with_title(TITLE).with_inner_size(LogicalSize::new(init_w, init_h));
        let started = event_loop.create_window(attributes).map_err(anyhow::Error::from).and_then(|w| {
            let window = Arc::new(w);
            Ok((window.clone(), Gpu::new(window)?))
        });
        match started {
            Ok((window, gpu)) => {
                if let Some(game) = self.game.take() {
                    let hook = vblank_hook(self.screen.clone(), self.proxy.clone(), self.aspect);
                    let sender = FrameSender { screen: self.screen.clone(), proxy: self.proxy.clone() };
                    let ctx = GpuContext { device: gpu.device.clone(), queue: gpu.queue.clone() };
                    let proxy = self.proxy.clone();
                    if let Err(e) = std::thread::Builder::new().name("game".into()).spawn(move || {
                        let result = game(Box::new(hook), sender, ctx).map_err(|e| format!("{e:#}"));
                        let _ = proxy.send_event(Wake::Exited(result));
                    }) {
                        self.outcome = Err(anyhow!(e).context("starting the game thread"));
                        event_loop.exit();
                        return;
                    }
                }
                self.window = Some(window);
                self.gpu = Some(gpu);
                eprintln!(
                    "[window] controller: arrows, Z cross, X circle, A square, S triangle, Q L1, W R1, \
                     1 L2, 2 R2, Enter Start, Backspace Select. Tab switches to GS memory"
                );
            }
            Err(e) => {
                self.outcome = Err(e.context("setting up the window (`--headless` runs without one)"));
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Frame => {
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Wake::Exited(result) => {
                self.outcome = result.map_err(|e| anyhow!(e));
                event_loop.exit();
            }
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let (Some(window), Some(gpu)) = (&self.window, &mut self.gpu) else { return };
        match event {
            // The game thread cannot be stopped: end the process with it.
            WindowEvent::CloseRequested => std::process::exit(0),
            WindowEvent::Resized(size) => gpu.resize(size.width, size.height),
            WindowEvent::KeyboardInput { event: KeyEvent { physical_key, logical_key, state, repeat, .. }, .. } => {
                if let PhysicalKey::Code(code) = physical_key
                    && let Some(bit) = key_button(code)
                {
                    self.held = if state == ElementState::Pressed { self.held | bit } else { self.held & !bit };
                    self.keyboard.set(State { buttons: self.held, ..State::default() });
                } else if logical_key == Key::Named(NamedKey::Tab) && state == ElementState::Pressed && !repeat {
                    let memory = !self.screen.memory_view.fetch_xor(true, Ordering::Relaxed);
                    window.set_title(if memory { "Eternal Ring: GS memory" } else { TITLE });
                }
            }
            // Keys let go of elsewhere would stay held.
            WindowEvent::Focused(false) => {
                self.held = 0;
                self.keyboard.set(State::default());
            }
            WindowEvent::RedrawRequested => {
                if let Some(presented) = self.screen.frame.lock().unwrap().take() {
                    match presented {
                        Presented::Cpu(frame, aspect) => gpu.upload(&frame, aspect),
                        Presented::Gpu(tex, aspect) => gpu.set_gpu_texture(tex, aspect),
                    }
                }
                if let Err(e) = gpu.draw() {
                    self.outcome = Err(e);
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }
}

/// By position, so other layouts get the same shape.
fn key_button(code: KeyCode) -> Option<u16> {
    Some(match code {
        KeyCode::ArrowUp => button::UP,
        KeyCode::ArrowDown => button::DOWN,
        KeyCode::ArrowLeft => button::LEFT,
        KeyCode::ArrowRight => button::RIGHT,
        KeyCode::KeyZ => button::CROSS,
        KeyCode::KeyX => button::CIRCLE,
        KeyCode::KeyA => button::SQUARE,
        KeyCode::KeyS => button::TRIANGLE,
        KeyCode::KeyQ => button::L1,
        KeyCode::KeyW => button::R1,
        KeyCode::Digit1 => button::L2,
        KeyCode::Digit2 => button::R2,
        KeyCode::Enter => button::START,
        KeyCode::Backspace => button::SELECT,
        _ => return None,
    })
}

const SHADER: &str = r"
@group(0) @binding(0) var picture: texture_2d<f32>;
@group(0) @binding(1) var picture_sampler: sampler;
@group(0) @binding(2) var<uniform> uv_rect: vec4<f32>;

struct Varyings {
    @builtin(position) position: vec4f,
    @location(0) uv: vec2f,
}

// One triangle that covers the viewport.
@vertex
fn vs_main(@builtin(vertex_index) i: u32) -> Varyings {
    let uv = vec2f(f32((i << 1u) & 2u), f32(i & 2u));
    var out: Varyings;
    out.position = vec4f(uv * vec2f(2.0, -2.0) + vec2f(-1.0, 1.0), 0.0, 1.0);
    out.uv = mix(uv_rect.xy, uv_rect.zw, uv);
    return out;
}

@fragment
fn fs_main(in: Varyings) -> @location(0) vec4f {
    return textureSample(picture, picture_sampler, in.uv);
}
";

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    uv_buf: wgpu::Buffer,
    cpu_picture: Option<CpuPicture>,
    gpu_bgs: HashMap<u64, wgpu::BindGroup>,
    active: Option<ActivePicture>,
    upload_buf: Vec<u8>,
}

struct CpuPicture {
    texture: wgpu::Texture,
    bind_group: wgpu::BindGroup,
}

enum ActivePicture {
    Cpu { aspect: f32 },
    Gpu { id: u64, _texture: wgpu::Texture, aspect: f32 },
}

impl Gpu {
    fn new(window: Arc<Window>) -> Result<Self> {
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
        surface.configure(&device, &config);

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("picture"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("picture"),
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
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let uv_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("picture_uv"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        write_uv(&queue, &uv_buf, [0.0, 0.0, 1.0, 1.0]);
        Ok(Gpu {
            surface,
            device,
            queue,
            config,
            pipeline,
            sampler,
            uv_buf,
            cpu_picture: None,
            gpu_bgs: HashMap::new(),
            active: None,
            upload_buf: Vec::new(),
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.config.width = width;
            self.config.height = height;
            self.surface.configure(&self.device, &self.config);
        }
    }

    fn upload(&mut self, frame: &Frame, aspect: f32) {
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
            let bind_group = self.make_bind_group(&view);
            self.cpu_picture = Some(CpuPicture { texture, bind_group });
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
        write_uv(&self.queue, &self.uv_buf, [0.0, 0.0, 1.0, 1.0]);
        self.active = Some(ActivePicture::Cpu { aspect });
    }

    fn set_gpu_texture(&mut self, tex: DisplayTexture, aspect: f32) {
        if self.gpu_bgs.len() > 16 {
            self.gpu_bgs.clear();
        }
        let id = tex.id;
        if !self.gpu_bgs.contains_key(&id) {
            let bg = self.make_bind_group(&tex.view);
            self.gpu_bgs.insert(id, bg);
        }
        write_uv(&self.queue, &self.uv_buf, tex.uv);
        self.active = Some(ActivePicture::Gpu { id, _texture: tex.texture, aspect });
    }

    fn make_bind_group(&self, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("picture"),
            layout: &self.pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 2, resource: self.uv_buf.as_entire_binding() },
            ],
        })
    }

    fn draw(&mut self) -> Result<()> {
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
            let draw_pair = match &self.active {
                Some(ActivePicture::Cpu { aspect }) => self.cpu_picture.as_ref().map(|p| (&p.bind_group, *aspect)),
                Some(ActivePicture::Gpu { id, aspect, .. }) => self.gpu_bgs.get(id).map(|bg| (bg, *aspect)),
                None => None,
            };
            if let Some((bind_group, aspect)) = draw_pair {
                let (x, y, w, h) = letterbox(self.config.width as f32, self.config.height as f32, aspect);
                pass.set_viewport(x, y, w, h, 0.0, 1.0);
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(output);
        Ok(())
    }
}

fn write_uv(queue: &wgpu::Queue, buf: &wgpu::Buffer, uv: [f32; 4]) {
    let mut bytes = [0u8; 16];
    for (dst, v) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(uv) {
        *dst = v.to_le_bytes();
    }
    queue.write_buffer(buf, 0, &bytes);
}

fn letterbox(width: f32, height: f32, aspect: f32) -> (f32, f32, f32, f32) {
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
}
