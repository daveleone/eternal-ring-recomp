#![cfg_attr(all(not(debug_assertions), feature = "dist"), windows_subsystem = "windows")]

mod audio;
mod config;
mod controls;
mod fmv;
mod fps;
mod fxaa;
mod game_art;
mod gamecode;
mod gamepad;
mod menu;
mod menu_font;
mod paths;
mod window;

use anyhow::{Context, Result, bail};
use config::SharedConfig;
use game_art::ArtLoader;
use runtime::audio::buffer::AudioBuffer;
use runtime::gs::Gs;
use runtime::interp::SharedInterpolator;
use runtime::mem::Memory;
use runtime::pause_menu::PauseMenuBridge;
use runtime::player::Steering;
use runtime::prompts::{ActiveInput, PromptSpriteSwapper};
use runtime::sif::pad::{Input, Rumble};
use runtime::sif::save_gate::SaveGate;
use runtime::{Runtime, VblankHook};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use window::FrameSender;

fn main() -> Result<()> {
    let result = start();
    #[cfg(windows)]
    if let Err(err) = &result {
        let msg = format!("Eternal Ring could not start or continue.\n\n{err:#}");
        for dir in
            [paths::exe_dir(), config::default_path().parent().map(std::path::Path::to_owned)].into_iter().flatten()
        {
            if std::fs::write(dir.join("eternal-ring-crash.log"), &msg).is_ok() {
                break;
            }
        }
        if cfg!(feature = "dist") && !cfg!(debug_assertions) {
            #[link(name = "user32")]
            unsafe extern "system" {
                fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, title: *const u16, flags: u32) -> i32;
            }
            let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
            // SAFETY: Both UTF-16 buffers are terminated and live through the synchronous call.
            unsafe {
                MessageBoxW(std::ptr::null_mut(), wide(&msg).as_ptr(), wide("Eternal Ring").as_ptr(), 0x10);
            }
        }
    }
    result
}
fn start() -> Result<()> {
    let code = gamecode::load()?;
    if std::env::args().skip(1).any(|a| a == "--check") {
        return check(&code);
    }
    let config = SharedConfig::load(config::default_path());
    let active_input = Arc::new(ActiveInput::default());
    let gamepads = gamepad::spawn(config.clone(), active_input.clone());
    let (gamepad, sticks, rumble) = (gamepads.input.clone(), gamepads.steering.clone(), gamepads.rumble.motors());
    if std::env::args().skip(1).any(|a| a == "--headless") {
        return run(code, None, vec![gamepad], vec![sticks], rumble, config);
    }
    let pause_menu = PauseMenuBridge::new();
    let in_gameplay = Arc::new(AtomicBool::new(false));
    let (keyboard, mouse) = (Arc::new(Input::default()), Arc::new(Steering::default()));
    let controls = controls::Keyboard::new(
        config.clone(),
        keyboard.clone(),
        mouse.clone(),
        in_gameplay.clone(),
        active_input.clone(),
    );
    let rt_pause_menu = pause_menu.clone();
    let art = Arc::new(OnceLock::new());
    let rt_art = art.clone();
    let rt_active_input = active_input.clone();
    let level = audio::Level::new(config.clone());
    let rt_level = level.clone();
    let interp = SharedInterpolator::default();
    let rt_interp = interp.clone();
    let saves = Arc::new(SaveGate::default());
    let rt_saves = saves.clone();
    let steering_sources = vec![mouse.clone(), sticks.clone()];
    let outcome = window::run(
        window::WindowOptions {
            controls,
            config: config.clone(),
            gamepads: gamepads.clone(),
            pause_menu,
            art,
            level,
            interp,
            steering: steering_sources,
            saves,
        },
        move |on_vblank, frames, gpu| {
            let frontend = Frontend {
                on_vblank,
                frames,
                gpu,
                pause_menu: rt_pause_menu,
                art: ArtLoader::new(rt_art.clone()),
                art_slot: rt_art,
                active_input: rt_active_input,
                in_gameplay,
                level: rt_level,
                interp: rt_interp,
                saves: rt_saves,
            };
            run(code, Some(frontend), vec![keyboard, gamepad], vec![mouse, sticks], rumble, config)
        },
    );
    gamepads.rumble.stop();
    outcome
}

