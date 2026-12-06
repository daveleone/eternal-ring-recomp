//! The game's window. The game runs on its own thread and hands the picture
//! over at every vblank. The keyboard and mouse play the controller (see
//! `controls`); F9 / Esc opens the PC options menu, F11 toggles borderless
//! fullscreen, and F8 switches to a view of all of GS memory. The options
//! can show the game's frame rate in the top-right corner.

use crate::audio::Level;
use crate::config::{FpsLimit, SharedConfig};
use crate::controls::Keyboard;
use crate::fps::{FlipDetector, FpsMeter};
use crate::fxaa::{OVERLAY_SHADER, PRESENT_SHADER};
use crate::game_art::GameArt;
use crate::gamepad::{Gamepads, Rumble};
use crate::menu::{FPS_BADGE_H, FPS_BADGE_W, MENU_H, MENU_W, MenuEffect, OptionsMenu, render_fps_badge};
use anyhow::{Context, Result, anyhow};
use runtime::VblankHook;
use runtime::gs::{DisplayTexture, Frame, Gs, SceneReplayer};
use runtime::interp::SharedInterpolator;
use runtime::pause_menu::PauseMenuBridge;
use runtime::player::Steering;
use runtime::prompts::ActiveInput;
use runtime::sif::pad::Input;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{DeviceEvent, DeviceId, ElementState, KeyEvent, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, ModifiersState, PhysicalKey};
use winit::window::{Fullscreen, Window, WindowId};

const TITLE: &str = "Eternal Ring";
/// Pre-rendered `.PSS` movies are encoded for 4:3 displays.
const FMV_ASPECT: f32 = 4.0 / 3.0;
const MENU_ASPECT: f32 = MENU_W as f32 / MENU_H as f32;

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
    /// New pictures the game has shown, cutscene frames included.
    flips: AtomicU32,
}

/// Thread-safe handle for pushing rendered frames (e.g. cutscenes) to the window.
#[derive(Clone)]
pub struct FrameSender {
    screen: Arc<Screen>,
    interp: SharedInterpolator,
    proxy: EventLoopProxy<Wake>,
}

impl FrameSender {
    pub fn present(&self, frame: Frame) {
        self.interp.reset();
        *self.screen.frame.lock().unwrap() = Some(Presented::Cpu(frame, FMV_ASPECT));
        self.screen.dirty.store(true, Ordering::Relaxed);
        self.screen.flips.fetch_add(1, Ordering::Relaxed);
        let _ = self.proxy.send_event(Wake::Frame);
    }
}

enum Wake {
    Frame,
    Exited(Result<(), String>),
}

type GameStart = Box<dyn FnOnce(VblankHook, FrameSender, GpuContext) -> Result<()> + Send + 'static>;

#[allow(clippy::too_many_arguments)]
pub fn run(
    controls: Keyboard,
    config: Arc<SharedConfig>,
    gamepads: Gamepads,
    pause_menu: Arc<PauseMenuBridge>,
    art: Arc<OnceLock<GameArt>>,
    level: Arc<Level>,
    interp: SharedInterpolator,
    steering: Vec<Arc<Steering>>,
    game: impl FnOnce(VblankHook, FrameSender, GpuContext) -> Result<()> + Send + 'static,
) -> Result<()> {
    let event_loop = EventLoop::<Wake>::with_user_event().build().context("opening the window")?;
    let screen = Arc::new(Screen::default());
    let proxy = event_loop.create_proxy();
    let active_input = controls.active_input();
    let menu = OptionsMenu::new(config.clone(), art.clone(), active_input.clone());
    let mut app = App {
        fps: FpsMeter::new(Instant::now(), 0),
        fps_shown: None,
        fps_mode_high: false,
        presented_frames: 0,
        art,
        active_input,
        fps_pixels: vec![0; (FPS_BADGE_W * FPS_BADGE_H * 4) as usize],
        screen,
        proxy,
        config,
        gamepad: gamepads.input,
        rumble: gamepads.rumble,
        pause_menu,
        last_pad_buttons: 0,
        game: Some(Box::new(game)),
        controls,
        menu,
        level,
        interp,
        steering,
        recapture_on_close: false,
        cursor_pos: (0.0, 0.0),
        modifiers: ModifiersState::empty(),
        window: None,
        gpu: None,
        replayer: None,
        last_authoritative: None,
        next_frame_at: None,
        present_diag: PresentDiag::default(),
        outcome: Ok(()),
    };
    event_loop.run_app(&mut app)?;
    app.outcome
}

