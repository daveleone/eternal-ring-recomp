mod audio;
mod controls;
mod fmv;
mod gamepad;
mod window;

use anyhow::{Context, Result, bail};
use runtime::audio::buffer::AudioBuffer;
use runtime::player::Steering;
use runtime::sif::pad::Input;
use runtime::{FuncEntry, HookEntry, Runtime, VblankHook};
use std::ffi::CStr;
use std::path::PathBuf;
use std::sync::Arc;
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

fn parse_aspect(raw: &str) -> Option<f32> {
    let s = raw.trim();
    let ratio = if let Some((w, h)) = s.split_once(':') {
        let w: f32 = w.trim().parse().ok()?;
        let h: f32 = h.trim().parse().ok()?;
        if h <= 0.0 {
            return None;
        }
        w / h
    } else {
        s.parse::<f32>().ok()?
    };
    (ratio.is_finite() && ratio > 0.0).then(|| ratio.clamp(0.5, 4.0))
}

fn configured_aspect() -> f32 {
    if let Ok(raw) = std::env::var("ER_ASPECT")
        && let Some(ratio) = parse_aspect(&raw)
    {
        return ratio;
    }
    if let Ok(ws) = std::env::var("ER_WIDESCREEN")
        && matches!(ws.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no")
    {
        return 4.0 / 3.0;
    }
    16.0 / 9.0
}

fn main() -> Result<()> {
    if translated_functions().is_empty() {
        bail!(
            "this build contains no game code.\n\
             Run `cargo xtask extract <your iso>` and `cargo xtask recomp` first, then rebuild."
        );
    }
    let aspect = configured_aspect();
    let settings = controls::Settings::from_env();
    let (gamepad, sticks) = gamepad::spawn(settings.clone());
    if std::env::args().skip(1).any(|a| a == "--headless") {
        return run(None, None, None, vec![gamepad], vec![sticks], false, aspect);
    }
    let (keyboard, mouse) = (Arc::new(Input::default()), Arc::new(Steering::default()));
    let controls = controls::Keyboard::new(settings, keyboard.clone(), mouse.clone());
    window::run(controls, aspect, move |hook, frames, gpu| {
        run(Some(hook), Some(frames), Some(gpu), vec![keyboard, gamepad], vec![mouse, sticks], true, aspect)
    })
}

fn run(
    on_vblank: Option<VblankHook>,
    frames: Option<FrameSender>,
    gpu: Option<window::GpuContext>,
    inputs: Vec<Arc<Input>>,
    steering: Vec<Arc<Steering>>,
    with_audio: bool,
    aspect: f32,
) -> Result<()> {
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
    rt.set_aspect_ratio(aspect);
    #[cfg(has_vu1_code)]
    if std::env::var_os("ER_VU1_INTERPRET").is_none() {
        rt.vu1.set_programs(vu1::PROGRAMS);
    }
    if let Some(gpu) = gpu
        && std::env::var_os("ER_SW_GS").is_none()
    {
        let scale = std::env::var("ER_RES_SCALE").ok().and_then(|s| s.parse().ok()).unwrap_or(2u32).clamp(1, 4);
        rt.gs.attach_gpu(gpu.device, gpu.queue, scale);
        eprintln!("[gs] hardware renderer (wgpu, {scale}x)");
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
    let (audio_buffer, _audio) = if with_audio {
        let buffer = Arc::new(AudioBuffer::default());
        let output = audio::open(buffer.clone());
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
    if let Some(hook) = on_vblank {
        rt.on_vblank(hook);
    }
    rt.run(elf.entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aspect_parsing_handles_ratios_decimals_and_invalid_values() {
        assert!((parse_aspect("16:9").unwrap() - 16.0 / 9.0).abs() < 1e-6);
        assert!((parse_aspect("4:3").unwrap() - 4.0 / 3.0).abs() < 1e-6);
        assert!((parse_aspect(" 21 : 9 ").unwrap() - 21.0 / 9.0).abs() < 1e-6);
        assert!((parse_aspect("1.6").unwrap() - 1.6).abs() < 1e-6);
        assert_eq!(parse_aspect("100:1"), Some(4.0));
        assert_eq!(parse_aspect("1:10"), Some(0.5));
        assert_eq!(parse_aspect("16:0"), None);
        assert_eq!(parse_aspect("0"), None);
        assert_eq!(parse_aspect("-4:3"), None);
        assert_eq!(parse_aspect("wide"), None);
    }
}
