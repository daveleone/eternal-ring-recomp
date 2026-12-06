//! The translated game code: linked in from generated/ (a development
//! build), or loaded from a gamecode library at run time (a `dist` build, or
//! any build with `ER_GAMECODE` set).

use crate::paths;
use anyhow::{Context, Result, bail, ensure};
use runtime::ffi::{GameCodeInfo, GameCodeInit, PS2RT_API_VERSION, RT_API};
use runtime::vu::Program;
use runtime::{FuncEntry, HookEntry};
use serde::Deserialize;
use std::ffi::CStr;
use std::path::PathBuf;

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

pub struct GameCode {
    pub funcs: &'static [FuncEntry],
    /// `(address, runtime name)`.
    pub hooks: Vec<(u32, &'static str)>,
    /// Compiled VU1 programs; from a library they have no `run`.
    pub vu1: &'static [Program],
    /// Where it was loaded from; None when linked in.
    pub library: Option<PathBuf>,
}

/// The linked-in code unless `ER_GAMECODE` names a library, else the library.
pub fn load() -> Result<GameCode> {
    #[cfg(has_game_code)]
    if std::env::var_os("ER_GAMECODE").is_none() {
        return Ok(linked());
    }
    load_library(library_path())
}

/// `ER_GAMECODE`, else the library next to the executable.
fn library_path() -> PathBuf {
    if let Some(path) = std::env::var_os("ER_GAMECODE") {
        return path.into();
    }
    paths::exe_dir().unwrap_or_default().join(paths::GAMECODE_LIB)
}

#[cfg(has_game_code)]
fn linked() -> GameCode {
    // SAFETY: generated/table.c defines these symbols; each table is as long
    // as its count says and never modified.
    let (funcs, hooks) = unsafe {
        (
            std::slice::from_raw_parts((&raw const recomp_funcs).cast::<FuncEntry>(), recomp_func_count),
            std::slice::from_raw_parts((&raw const recomp_hooks).cast::<HookEntry>(), recomp_hook_count),
        )
    };
    #[cfg(has_vu1_code)]
    let vu1 = vu1::PROGRAMS;
    #[cfg(not(has_vu1_code))]
    let vu1: &[Program] = &[];
    // SAFETY: each name is a string literal in generated/table.c.
    let hooks = unsafe { hook_names(hooks) }.expect("hook names in generated/table.c are ASCII");
    GameCode { funcs, hooks, vu1, library: None }
}

/// # Safety
/// Each name must be a valid NUL-terminated string that lives for the program.
unsafe fn hook_names(table: &'static [HookEntry]) -> Result<Vec<(u32, &'static str)>> {
    table
        .iter()
        .map(|h| {
            let name = unsafe { CStr::from_ptr(h.name) }.to_str();
            Ok((h.addr, name.with_context(|| format!("hook at 0x{:08X} has a name that is not UTF-8", h.addr))?))
        })
        .collect()
}

/// The SHA-256 of the executable the config is for.
fn expected_sha256() -> Result<String> {
    #[derive(Deserialize)]
    struct Config {
        game: Game,
    }
    #[derive(Deserialize)]
    struct Game {
        elf_sha256: String,
    }
    let config: Config =
        toml::from_str(include_str!("../../../config/slus_200.15.toml")).context("parsing config/slus_200.15.toml")?;
    Ok(config.game.elf_sha256.to_ascii_lowercase())
}

fn load_library(path: PathBuf) -> Result<GameCode> {
    if !path.is_file() {
        bail!(
            "no game code: {} is missing.\n\
             Run the setup tool on your copy of the game to build it.",
            path.display()
        );
    }
    // SAFETY: a gamecode library runs no initialisers beyond the C runtime's.
    let lib = unsafe { libloading::Library::new(&path) }.with_context(|| format!("loading {}", path.display()))?;
    // The library's code and tables are used for the rest of the program.
    let lib: &'static libloading::Library = Box::leak(Box::new(lib));
    // SAFETY: `gamecode_init` has this signature in include/ps2recomp.h.
    let init = unsafe { lib.get::<GameCodeInit>(b"gamecode_init\0") }
        .with_context(|| format!("{} is not a gamecode library (no gamecode_init)", path.display()))?;
    // SAFETY: RT_API is 'static and has the layout the header declares.
    let info = unsafe { init(&RT_API) };
    ensure!(
        !info.is_null(),
        "{} was built for another runtime version (this one is {PS2RT_API_VERSION}); run the setup tool again",
        path.display()
    );
    // SAFETY: non-null, points at the library's static GameCodeInfo.
    let info: &'static GameCodeInfo = unsafe { &*info };
    ensure!(
        info.version == PS2RT_API_VERSION && info.size as usize == size_of::<GameCodeInfo>(),
        "{} reports version {} ({} bytes); this runtime expects {PS2RT_API_VERSION} ({} bytes)",
        path.display(),
        info.version,
        info.size,
        size_of::<GameCodeInfo>()
    );
    ensure!(!info.elf_sha256.is_null() && !info.funcs.is_null() && info.func_count > 0, "{}: empty", path.display());
    // SAFETY: the library's tables are static and as long as their counts say.
    let sha = unsafe { CStr::from_ptr(info.elf_sha256) }.to_string_lossy();
    let expected = expected_sha256()?;
    ensure!(
        sha == expected,
        "{} was translated from another executable (sha256 {sha}, expected {expected})",
        path.display()
    );
    let funcs = unsafe { std::slice::from_raw_parts(info.funcs, info.func_count) };
    let hooks: &'static [HookEntry] =
        if info.hook_count == 0 { &[] } else { unsafe { std::slice::from_raw_parts(info.hooks, info.hook_count) } };
    let hooks = unsafe { hook_names(hooks) }?;
    let descs = if info.vu1_count == 0 || info.vu1.is_null() {
        &[][..]
    } else {
        unsafe { std::slice::from_raw_parts(info.vu1, info.vu1_count) }
    };
    let vu1: Vec<Program> = descs
        .iter()
        .map(|d| Program {
            addr: d.addr as usize,
            code: unsafe { std::slice::from_raw_parts(d.code, d.len as usize) },
            starts: if d.start_count == 0 {
                &[]
            } else {
                unsafe { std::slice::from_raw_parts(d.starts, d.start_count as usize) }
            },
            run: None,
        })
        .collect();
    Ok(GameCode { funcs, hooks, vu1: Vec::leak(vu1), library: Some(path) })
}