fn vblank_hook(
    screen: Arc<Screen>,
    proxy: EventLoopProxy<Wake>,
    config: Arc<SharedConfig>,
    aspect_source: Arc<AtomicU32>,
    pause_menu: Arc<PauseMenuBridge>,
    interp: SharedInterpolator,
) -> impl FnMut(&mut Gs) + Send + 'static {
    let mut was_memory_view = false;
    let mut flips = FlipDetector::default();
    let mut applied_gen = None;
    let mut allow_high_fps = config.snapshot().display.fps_limit.allows_high_fps();
    move |gs: &mut Gs| {
        if flips.flipped(gs) {
            screen.flips.fetch_add(1, Ordering::Relaxed);
        }
        let cur_gen = config.generation();
        if applied_gen != Some(cur_gen) {
            applied_gen = Some(cur_gen);
            allow_high_fps = config.snapshot().display.fps_limit.allows_high_fps();
        }
        let memory_view = screen.memory_view.load(Ordering::Relaxed);
        let forced = screen.dirty.swap(false, Ordering::Relaxed);
        let aspect = f32::from_bits(aspect_source.load(Ordering::Relaxed));
        let picture = if memory_view {
            gs.set_gpu_record_replay(false);
            interp.reset();
            Some(Presented::Cpu(gs.memory_view(), 1.0))
        } else if gs.has_gpu() {
            let tex = gs.display_texture();
            gs.set_gpu_record_replay(allow_high_fps);
            if !allow_high_fps {
                interp.reset();
            }
            tex.map(|tex| Presented::Gpu(tex, aspect))
        } else {
            // Coming back from the memory view or a cutscene, the picture is needed even unchanged.
            let frame = if was_memory_view || forced { gs.display() } else { gs.display_if_changed() };
            frame.map(|f| Presented::Cpu(f, aspect))
        };
        was_memory_view = memory_view;
        if let Some(picture) = picture {
            *screen.frame.lock().unwrap() = Some(picture);
            let _ = proxy.send_event(Wake::Frame);
        } else if pause_menu.has_open_request() {
            let _ = proxy.send_event(Wake::Frame);
        }
    }
}

#[derive(Default)]
struct PresentDiag {
    window_start: Option<Instant>,
    replay: u32,
    fallback: u32,
    base60: u32,
}

impl PresentDiag {
    fn maybe_report(&mut self, now: Instant, limit: FpsLimit, vsync: bool, mode: wgpu::PresentMode) {
        if !runtime::interp::debug_enabled() {
            return;
        }
        let start = *self.window_start.get_or_insert(now);
        if now.saturating_duration_since(start) < Duration::from_secs(1) {
            return;
        }
        eprintln!(
            "[interp] present: replay={} fallback={} base60={} limit={} vsync={} mode={:?}",
            self.replay,
            self.fallback,
            self.base60,
            limit.label(),
            vsync,
            mode,
        );
        self.window_start = Some(now);
        self.replay = 0;
        self.fallback = 0;
        self.base60 = 0;
    }
}

struct App {
    fps: FpsMeter,
    /// What the badge says now, in whole frames per second, and whether in the game's font.
    fps_shown: Option<(Option<u32>, bool)>,
    fps_mode_high: bool,
    presented_frames: u32,
    art: Arc<OnceLock<GameArt>>,
    active_input: Arc<ActiveInput>,
    fps_pixels: Vec<u8>,
    screen: Arc<Screen>,
    proxy: EventLoopProxy<Wake>,
    config: Arc<SharedConfig>,
    gamepad: Arc<Input>,
    rumble: Arc<Rumble>,
    pause_menu: Arc<PauseMenuBridge>,
    last_pad_buttons: u16,
    game: Option<GameStart>,
    controls: Keyboard,
    menu: OptionsMenu,
    level: Arc<Level>,
    interp: SharedInterpolator,
    steering: Vec<Arc<Steering>>,
    recapture_on_close: bool,
    cursor_pos: (f32, f32),
    modifiers: ModifiersState,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    replayer: Option<SceneReplayer>,
    last_authoritative: Option<(DisplayTexture, f32)>,
    next_frame_at: Option<Instant>,
    present_diag: PresentDiag,
    outcome: Result<()>,
}

