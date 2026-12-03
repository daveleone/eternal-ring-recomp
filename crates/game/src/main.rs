use anyhow::{Context, Result, bail};
use runtime::{FuncEntry, Runtime};
use std::path::PathBuf;

#[cfg(has_game_code)]
unsafe extern "C" {
    static recomp_funcs: [FuncEntry; 0];
    static recomp_func_count: usize;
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

fn main() -> Result<()> {
    let funcs = translated_functions();
    if funcs.is_empty() {
        bail!(
            "this build contains no game code.\n\
             Run `cargo xtask extract <your iso>` and `cargo xtask recomp` first, then rebuild."
        );
    }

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

    eprintln!("eternal-ring: {} translated functions, entry 0x{:08X}", funcs.len(), elf.entry);
    let mut rt = Runtime::new(funcs, boot_path);
    rt.load_elf(&elf)?;
    rt.run(elf.entry)
}
