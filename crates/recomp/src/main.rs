//! recomp: translate the game's R5900 code into C.
//!
//! Usage: recomp <config.toml> <game executable> <output dir>

use anyhow::{Context, Result, bail};
use std::path::Path;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [config_path, elf_path, out_dir] = args.as_slice() else {
        bail!("usage: recomp <config.toml> <game executable> <output dir>");
    };
    let config = std::fs::read_to_string(config_path).with_context(|| format!("reading {config_path}"))?;
    let elf = std::fs::read(elf_path).with_context(|| format!("reading {elf_path}"))?;
    recomp::run_recomp(&config, &elf, Path::new(out_dir)).with_context(|| format!("translating {elf_path}"))?;
    Ok(())
}
