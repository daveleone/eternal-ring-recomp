mod audio;
mod config;
mod controls;
mod fmv;
mod fps;
mod fxaa;
mod game_art;
mod gamepad;
mod menu;
mod menu_font;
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
use runtime::{FuncEntry, HookEntry, Runtime, VblankHook};
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};
use window::FrameSender;

#[cfg(has_vu1_code)]
#[allow(clippy::all)]
mod vu1 {
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../generated/vu1.rs"));
}

#[cfg(has_game_code)]
unsafe extern "C" {
    static recomp_funcs: [FuncEntry; 0];
    static recomp_func_count: usize;
    static recomp_hooks: [HookEntry; 0];
    static recomp_hook_count: usize;
}

fn translated_functions() -> &'static [FuncEntry] {
    #[cfg(has_game_code)]
    {
        // SAFETY: generated/table.c defines both symbols; the table is
        // `recomp_func_count` entries long and never modified.
        unsafe { std::slice::from_raw_parts((&raw const recomp_funcs).cast::<FuncEntry>(), recomp_func_count) }
    }
    #[cfg(not(has_game_code))]
    {
        &[]
    }
}

/// The generated hook table as `(address, runtime name)`.
fn hooks() -> Result<Vec<(u32, &'static str)>> {
    #[cfg(has_game_code)]
    let table: &[HookEntry] = {
        // SAFETY: generated/table.c defines both symbols; the table is
        // `recomp_hook_count` entries long and never modified.
        unsafe { std::slice::from_raw_parts((&raw const recomp_hooks).cast::<HookEntry>(), recomp_hook_count) }
    };
    #[cfg(not(has_game_code))]
    let table: &[HookEntry] = &[];
    table
        .iter()
        .map(|h| {
            // SAFETY: each name is a string literal in generated/table.c.
            let name = unsafe { CStr::from_ptr(h.name) }.to_str();
            Ok((h.addr, name.with_context(|| format!("hook at 0x{:08X} has a name that is not UTF-8", h.addr))?))
        })
        .collect()
}

fn main() -> Result<()> {
    if translated_functions().is_empty() {
        bail!(
            "this build contains no game code.\n\
             Run `cargo xtask extract <your iso>` and `cargo xtask recomp` first, then rebuild."
        );
    }
    let config = SharedConfig::load(config::default_path());
    let active_input = Arc::new(ActiveInput::default());
    let gamepads = gamepad::spawn(config.clone(), active_input.clone());
    let (gamepad, sticks, rumble) = (gamepads.input.clone(), gamepads.steering.clone(), gamepads.rumble.motors());
    if std::env::args().skip(1).any(|a| a == "--headless") {
        return run(None, vec![gamepad], vec![sticks], rumble, config);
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
    let steering_sources = vec![mouse.clone(), sticks.clone()];
    let outcome = window::run(
        controls,
        config.clone(),
        gamepads.clone(),
        pause_menu,
        art,
        level,
        interp,
        steering_sources,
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
            };
            run(Some(frontend), vec![keyboard, gamepad], vec![mouse, sticks], rumble, config)
        },
    );
    gamepads.rumble.stop();
    outcome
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
    frontend: Option<Frontend>,
    inputs: Vec<Arc<Input>>,
    steering: Vec<Arc<Steering>>,
    rumble: Arc<Rumble>,
    config: Arc<SharedConfig>,
) -> Result<()> {
    let (on_vblank, frames, gpu, pause_menu, art, art_slot, active_input, in_gameplay, level, interp) = match frontend {
        Some(f) => (
            Some(f.on_vblank),
            Some(f.frames),
            Some(f.gpu),
            Some(f.pause_menu),
            Some(f.art),
            Some(f.art_slot),
            Some(f.active_input),
            Some(f.in_gameplay),
            Some(f.level),
            Some(f.interp),
        ),
        None => (None, None, None, None, None, None, None, None, None, None),
    };
    let game_dir = std::env::var_os("ER_GAME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../game"));
    let elf_path = game_dir.join("SLUS_200.15");
    let file = std::fs::read(&elf_path).with_context(|| format!("reading {}", elf_path.display()))?;
    let elf = formats::elf::Elf::parse(&file)?;

    let cnf_path = game_dir.join("SYSTEM.CNF");
    let cnf = std::fs::read_to_string(&cnf_path).with_context(|| format!("reading {}", cnf_path.display()))?;
    let boot_path =
        formats::system_cnf::boot_path(&cnf).with_context(|| format!("no BOOT2 in {}", cnf_path.display()))?;

    let funcs = translated_functions();
    eprintln!("eternal-ring: {} translated functions, entry 0x{:08X}", funcs.len(), elf.entry);
    let mut rt = Runtime::new(funcs, &hooks()?, boot_path)?;
    rt.set_aspect_source(config.aspect_source());
    rt.set_fov_source(config.fov_source());
    rt.set_hud_aspect_source(config.hud_aspect_source());
    if let Some(pause_menu) = pause_menu {
        rt.set_pause_menu(pause_menu);
    }
    if let Some(in_gameplay) = in_gameplay {
        rt.player.set_in_gameplay(in_gameplay);
    }
    if let Some(interp) = interp {
        rt.interp = interp;
    }
    #[cfg(has_vu1_code)]
    if std::env::var_os("ER_VU1_INTERPRET").is_none() {
        rt.vu1.set_programs(vu1::PROGRAMS);
    }
    if let Some(gpu) = gpu
        && std::env::var_os("ER_SW_GS").is_none()
    {
        let display = config.snapshot().display;
        rt.gs.attach_gpu(gpu.device, gpu.queue, display.res_scale);
        rt.gs.set_gpu_msaa(display.anti_aliasing.msaa_samples());
        rt.gs.set_gpu_anisotropy(display.anisotropy.level());
        rt.gs.set_gpu_record_replay(display.fps_limit.allows_high_fps());
        eprintln!(
            "[gs] hardware renderer (wgpu, {}x, {}, AF {})",
            display.res_scale,
            display.anti_aliasing.label(),
            display.anisotropy.label()
        );
    }
    rt.load_elf(&elf)?;
    rt.sif.insert_disc(runtime::disc::Disc::open(&game_dir)?);
    let save_dir = std::env::var_os("ER_SAVE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../saves"));
    rt.sif.mc.insert(runtime::sif::mc::Card::open(&save_dir.join("mc0"))?);
    for input in &inputs {
        rt.sif.pad.connect(input.clone());
    }
    for s in steering {
        rt.player.connect(s);
    }
    rt.sif.pad.set_rumble(rumble);
    let (audio_buffer, _audio) = if let Some(level) = level {
        let buffer = Arc::new(AudioBuffer::default());
        let output = audio::open(buffer.clone(), level);
        if output.is_some() {
            rt.sif.set_audio_buffer(buffer.clone());
            (Some(buffer), output)
        } else {
            (None, None)
        }
    } else {
        (None, None)
    };
    if let Some(frames) = frames {
        rt.on_fmv(fmv::player(game_dir, frames, audio_buffer, inputs));
    }
    rt.on_vblank(live_display(config, on_vblank, art, art_slot, active_input));
    rt.run(elf.entry)
}
