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
use runtime::sif::save_gate::SaveGate;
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

mod pacing;
mod present;
use pacing::PresentDiag;
use present::{Gpu, letterbox};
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
    Movie(crate::fmv::Frame),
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
    pub fn present(&self, frame: crate::fmv::Frame) {
        self.interp.reset();
        *self.screen.frame.lock().unwrap() = Some(Presented::Movie(frame));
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

pub struct WindowOptions {
    pub controls: Keyboard,
    pub config: Arc<SharedConfig>,
    pub gamepads: Gamepads,
    pub pause_menu: Arc<PauseMenuBridge>,
    pub art: Arc<OnceLock<GameArt>>,
    pub level: Arc<Level>,
    pub interp: SharedInterpolator,
    pub steering: Vec<Arc<Steering>>,
    pub saves: Arc<SaveGate>,
}
pub fn run(
    WindowOptions { controls, config, gamepads, pause_menu, art, level, interp, steering, saves }: WindowOptions,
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
        gamepad: gamepads.menu_input,
        rumble: gamepads.rumble,
        pause_menu,
        navigation: Default::default(),
        menu_poll: Instant::now(),
        game: Some(Box::new(game)),
        controls,
        menu,
        level,
        interp,
        steering,
        saves: saves.clone(),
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
    // After an error in the window the game may still be running.
    saves.close();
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
    navigation: pacing::Navigation,
    menu_poll: Instant,
    game: Option<GameStart>,
    controls: Keyboard,
    menu: OptionsMenu,
    level: Arc<Level>,
    interp: SharedInterpolator,
    steering: Vec<Arc<Steering>>,
    saves: Arc<SaveGate>,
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
    /// The game thread cannot be stopped: ends the process with it, once it is not saving.
    fn quit(&self) -> ! {
        self.rumble.stop();
        self.saves.close();
        std::process::exit(0)
    }

    fn open_menu(&mut self, window: &Window, from_pause_menu: bool) {
        self.recapture_on_close = self.controls.is_captured();
        self.controls.release(window);
        self.navigation = Default::default();
        self.navigation.poll(self.gamepad.get(), Instant::now());
        if from_pause_menu {
            self.menu.open_from_pause_menu();
        } else {
            self.menu.open();
        }
        self.pause_menu.set_menu_open(true);
        self.rumble.set_menu_open(true);
    }

    fn finish_menu_action(&mut self, window: &Window, effect: MenuEffect) {
        if effect.quit {
            self.quit()
        }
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
        let mut attributes = Window::default_attributes()
            .with_title(TITLE)
            .with_inner_size(LogicalSize::new(display.window_width, display.window_height));
        if display.fullscreen {
            attributes = attributes.with_fullscreen(Some(Fullscreen::Borderless(None)));
        }
        let started = event_loop
            .create_window(attributes.clone())
            .or_else(|err| {
                if cfg!(target_os = "linux") && std::env::var_os("WAYLAND_DISPLAY").is_some() {
                    event_loop.create_window(attributes.with_decorations(false))
                } else {
                    Err(err)
                }
            })
            .map_err(anyhow::Error::from)
            .and_then(|w| {
                let window = Arc::new(w);
                Ok((window.clone(), Gpu::new(window, display.vsync)?))
            });
        match started {
            Ok((window, gpu)) => {
                let size = window.inner_size();
                self.config.window_size(size.width, size.height);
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
                    if let Err(e) =
                        std::thread::Builder::new().name(crate::crash::GAME_THREAD.into()).spawn(move || {
                            let result = game(Box::new(hook), sender, ctx).map_err(|e| format!("{e:#}"));
                            let _ = proxy.send_event(Wake::Exited(result));
                        })
                    {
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
        // Paused software rendering may produce no vblank wakeups.
        if self.menu.is_open() {
            let now = Instant::now();
            if now >= self.menu_poll {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
                self.menu_poll = now + Duration::from_secs_f64(1. / 60.);
            }
            event_loop.set_control_flow(ControlFlow::WaitUntil(self.menu_poll));
            return;
        }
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
            WindowEvent::CloseRequested => self.quit(),
            WindowEvent::Resized(size) => {
                self.config.window_size(size.width, size.height);
                if size.width > 0 && size.height > 0 && window.fullscreen().is_none() && !window.is_maximized() {
                    let logical = size.to_logical::<u32>(window.scale_factor());
                    self.config.update(|cfg| {
                        if !cfg.display.fullscreen {
                            cfg.display.window_width = logical.width;
                            cfg.display.window_height = logical.height;
                        }
                    });
                }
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
                                let eff = if code == KeyCode::Tab
                                    && self.modifiers.shift_key()
                                    && !self.menu.is_rebinding()
                                {
                                    self.menu.switch_tab(-1);
                                    MenuEffect::default()
                                } else {
                                    self.menu.handle_key(code)
                                };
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
                if state == ElementState::Released && button == MouseButton::Left {
                    self.menu.end_drag();
                }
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
                    self.menu.end_drag();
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
                    let newly = self.navigation.poll(self.gamepad.get(), Instant::now());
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
                        Presented::Movie(frame) => {
                            self.last_authoritative = None;
                            gpu.upload_movie(&frame);
                        }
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
                let overlay = self.menu.is_open().then(|| self.menu.changed_pixels());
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