impl App {
    fn open_menu(&mut self, window: &Window, from_pause_menu: bool) {
        self.recapture_on_close = self.controls.is_captured();
        self.controls.release(window);
        self.last_pad_buttons = self.gamepad.get().buttons;
        if from_pause_menu {
            self.menu.open_from_pause_menu();
        } else {
            self.menu.open();
        }
        self.pause_menu.set_menu_open(true);
        self.rumble.set_menu_open(true);
    }

    fn finish_menu_action(&mut self, window: &Window, effect: MenuEffect) {
        self.apply_effect(window, effect);
        if !self.menu.is_open() {
            self.pause_menu.set_menu_open(false);
            self.rumble.set_menu_open(false);
            if std::mem::take(&mut self.recapture_on_close) && self.config.snapshot().controls.modern {
                self.controls.set_captured(window, true);
            }
        }
    }

    fn apply_effect(&mut self, window: &Window, effect: MenuEffect) {
        if let Some(fullscreen) = effect.set_fullscreen {
            window.set_fullscreen(fullscreen.then_some(Fullscreen::Borderless(None)));
            self.controls.reassert_capture(window);
        }
        if let Some((w, h)) = effect.resize_window {
            let _ = window.request_inner_size(LogicalSize::new(w, h));
            self.controls.reassert_capture(window);
        }
    }

    fn toggle_fullscreen(&mut self, window: &Window) {
        let mut now_full = false;
        self.config.update(|cfg| {
            cfg.display.fullscreen = !cfg.display.fullscreen;
            now_full = cfg.display.fullscreen;
        });
        window.set_fullscreen(now_full.then_some(Fullscreen::Borderless(None)));
        self.controls.reassert_capture(window);
    }

    fn high_fps_active(&self, limit: FpsLimit) -> bool {
        limit.allows_high_fps()
            && !self.menu.is_open()
            && !self.screen.memory_view.load(Ordering::Relaxed)
            && self.interp.has_frame()
    }

    /// Redraws the badge only when the number on it changes.
    fn update_fps_badge(&mut self, high_fps: bool) {
        let now = Instant::now();
        let counter = if high_fps { self.presented_frames } else { self.screen.flips.load(Ordering::Relaxed) };
        if self.fps_mode_high != high_fps {
            self.fps_mode_high = high_fps;
            self.fps = FpsMeter::new(now, counter);
        }
        let fps = self.fps.sample(now, counter);
        let art = self.art.get();
        let shown = (fps.map(|f| f.round() as u32), art.is_some());
        if self.fps_shown != Some(shown)
            && let Some(gpu) = &self.gpu
        {
            render_fps_badge(&mut self.fps_pixels, fps, art);
            gpu.set_fps_badge(&self.fps_pixels);
            self.fps_shown = Some(shown);
        }
    }

