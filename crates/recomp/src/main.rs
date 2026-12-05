//! recomp: translate the game's R5900 code into C.
//!
//! Usage: recomp <config.toml> <game executable> <output dir>

use anyhow::{Context, Result, bail, ensure};
use recomp::{analysis, codegen, config, vu1};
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

    let analysis = analysis::analyze(&code, elf.entry, &config.recomp)?;
    report(&analysis);

    let options = codegen::Options {
        functions_per_file: config.recomp.functions_per_file,
        hooks: config
            .hook
            .iter()
            .map(|h| (h.address, codegen::Hook { name: h.runtime.clone(), before: h.before }))
            .collect(),
    };
    let stats = codegen::emit(&code, &analysis, &options, &PathBuf::from(out_dir))?;
    eprintln!(
        "recomp: {} instructions translated, {} left as rt_unimplemented ({:.1}% done)",
        stats.translated,
        stats.unimplemented,
        stats.percent_translated()
    );

    let vudata = elf.section(".vudata").context("no .vudata section")?;
    let vudata = file
        .get(vudata.offset as usize..(vudata.offset + vudata.size) as usize)
        .context(".vudata is outside the file")?;
    let overlays: Vec<(usize, usize)> =
        elf.vu_overlays(&file)?.iter().map(|o| (o.vu_addr as usize / 8, o.code.len() / 8)).collect();
    let programs = vu1::find(&overlays, vudata)?;
    let out = PathBuf::from(out_dir).join("vu1.rs");
    std::fs::write(&out, vu1::emit(&programs)).with_context(|| format!("writing {}", out.display()))?;
    eprintln!(
        "recomp: {} VU1 programs compiled ({} instructions)",
        programs.len(),
        programs.iter().map(|p| p.code.len()).sum::<usize>()
    );
    Ok(())
}

fn report(analysis: &analysis::Analysis) {
    let r = &analysis.report;
    eprintln!(
        "recomp: {} functions found ({} called, {} from the config, {} tail called, {} after a return)",
        analysis.functions.len(),
        r.from_calls,
        r.from_config,
        r.from_tail_calls,
        r.after_returns
    );
    eprintln!(
        "recomp: {} jump tables resolved, {} jumps through a register unresolved",
        analysis.jump_tables.len(),
        r.unresolved_jumps.len()
    );
    eprintln!("recomp: {} functions run into the next one", r.functions_falling_through);
    let list = |pairs: &[(u32, u32)]| {
        pairs.iter().map(|(from, to)| format!("0x{from:08X} -> 0x{to:08X}")).collect::<Vec<_>>().join(", ")
    };
    if !r.branches_out.is_empty() {
        eprintln!("recomp: warning: conditional branches to another function: {}", list(&r.branches_out));
    }
    if !r.unresolved_jumps.is_empty() {
        let list: Vec<String> = r.unresolved_jumps.iter().map(|a| format!("0x{a:08X}")).collect();
        eprintln!("recomp: unresolved jumps through a register: {}", list.join(", "));
    }
    if !r.outside_code.is_empty() {
        eprintln!("recomp: warning: jumps outside the code: {}", list(&r.outside_code));
    }
}
