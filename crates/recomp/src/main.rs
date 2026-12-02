//! recomp: translate the game's R5900 code into C.
//!
//! Usage: recomp <config.toml> <game executable> <output dir>

use anyhow::{Context, Result, bail, ensure};
use recomp::{analysis, codegen, config};
use std::path::PathBuf;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [config_path, elf_path, out_dir] = args.as_slice() else {
        bail!("usage: recomp <config.toml> <game executable> <output dir>");
    };
    let config = config::Config::load(&PathBuf::from(config_path))?;
    let file = std::fs::read(elf_path).with_context(|| format!("reading {elf_path}"))?;
    let elf = formats::elf::Elf::parse(&file)?;
    ensure!(
        elf.entry == config.game.entry,
        "{elf_path} has entry point 0x{:08X}, but the config for {} expects 0x{:08X}",
        elf.entry,
        config.game.name,
        config.game.entry
    );
    eprintln!("recomp: {}", config.game.name);

    let text = elf.segments.iter().find(|s| s.executable).context("executable has no code segment")?;
    let code = analysis::Code::new(text.vaddr, &text.data, config.recomp.text_start, config.recomp.text_end)?;

    let functions = analysis::find_functions(&code, elf.entry, &config);
    eprintln!("recomp: {} functions found", functions.len());

    let options = codegen::Options {
        functions_per_file: config.recomp.functions_per_file,
        hooks: config.hook.iter().map(|h| (h.address, h.runtime.clone())).collect(),
    };
    let stats = codegen::emit(&code, &functions, &options, &PathBuf::from(out_dir))?;
    eprintln!(
        "recomp: {} instructions translated, {} left as rt_unimplemented ({:.1}% done)",
        stats.translated,
        stats.unimplemented,
        stats.percent_translated()
    );
    Ok(())
}