/// `--check`: the game code loads and the game's files are where they should be.
fn check(code: &gamecode::GameCode) -> Result<()> {
    let elf = paths::game_dir().join("SLUS_200.15");
    if !elf.is_file() {
        bail!("{} is missing", elf.display());
    }
    let from = code.library.as_ref().map_or("linked in".to_string(), |p| p.display().to_string());
    println!(
        "eternal-ring: OK: {} functions, {} hooks, {} VU1 programs ({from}); game files in {}",
        code.funcs.len(),
        code.hooks.len(),
        code.vu1.len(),
        paths::game_dir().display()
    );
    Ok(())
}

struct Frontend {
    on_vblank: VblankHook,
    frames: FrameSender,
    gpu: window::GpuContext,
    pause_menu: Arc<PauseMenuBridge>,
    art: ArtLoader,
    art_slot: Arc<OnceLock<game_art::GameArt>>,
    active_input: Arc<ActiveInput>,
    in_gameplay: Arc<AtomicBool>,
    level: Arc<audio::Level>,
    interp: SharedInterpolator,
    saves: Arc<SaveGate>,
}

/// Applies resolution scale, MSAA, and anisotropy changes at vblank, captures
/// the game's original menu art, and keeps in-game button prompt sprites synced
/// with the active input device (Keyboard/Mouse vs. Gamepad).
fn live_display(
    config: Arc<SharedConfig>,
    mut hook: Option<VblankHook>,
    mut art: Option<ArtLoader>,
    art_slot: Option<Arc<OnceLock<game_art::GameArt>>>,
    active_input: Option<Arc<ActiveInput>>,
) -> impl FnMut(&mut Gs, &mut Memory) + 'static {
    let mut applied = None;
    let mut prompt_swapper = PromptSpriteSwapper::default();
    let mut controls = config.snapshot().controls;
    let mut prompt_bindings = controls.bindings.prompt_bindings(controls.modern);
    move |gs: &mut Gs, mem: &mut Memory| {
        if let Some(art) = &mut art {
            art.poll(mem);
        }
        let generation = config.generation();
        if applied != Some(generation) {
            applied = Some(generation);
            let snap = config.snapshot();
            let display = snap.display;
            controls = snap.controls;
            prompt_bindings = controls.bindings.prompt_bindings(controls.modern);
            if gs.has_gpu() {
                if (gs.gpu_scale(), gs.gpu_msaa(), gs.gpu_anisotropy())
                    != (display.res_scale, display.anti_aliasing.msaa_samples(), display.anisotropy.level())
                {
                    gs.set_gpu_scale(display.res_scale);
                    gs.set_gpu_msaa(display.anti_aliasing.msaa_samples());
                    gs.set_gpu_anisotropy(display.anisotropy.level());
                    eprintln!(
                        "[gs] {}x, {}, AF {}",
                        gs.gpu_scale(),
                        display.anti_aliasing.label(),
                        display.anisotropy.label()
                    );
                }
                if gs.gpu_custom_textures() != display.custom_textures {
                    gs.set_gpu_custom_textures(display.custom_textures);
                }
                let want_record = display.fps_limit.allows_high_fps();
                if gs.is_gpu_recording() != want_record {
                    gs.set_gpu_record_replay(want_record);
                }
            }
        }
        // Only swap in-game button sprites after `GameArt` has captured the pristine PS2 sheet.
        if let (Some(slot), Some(active)) = (&art_slot, &active_input)
            && slot.get().is_some()
        {
            let device = active.effective(controls.button_prompts.runtime_mode());
            prompt_swapper.sync(mem, device, &prompt_bindings);
        }
        if let Some(hook) = &mut hook {
            hook(gs);
        }
    }
}

