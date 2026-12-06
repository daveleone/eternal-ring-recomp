pub mod analysis;
pub mod codegen;
pub mod config;
pub mod vu1;

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// What [`run_recomp`] wrote.
#[derive(Debug, Clone)]
pub struct RecompStats {
    /// Translated functions, hook stubs included.
    pub func_count: usize,
    /// Every `.c` file written to the output directory, sorted.
    pub c_files: Vec<PathBuf>,
    pub vu1_program_count: usize,
    /// Of `elf_bytes`, lowercase hex; also compiled into `table.c`.
    pub elf_sha256: String,
}

/// Translates the game executable `elf_bytes`, as `config_toml` (the text of
/// a config like `config/slus_200.15.toml`) describes it, into `out_dir`:
/// `funcs.h`, `funcs_NNN.c` and `table.c` (whose `PS2RECOMP_DYNAMIC` part
/// makes it a gamecode library), and `vu1.rs` for static builds.
pub fn run_recomp(config_toml: &str, elf_bytes: &[u8], out_dir: &Path) -> Result<RecompStats> {
    let config: config::Config = toml::from_str(config_toml).context("parsing the recomp config")?;
    let elf = formats::elf::Elf::parse(elf_bytes)?;
    ensure!(
        elf.entry == config.game.entry,
        "the executable has entry point 0x{:08X}, but the config for {} expects 0x{:08X}",
        elf.entry,
        config.game.name,
        config.game.entry
    );
    eprintln!("recomp: {}", config.game.name);
    let elf_sha256 = format!("{:x}", Sha256::digest(elf_bytes));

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
    let stats = codegen::emit(&code, &analysis, &options, out_dir)?;
    eprintln!(
        "recomp: {} instructions translated, {} left as rt_unimplemented ({:.1}% done)",
        stats.translated,
        stats.unimplemented,
        stats.percent_translated()
    );

    let vudata = elf.section(".vudata").context("no .vudata section")?;
    let vudata = elf_bytes
        .get(vudata.offset as usize..(vudata.offset + vudata.size) as usize)
        .context(".vudata is outside the file")?;
    let overlays: Vec<(usize, usize)> =
        elf.vu_overlays(elf_bytes)?.iter().map(|o| (o.vu_addr as usize / 8, o.code.len() / 8)).collect();
    let programs = vu1::find(&overlays, vudata)?;
    let out = out_dir.join("vu1.rs");
    std::fs::write(&out, vu1::emit(&programs)).with_context(|| format!("writing {}", out.display()))?;
    codegen::append_dynamic_table(out_dir, &vu1::emit_c(&programs), &elf_sha256)?;
    eprintln!(
        "recomp: {} VU1 programs compiled ({} instructions)",
        programs.len(),
        programs.iter().map(|p| p.code.len()).sum::<usize>()
    );

    let mut c_files: Vec<PathBuf> = std::fs::read_dir(out_dir)
        .with_context(|| format!("reading {}", out_dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "c"))
        .collect();
    c_files.sort();
    Ok(RecompStats { func_count: analysis.functions.len(), c_files, vu1_program_count: programs.len(), elf_sha256 })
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
