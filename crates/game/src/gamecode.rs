//! The translated game code: linked in from generated/ (a development
//! build), or loaded from a gamecode library at run time (a `dist` build, or
//! any build with `ER_GAMECODE` set).

use crate::paths;
use anyhow::{Context, Result, bail, ensure};
use runtime::ffi::{GameCodeInfo, GameCodeInit, PS2RT_API_VERSION, RT_API};
use runtime::vu::{CODE_SIZE, Exit, Pair, Program, RunFn, Vu1};
use runtime::{FuncEntry, HookEntry};
use runtime::{gif::Gif, gs::Gs};
use serde::Deserialize;
use std::ffi::CStr;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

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
    /// Older libraries supply VU1 code without native entry points.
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
            ensure!(!h.name.is_null(), "null hook name at {:#x}", h.addr);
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
    let funcs = unsafe { table(info.funcs, info.func_count, "functions") }?;
    let hooks = unsafe { hook_names(table(info.hooks, info.hook_count, "hooks")?) }?;
    ensure!(info.vu1_count < 255, "too many VU1 programs");
    let descs = unsafe { table(info.vu1, info.vu1_count, "VU1 programs") }?;
    let mut vu1 = Vec::new();
    for d in descs {
        let addr = d.addr as usize;
        ensure!(addr < CODE_SIZE && d.len as usize <= CODE_SIZE - addr, "invalid VU1 code range");
        let code = unsafe { table(d.code, d.len as usize, "VU1 code") }?;
        let starts = unsafe { table(d.starts, d.start_count as usize, "VU1 starts") }?;
        ensure!(starts.iter().all(|&pc| (addr..addr + code.len()).contains(&usize::from(pc))), "invalid VU1 entry");
        vu1.push(Program { addr, code, starts, run: None });
    }
    // SAFETY: this optional export's signature is defined in recomp::vu1.
    if let Ok(dispatch) = unsafe { lib.get::<Dispatch>(b"gamecode_vu1_v1\0") } {
        for (index, program) in vu1.iter_mut().enumerate() {
            let pairs =
                program.code.iter().enumerate().map(|(i, &word)| Pair::decode(word, program.addr + i)).collect();
            let native = Native { dispatch: *dispatch, index: index as u32, pairs };
            let mut value = native;
            for (slot, runner) in NATIVE.iter().zip(RUNNERS.iter()) {
                match slot.set(value) {
                    Ok(()) => {
                        program.run = Some(*runner);
                        break;
                    }
                    Err(unused) => value = unused,
                }
            }
            ensure!(program.run.is_some(), "VU1 runner slots exhausted");
        }
    }
    Ok(GameCode { funcs, hooks, vu1: Vec::leak(vu1), library: Some(path) })
}

/// # Safety
/// Non-null tables must point to immutable library storage for the process lifetime.
unsafe fn table<T>(ptr: *const T, len: usize, name: &str) -> Result<&'static [T]> {
    if len == 0 {
        return Ok(&[]);
    }
    ensure!(!ptr.is_null() && ptr.is_aligned() && len <= isize::MAX as usize / size_of::<T>(), "invalid {name} table");
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

type Step = unsafe extern "C" fn(*mut c_void, u32) -> u32;
type Dispatch = unsafe extern "C" fn(u32, u32, *mut u32, *mut c_void, Step) -> u32;
struct Native {
    dispatch: Dispatch,
    index: u32,
    pairs: Box<[Pair]>,
}
static NATIVE: [OnceLock<Native>; 254] = [const { OnceLock::new() }; 254];
static RUNNERS: [RunFn; 254] = include!(concat!(env!("OUT_DIR"), "/vu_runners.rs"));

struct State<'a> {
    vu: &'a mut Vu1,
    gif: &'a mut Gif,
    gs: &'a mut Gs,
    pairs: &'a [Pair],
}

unsafe extern "C" fn step(state: *mut c_void, offset: u32) -> u32 {
    // SAFETY: dispatch borrows this state synchronously, one pair at a time.
    let state = unsafe { &mut *state.cast::<State<'_>>() };
    state.vu.exec(state.pairs[offset as usize], state.gif, state.gs).map_or(u32::MAX, |pc| pc as u32)
}

fn run_native<const SLOT: usize>(vu: &mut Vu1, pc: usize, left: &mut u32, gif: &mut Gif, gs: &mut Gs) -> Exit {
    let native = NATIVE[SLOT].get().unwrap();
    let mut state = State { vu, gif, gs, pairs: &native.pairs };
    // SAFETY: the library stays loaded and only uses state through step.
    let result = unsafe { (native.dispatch)(native.index, pc as u32, left, (&raw mut state).cast(), step) };
    if result & 0x8000_0000 != 0 {
        Exit::End((result & 0x7fff_ffff) as usize)
    } else {
        Exit::Interpret(result as usize)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(has_vu1_code)]
    #[test]
    fn native_gpu_setup_stops_at_batch_and_matches_interpreter() {
        let mut gif = Gif::default();
        let mut gs = Gs::default();
        let mut seed = 42u32;
        for (start, end) in [(0, 0x22), (0x200, 0x228), (0x400, 0x444)] {
            let program = vu1::PROGRAMS.iter().find(|p| p.addr == start).unwrap();
            let mut reference = Vu1::default();
            let mut native = Vu1::default();
            for _ in 0..16 {
                let mut state = reference.state();
                for word in state.data.iter_mut().flatten() {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    *word = seed;
                }
                reference.set_state(&state);
                native.set_state(&state);
                for pc in start..end {
                    reference.exec(Pair::decode(program.code[pc - start], pc), &mut gif, &mut gs);
                }
                let mut left = (end - start) as u32;
                let exit = program.run.unwrap()(&mut native, start, &mut left, &mut gif, &mut gs);
                assert!(matches!(exit, Exit::Interpret(at) if at == end));
                assert_eq!(left, 0);
                assert_eq!(native.state(), reference.state());
            }
        }
    }

    #[test]
    fn rejects_invalid_tables_and_accepts_empty_ones() {
        unsafe {
            assert!(table::<u32>(std::ptr::null(), 0, "test").unwrap().is_empty());
            assert!(table::<u32>(std::ptr::null(), 1, "test").is_err());
            assert!(table::<u32>(&1, usize::MAX, "test").is_err());
        }
    }

    #[test]
    fn rejects_null_hook_name() {
        let hooks = Box::leak(Box::new([HookEntry { addr: 1, name: std::ptr::null() }]));
        assert!(unsafe { hook_names(hooks) }.is_err());
    }
}