    fn map_cursor_to_menu(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        let gpu = self.gpu.as_ref()?;
        let (vx, vy, vw, vh) = letterbox(gpu.config.width as f32, gpu.config.height as f32, MENU_ASPECT);
        if vw <= 0.0 || vh <= 0.0 {
            return None;
        }
        let mx = (px - vx) / vw * MENU_W as f32;
        let my = (py - vy) / vh * MENU_H as f32;
        Some((mx, my))
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        let display = self.config.snapshot().display;
        let icon = winit::window::Icon::from_rgba(
            include_bytes!("../../../assets/icon_64.rgba").to_vec(),
            64,
            64,
        )
        .ok();
        let mut attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_window_icon(icon)
            .with_inner_size(LogicalSize::new(display.window_width, display.window_height));
        if display.fullscreen {
            attributes = attributes.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let started = event_loop.create_window(attributes).map_err(anyhow::Error::from).and_then(|w| {
            let window = Arc::new(w);
            Ok((window.clone(), Gpu::new(window, display.vsync)?))
        });
        match started {
            Ok((window, gpu)) => {
                if let Some(game) = self.game.take() {
                    let hook = vblank_hook(
                        self.screen.clone(),
                        self.proxy.clone(),
                        self.config.clone(),
                        self.config.aspect_source(),
                        self.pause_menu.clone(),
                        self.interp.clone(),
                    );
                    let sender = FrameSender {
                        screen: self.screen.clone(),
                        interp: self.interp.clone(),
                        proxy: self.proxy.clone(),
                    };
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
                self.replayer = Some(SceneReplayer::new(gpu.device.clone(), gpu.queue.clone()));
                self.window = Some(window);
                self.gpu = Some(gpu);
                eprintln!(
                    "[window] {}. F9 / Esc opens PC options, F11 fullscreen, F8 switches to GS memory",
                    self.controls.describe()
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
                let limit = self.config.snapshot().display.fps_limit;
                let deferred_by_cap = self.high_fps_active(limit)
                    && limit.target_fps().is_some()
                    && self.next_frame_at.is_some_and(|t| Instant::now() < t)
                    && !self.pause_menu.has_open_request();
                if !deferred_by_cap && let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
            Wake::Exited(result) => {
                self.outcome = result.map_err(|e| anyhow!(e));
                event_loop.exit();
            }
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let limit = self.config.snapshot().display.fps_limit;
        if self.high_fps_active(limit) {
            if let Some(cap) = limit.target_fps() {
                let now = Instant::now();
                let target = self.next_frame_at.unwrap_or(now);
                if now >= target {
                    event_loop.set_control_flow(ControlFlow::Wait);
                    if let Some(w) = &self.window {
                        w.request_redraw();
                    }
                } else {
                    let _ = cap;
                    event_loop.set_control_flow(ControlFlow::WaitUntil(target));
                }
            } else {
                self.next_frame_at = None;
                event_loop.set_control_flow(ControlFlow::Wait);
                if let Some(w) = &self.window {
                    w.request_redraw();
                }
            }
        } else {
            self.next_frame_at = None;
            event_loop.set_control_flow(ControlFlow::Wait);
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(window) = self.window.clone() else { return };
        match event {
            // The game thread cannot be stopped: end the process with it.
            WindowEvent::CloseRequested => {
                self.rumble.stop();
                std::process::exit(0)
            }
            WindowEvent::Resized(size) => {
                if let Some(gpu) = &mut self.gpu {
                    gpu.resize(size.width, size.height);
                }
                self.controls.reassert_capture(&window);
            }
            WindowEvent::Moved(_) => {
                self.controls.reassert_capture(&window);
            }
            WindowEvent::ModifiersChanged(mods) => {
                self.modifiers = mods.state();
            }
            WindowEvent::KeyboardInput { event: KeyEvent { physical_key, state, repeat, .. }, .. } => {
                let pressed = state == ElementState::Pressed;
                if let PhysicalKey::Code(code) = physical_key {
                    // F11 or Alt+Enter toggles borderless fullscreen anytime (unless rebinding).
                    if pressed
                        && !repeat
                        && !self.menu.is_rebinding()
                        && (code == KeyCode::F11 || (code == KeyCode::Enter && self.modifiers.alt_key()))
                    {
                        self.toggle_fullscreen(&window);
                        window.request_redraw();
                        return;
                    }
                    if self.menu.is_open() {
                        if pressed {
                            self.active_input.report_keyboard_mouse();
                            let allow_repeat = matches!(
                                code,
                                KeyCode::ArrowUp
                                    | KeyCode::ArrowDown
                                    | KeyCode::ArrowLeft
                                    | KeyCode::ArrowRight
                                    | KeyCode::KeyW
                                    | KeyCode::KeyS
                                    | KeyCode::KeyA
                                    | KeyCode::KeyD
                            );
                            if !repeat || allow_repeat {
                                let eff = self.menu.handle_key(code);
                                self.finish_menu_action(&window, eff);
                                window.request_redraw();
                            }
                        }
                        return;
                    }
                    // Esc, F9 or F10 opens the PC options menu immediately (releasing mouse capture if active).
                    if pressed && !repeat && matches!(code, KeyCode::Escape | KeyCode::F9 | KeyCode::F10) {
                        self.active_input.report_keyboard_mouse();
                        self.open_menu(&window, false);
                        window.request_redraw();
                        return;
                    }
                    // F8 toggles the GS VRAM memory debug view (freeing Tab for the in-game inventory menu).
                    if pressed && !repeat && code == KeyCode::F8 {
                        let memory = !self.screen.memory_view.fetch_xor(true, Ordering::Relaxed);
                        window.set_title(if memory { "Eternal Ring: GS memory" } else { TITLE });
                        return;
                    }
                    let _ = self.controls.key(&window, code, pressed, repeat);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let (nx, ny) = (position.x as f32, position.y as f32);
                let moved = (nx - self.cursor_pos.0).abs() + (ny - self.cursor_pos.1).abs();
                self.cursor_pos = (nx, ny);
                if self.menu.is_open() {
                    if moved >= 2.0 {
                        self.active_input.report_keyboard_mouse();
                    }
                    if let Some((mx, my)) = self.map_cursor_to_menu(nx, ny) {
                        self.menu.handle_mouse_move(mx, my);
                        window.request_redraw();
                    }
                } else {
                    self.controls.center_cursor_if_needed(&window, nx, ny);
                }
            }
            WindowEvent::CursorLeft { .. } => {
                if !self.menu.is_open() {
                    self.controls.reassert_capture(&window);
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                if self.menu.is_open() {
                    if state == ElementState::Pressed {
                        self.active_input.report_keyboard_mouse();
                        if self.menu.is_rebinding() {
                            self.menu.handle_mouse_rebind(button);
                            window.request_redraw();
                        } else if button == MouseButton::Right {
                            self.menu.close();
                            self.finish_menu_action(&window, MenuEffect::default());
                            window.request_redraw();
                        } else if button == MouseButton::Left
                            && let Some((mx, my)) = self.map_cursor_to_menu(self.cursor_pos.0, self.cursor_pos.1)
                        {
                            let eff = self.menu.handle_mouse_click(mx, my);
                            self.finish_menu_action(&window, eff);
                            window.request_redraw();
                        }
                    }
                    return;
                }
                self.controls.mouse_button(&window, button, state == ElementState::Pressed);
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let lines = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y.round() as i32,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 24.0).round() as i32,
                };
                if lines != 0 {
                    if self.menu.is_open() {
                        self.active_input.report_keyboard_mouse();
                        self.menu.handle_scroll(lines);
                        window.request_redraw();
                    } else {
                        self.controls.mouse_wheel(lines);
                    }
                }
            }
            WindowEvent::Focused(focused) => {
                self.level.set_focused(focused);
                self.rumble.set_focused(focused);
                if !focused {
                    self.recapture_on_close = false;
                    self.controls.release(&window);
                } else {
                    self.controls.reassert_capture(&window);
                }
            }
            WindowEvent::RedrawRequested => {
                if self.pause_menu.take_open_request() {
                    self.open_menu(&window, true);
                }
                if self.menu.is_open() {
                    let buttons = self.gamepad.get().buttons;
                    let newly = buttons & !self.last_pad_buttons;
                    self.last_pad_buttons = buttons;
                    if newly != 0 {
                        let eff = self.menu.handle_pad(newly);
                        self.finish_menu_action(&window, eff);
                    }
                }
                let display = self.config.snapshot().display;
                let high_fps = self.high_fps_active(display.fps_limit);
                let was_high_fps = self.fps_mode_high;
                if high_fps {
                    self.presented_frames = self.presented_frames.wrapping_add(1);
                    if let Some(cap) = display.fps_limit.target_fps() {
                        let period = Duration::from_secs_f64(1.0 / f64::from(cap));
                        let now = Instant::now();
                        self.next_frame_at = Some(match self.next_frame_at {
                            Some(prev) if prev + period > now => prev + period,
                            _ => now + period,
                        });
                    } else {
                        self.next_frame_at = None;
                    }
                } else {
                    self.next_frame_at = None;
                }
                if display.show_fps {
                    self.update_fps_badge(high_fps);
                } else {
                    self.fps_mode_high = high_fps;
                }
                let Some(gpu) = &mut self.gpu else { return };
                if let Some(presented) = self.screen.frame.lock().unwrap().take() {
                    match presented {
                        Presented::Cpu(frame, aspect) => {
                            self.last_authoritative = None;
                            gpu.upload(&frame, aspect);
                        }
                        Presented::Gpu(tex, aspect) => {
                            self.last_authoritative = Some((tex.clone(), aspect));
                            gpu.set_gpu_texture(tex, aspect);
                        }
                    }
                }
                if high_fps && let Some(replayer) = &mut self.replayer {
                    let steering = &self.steering;
                    let (corr, rec_frame) = self.interp.sample_with_frame(Instant::now(), || {
                        steering.iter().fold((0.0f32, 0.0f32), |acc, s| {
                            let (y, p) = s.peek_look();
                            (acc.0 + y, acc.1 + p)
                        })
                    });
                    if corr.active
                        && let Some((rec, aspect)) = rec_frame
                    {
                        let replayed = replayer.replay(&rec, corr.az, corr.cz, true, &corr.matrices);
                        gpu.set_gpu_texture(replayed, aspect);
                        self.present_diag.replay += 1;
                    } else if let Some((tex, auth_aspect)) = &self.last_authoritative {
                        gpu.set_gpu_texture(tex.clone(), *auth_aspect);
                        self.present_diag.fallback += 1;
                    }
                } else {
                    self.present_diag.base60 += 1;
                    if was_high_fps && let Some((tex, aspect)) = &self.last_authoritative {
                        gpu.set_gpu_texture(tex.clone(), *aspect);
                    }
                }
                gpu.set_vsync(display.vsync);
                self.present_diag.maybe_report(
                    Instant::now(),
                    display.fps_limit,
                    display.vsync,
                    gpu.config.present_mode,
                );
                let overlay = self.menu.is_open().then(|| self.menu.render());
                if let Err(e) = gpu.draw(display.anti_aliasing.fxaa(), display.sharp_filter, display.show_fps, overlay)
                {
                    self.outcome = Err(e);
                    event_loop.exit();
                }
            }
            _ => {}
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        if !self.menu.is_open()
            && let DeviceEvent::MouseMotion { delta: (dx, dy) } = event
        {
            self.controls.mouse_moved(dx, dy);
        }
    }
}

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

enum ActivePicture {
    Cpu { aspect: f32 },
    Gpu { id: u64, _texture: wgpu::Texture, width: u32, height: u32, uv: [f32; 4], aspect: f32 },
}

struct Gpu {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    present_modes: Vec<wgpu::PresentMode>,
    pipeline: wgpu::RenderPipeline,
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
    fn new(window: Arc<Window>, vsync: bool) -> Result<Self> {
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

        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("picture"),
            source: wgpu::ShaderSource::Wgsl(PRESENT_SHADER.into()),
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

    fn set_fps_badge(&self, pixels: &[u8]) {
        self.queue.write_texture(
            self.fps_tex.as_image_copy(),
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(FPS_BADGE_W * 4), rows_per_image: None },
            wgpu::Extent3d { width: FPS_BADGE_W, height: FPS_BADGE_H, depth_or_array_layers: 1 },
        );
    }

    fn set_vsync(&mut self, vsync: bool) {
        let mode = choose_present_mode(&self.present_modes, vsync);
        if self.config.present_mode != mode {
            self.config.present_mode = mode;
            if self.config.width > 0 && self.config.height > 0 {
                self.surface.configure(&self.device, &self.config);
            }
        }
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

    fn set_gpu_texture(&mut self, tex: DisplayTexture, aspect: f32) {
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

    fn draw(&mut self, fxaa: bool, sharp_filter: bool, show_fps: bool, overlay: Option<&[u8]>) -> Result<()> {
        if let Some(pixels) = overlay {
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
            None => None,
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