fn run(
    code: gamecode::GameCode,
    frontend: Option<Frontend>,
    inputs: Vec<Arc<Input>>,
    steering: Vec<Arc<Steering>>,
    rumble: Arc<Rumble>,
    config: Arc<SharedConfig>,
) -> Result<()> {
    let game_dir = paths::game_dir();
    let elf_path = game_dir.join("SLUS_200.15");
    let file = std::fs::read(&elf_path).with_context(|| format!("reading {}", elf_path.display()))?;
    let elf = formats::elf::Elf::parse(&file)?;

    let cnf_path = game_dir.join("SYSTEM.CNF");
    let cnf = std::fs::read_to_string(&cnf_path).with_context(|| format!("reading {}", cnf_path.display()))?;
    let boot_path =
        formats::system_cnf::boot_path(&cnf).with_context(|| format!("no BOOT2 in {}", cnf_path.display()))?;

    eprintln!("eternal-ring: {} translated functions, entry 0x{:08X}", code.funcs.len(), elf.entry);
    let mut rt = Runtime::new(code.funcs, &code.hooks, boot_path)?;
    rt.set_aspect_source(config.aspect_source());
    rt.set_fov_source(config.fov_source());
    rt.set_hud_aspect_source(config.hud_aspect_source());
    if let Some(Frontend { pause_menu, in_gameplay, interp, saves, .. }) = &frontend {
        rt.set_pause_menu(pause_menu.clone());
        rt.player.set_in_gameplay(in_gameplay.clone());
        rt.interp = interp.clone();
        rt.sif.mc.set_gate(saves.clone());
    }
    if !code.vu1.is_empty() && std::env::var_os("ER_VU1_INTERPRET").is_none() {
        rt.vu1.set_programs(code.vu1);
    }
    if let Some(gpu) = frontend.as_ref().map(|f| &f.gpu)
        && std::env::var_os("ER_SW_GS").is_none()
    {
        let display = config.snapshot().display;
        rt.gs.attach_gpu(gpu.device.clone(), gpu.queue.clone(), display.res_scale);
        rt.gs.set_gpu_msaa(display.anti_aliasing.msaa_samples());
        rt.gs.set_gpu_anisotropy(display.anisotropy.level());
        rt.gs.set_gpu_record_replay(display.fps_limit.allows_high_fps());
        rt.gs.set_gpu_texture_packs(runtime::gs::texpack::TexturePackConfig {
            replace_dir: paths::texture_dir(),
            replace: display.custom_textures,
            dump_dir: paths::texture_dump_dir(),
        });
        eprintln!(
            "[gs] hardware renderer (wgpu, {}x, {}, AF {})",
            display.res_scale,
            display.anti_aliasing.label(),
            display.anisotropy.label()
        );
    }
    rt.load_elf(&elf)?;
    rt.sif.insert_disc(runtime::disc::Disc::open(&game_dir)?);
    let save_dir = paths::save_dir();
    rt.sif.mc.insert(runtime::sif::mc::Card::open(&save_dir.join("mc0"))?);
    for input in &inputs {
        rt.sif.pad.connect(input.clone());
    }
    for s in steering {
        rt.player.connect(s);
    }
    rt.sif.pad.set_rumble(rumble);
    let _audio = if let Some(Frontend { level, frames, on_vblank, art, art_slot, active_input, .. }) = frontend {
        let buffer = Arc::new(AudioBuffer::default());
        let output = audio::open(buffer.clone(), level);
        rt.sif.set_audio_buffer(buffer.clone());
        rt.on_fmv(fmv::player(game_dir, frames, Some(buffer), inputs));
        rt.on_vblank(live_display(config, Some(on_vblank), Some(art), Some(art_slot), Some(active_input)));
        Some(output)
    } else {
        rt.on_vblank(live_display(config, None, None, None, None));
        None
    };
    rt.run(elf.entry)
}
