//! Headless end-to-end installation pipeline:
//! Verify ISO -> Extract -> Recompile -> Get Compiler -> Compile -> Link -> Install Runtime -> Smoke Test.

use crate::toolchain::{self, Compiler};
use anyhow::{Context, Result, bail, ensure};
use formats::iso::Iso;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;

pub const CONFIG_TOML: &str = include_str!("../../../config/slus_200.15.toml");
const HEADER_PS2CTX: &str = include_str!("../../../include/ps2ctx.h");
const HEADER_PS2RECOMP: &str = include_str!("../../../include/ps2recomp.h");

#[cfg(has_embedded_game_exe)]
const EMBEDDED_GAME_EXE: &[u8] = include_bytes!(env!("ER_EMBEDDED_GAME_EXE"));

#[derive(Deserialize)]
struct SetupConfig {
    game: GameMeta,
    extract: ExtractMeta,
}

#[derive(Deserialize)]
struct GameMeta {
    name: String,
    serial: String,
    elf_sha256: String,
}

#[derive(Deserialize)]
struct ExtractMeta {
    files: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallManifest {
    pub setup_version: String,
    pub game_serial: String,
    pub elf_sha256: String,
    pub compiler: String,
}

#[derive(Debug, Clone)]
pub struct VerifiedIso {
    pub path: PathBuf,
    pub game_name: String,
    pub serial: String,
    pub elf_sha256: String,
    pub total_extract_bytes: u64,
    pub file_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Step {
    Verify,
    Extract,
    Recompile,
    GetCompiler,
    Compile,
    Link,
    InstallRuntime,
    SmokeTest,
}

impl Step {
    pub const ALL: &'static [Step] = &[
        Step::Verify,
        Step::Extract,
        Step::Recompile,
        Step::GetCompiler,
        Step::Compile,
        Step::Link,
        Step::InstallRuntime,
        Step::SmokeTest,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Step::Verify => "Verify disc image",
            Step::Extract => "Extract game files",
            Step::Recompile => "Recompile PS2 code to C",
            Step::GetCompiler => "Prepare C compiler",
            Step::Compile => "Compile generated C",
            Step::Link => "Link gamecode library",
            Step::InstallRuntime => "Install runtime executable",
            Step::SmokeTest => "Verify installation",
        }
    }
}

#[derive(Debug, Clone)]
pub enum ProgressEvent {
    StepStarted(Step),
    StepProgress {
        step: Step,
        fraction: f32,
        detail: String,
    },
    StepDone(Step),
    Log(String),
    Finished {
        game_exe: PathBuf,
        out_dir: PathBuf,
    },
    Failed {
        step: Step,
        message: String,
        compiler_error: bool,
    },
    Cancelled,
}

#[derive(Debug, Clone)]
pub struct InstallOptions {
    pub iso_path: PathBuf,
    pub out_dir: PathBuf,
    pub keep_build_files: bool,
    pub custom_compiler: Option<PathBuf>,
}

pub fn game_exe_name() -> &'static str {
    if cfg!(windows) { "eternal-ring.exe" } else { "eternal-ring" }
}

pub fn gamecode_lib_name() -> &'static str {
    if cfg!(windows) { "gamecode.dll" } else { "libgamecode.so" }
}

pub fn default_install_dir() -> PathBuf {
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            return PathBuf::from(profile).join("Documents").join("Eternal Ring");
        }
    }
    #[cfg(not(windows))]
    {
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home).join("Games").join("Eternal Ring");
        }
    }
    PathBuf::from("Eternal Ring")
}

pub fn read_manifest(out_dir: &Path) -> Option<InstallManifest> {
    let text = fs::read_to_string(out_dir.join("install.toml")).ok()?;
    toml::from_str(&text).ok()
}

pub fn is_program_files_path(path: &Path) -> bool {
    #[cfg(windows)]
    {
        let lower = path.to_string_lossy().to_ascii_lowercase();
        lower.contains("\\program files\\")
            || lower.contains("\\program files (x86)\\")
            || lower.ends_with("\\program files")
            || lower.ends_with("\\program files (x86)")
    }
    #[cfg(not(windows))]
    {
        let _ = path;
        false
    }
}

fn load_setup_config() -> Result<SetupConfig> {
    toml::from_str(CONFIG_TOML).context("parsing embedded slus_200.15.toml")
}

/// Verify that `path` is a valid Eternal Ring (USA, SLUS_200.15) disc image.
pub fn verify_iso(path: &Path) -> Result<VerifiedIso> {
    let cfg = load_setup_config()?;
    let mut iso = Iso::open(path)?;

    let elf_entry = match iso.find(&cfg.game.serial) {
        Ok(e) => e,
        Err(_) => {
            if let Ok(cnf_entry) = iso.find("SYSTEM.CNF") {
                if let Ok(cnf_bytes) = iso.read(&cnf_entry) {
                    let cnf_text = String::from_utf8_lossy(&cnf_bytes);
                    if let Some(boot) = formats::system_cnf::boot_path(&cnf_text) {
                        let serial = boot
                            .trim_start_matches("cdrom0:\\")
                            .trim_start_matches("cdrom0:/")
                            .split(';')
                            .next()
                            .unwrap_or(boot);
                        bail!(
                            "This disc is {serial}; only {} ({}) is supported.",
                            cfg.game.name,
                            cfg.game.serial
                        );
                    }
                }
            }
            bail!(
                "{} was not found in this disc image. Only {} (USA) is supported.",
                cfg.game.serial,
                cfg.game.name
            );
        }
    };

    let elf = iso.read(&elf_entry)?;
    let hash = format!("{:x}", Sha256::digest(&elf));
    ensure!(
        hash == cfg.game.elf_sha256,
        "{} in this image has SHA-256 {hash}, which does not match the supported {} revision.",
        cfg.game.serial,
        cfg.game.name
    );

    let mut total_bytes = 0u64;
    for name in &cfg.extract.files {
        let entry = iso.find(name).with_context(|| format!("missing expected file {name} in disc image"))?;
        total_bytes += u64::from(entry.size);
    }

    Ok(VerifiedIso {
        path: path.to_path_buf(),
        game_name: cfg.game.name,
        serial: cfg.game.serial,
        elf_sha256: hash,
        total_extract_bytes: total_bytes,
        file_count: cfg.extract.files.len(),
    })
}

pub fn run_install(opts: InstallOptions, cancel: Arc<AtomicBool>, tx: Sender<ProgressEvent>) {
    let mut current_step = Step::Verify;
    let res = run_install_inner(&opts, &cancel, &tx, &mut current_step);
    match res {
        Ok(game_exe) => {
            let _ = tx.send(ProgressEvent::Finished { game_exe, out_dir: opts.out_dir });
        }
        Err(e) => {
            if cancel.load(Ordering::Relaxed) {
                let _ = tx.send(ProgressEvent::Cancelled);
            } else {
                let compiler_error = matches!(current_step, Step::GetCompiler | Step::Compile | Step::Link);
                let _ = tx.send(ProgressEvent::Failed {
                    step: current_step,
                    message: format!("{e:#}"),
                    compiler_error,
                });
            }
        }
    }
}

fn check_cancel(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Relaxed) {
        bail!("Cancelled by user");
    }
    Ok(())
}

fn run_install_inner(
    opts: &InstallOptions,
    cancel: &AtomicBool,
    tx: &Sender<ProgressEvent>,
    current_step: &mut Step,
) -> Result<PathBuf> {
    let cfg = load_setup_config()?;

    // Ensure output directory is creatable and writable up front.
    fs::create_dir_all(&opts.out_dir)
        .with_context(|| format!("cannot create output folder {}", opts.out_dir.display()))?;
    let probe = opts.out_dir.join(".er-write-test");
    File::create(&probe)
        .with_context(|| format!("output folder is not writable: {}", opts.out_dir.display()))?;
    let _ = fs::remove_file(&probe);

    // 1. Verify ISO
    *current_step = Step::Verify;
    let _ = tx.send(ProgressEvent::StepStarted(Step::Verify));
    check_cancel(cancel)?;
    let verified = verify_iso(&opts.iso_path)?;
    let _ = tx.send(ProgressEvent::Log(format!(
        "Verified {} ({}) — {} files ({:.1} MB)",
        verified.game_name,
        verified.serial,
        verified.file_count,
        verified.total_extract_bytes as f64 / (1024.0 * 1024.0)
    )));
    let _ = tx.send(ProgressEvent::StepDone(Step::Verify));

    // 2. Extract game files
    *current_step = Step::Extract;
    let _ = tx.send(ProgressEvent::StepStarted(Step::Extract));
    let game_dir = opts.out_dir.join("game");
    extract_files(&opts.iso_path, &cfg, &game_dir, verified.total_extract_bytes, cancel, tx)?;
    let _ = tx.send(ProgressEvent::StepDone(Step::Extract));

    // 3. Recompile PS2 ELF to C
    *current_step = Step::Recompile;
    let _ = tx.send(ProgressEvent::StepStarted(Step::Recompile));
    check_cancel(cancel)?;
    let build_dir = opts.out_dir.join("build");
    let include_dir = build_dir.join("include");
    let generated_dir = build_dir.join("generated");
    let obj_dir = build_dir.join("obj");
    fs::create_dir_all(&include_dir)?;
    fs::create_dir_all(&generated_dir)?;
    fs::write(include_dir.join("ps2ctx.h"), HEADER_PS2CTX)?;
    fs::write(include_dir.join("ps2recomp.h"), HEADER_PS2RECOMP)?;

    let elf_path = game_dir.join(&cfg.game.serial);
    let c_files = run_recompiler(&elf_path, &generated_dir, tx)?;
    let _ = tx.send(ProgressEvent::StepDone(Step::Recompile));

    // 4. Acquire C compiler
    *current_step = Step::GetCompiler;
    let _ = tx.send(ProgressEvent::StepStarted(Step::GetCompiler));
    let compiler: Compiler = toolchain::ensure_compiler(
        opts.custom_compiler.as_deref(),
        cancel,
        |line| {
            let _ = tx.send(ProgressEvent::Log(line));
        },
        |done, total| {
            let frac = if total > 0 { done as f32 / total as f32 } else { 0.0 };
            let _ = tx.send(ProgressEvent::StepProgress {
                step: Step::GetCompiler,
                fraction: frac,
                detail: format!(
                    "Downloading compiler: {:.1} / {:.1} MB",
                    done as f64 / (1024.0 * 1024.0),
                    total as f64 / (1024.0 * 1024.0)
                ),
            });
        },
    )?;
    let _ = tx.send(ProgressEvent::StepDone(Step::GetCompiler));

    // 5 & 6. Compile C files & link gamecode library
    *current_step = Step::Compile;
    let _ = tx.send(ProgressEvent::StepStarted(Step::Compile));
    let output_lib = opts.out_dir.join(gamecode_lib_name());
    let tx_compile = tx.clone();
    let tx_link = tx.clone();
    let link_started = AtomicBool::new(false);
    let compile_res = toolchain::compile_and_link(
        &compiler,
        &c_files,
        &include_dir,
        &obj_dir,
        &output_lib,
        cancel,
        move |done, total| {
            let _ = tx_compile.send(ProgressEvent::StepProgress {
                step: Step::Compile,
                fraction: if total > 0 { done as f32 / total as f32 } else { 1.0 },
                detail: format!("Compiled {done} / {total} files"),
            });
        },
        || {
            link_started.store(true, Ordering::Relaxed);
            let _ = tx_link.send(ProgressEvent::StepDone(Step::Compile));
            let _ = tx_link.send(ProgressEvent::StepStarted(Step::Link));
            let _ = tx_link.send(ProgressEvent::Log(format!("Linking {}...", output_lib.display())));
        },
    );
    if link_started.load(Ordering::Relaxed) {
        *current_step = Step::Link;
    }
    compile_res?;
    let _ = tx.send(ProgressEvent::StepDone(Step::Link));

    // 7. Install runtime executable
    *current_step = Step::InstallRuntime;
    let _ = tx.send(ProgressEvent::StepStarted(Step::InstallRuntime));
    check_cancel(cancel)?;
    let game_exe = opts.out_dir.join(game_exe_name());
    install_runtime_exe(&game_exe, tx)?;
    let _ = tx.send(ProgressEvent::StepDone(Step::InstallRuntime));

    // 8. Smoke test (--check) & write install.toml last
    *current_step = Step::SmokeTest;
    let _ = tx.send(ProgressEvent::StepStarted(Step::SmokeTest));
    check_cancel(cancel)?;
    run_smoke_test(&game_exe, &opts.out_dir, tx)?;

    let manifest = InstallManifest {
        setup_version: env!("CARGO_PKG_VERSION").to_string(),
        game_serial: verified.serial,
        elf_sha256: verified.elf_sha256,
        compiler: compiler.description(),
    };
    let manifest_toml = toml::to_string_pretty(&manifest)?;
    fs::write(opts.out_dir.join("install.toml"), manifest_toml)?;

    if !opts.keep_build_files {
        let _ = fs::remove_dir_all(&build_dir);
    }
    let _ = tx.send(ProgressEvent::StepDone(Step::SmokeTest));

    Ok(game_exe)
}

fn extract_files(
    iso_path: &Path,
    cfg: &SetupConfig,
    game_dir: &Path,
    total_bytes: u64,
    cancel: &AtomicBool,
    tx: &Sender<ProgressEvent>,
) -> Result<()> {
    let mut iso = Iso::open(iso_path)?;
    let mut done_bytes = 0u64;
    let mut last_reported = 0u64;

    for name in &cfg.extract.files {
        check_cancel(cancel)?;
        let entry = iso.find(name)?;
        let dest = game_dir.join(name);
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }

        // On repair/update, skip already-extracted data files of the exact expected size
        // (always re-extract the main ELF so it stays verified).
        let is_elf = name.eq_ignore_ascii_case(&cfg.game.serial);
        if !is_elf && dest.metadata().is_ok_and(|m| m.len() == u64::from(entry.size)) {
            done_bytes += u64::from(entry.size);
            let _ = tx.send(ProgressEvent::Log(format!("Keeping existing {name}")));
            let _ = tx.send(ProgressEvent::StepProgress {
                step: Step::Extract,
                fraction: if total_bytes > 0 { done_bytes as f32 / total_bytes as f32 } else { 1.0 },
                detail: format!("{name} (up to date)"),
            });
            continue;
        }

        let _ = tx.send(ProgressEvent::Log(format!("Extracting {name} ({} KB)...", entry.size / 1024)));
        let file = File::create(&dest).with_context(|| format!("creating {}", dest.display()))?;
        let mut writer = BufWriter::with_capacity(256 * 1024, file);
        iso.copy_to_with_progress(&entry, &mut writer, |chunk| {
            check_cancel(cancel)?;
            done_bytes += chunk;
            if done_bytes.saturating_sub(last_reported) >= 2 * 1024 * 1024 || done_bytes == total_bytes {
                last_reported = done_bytes;
                let _ = tx.send(ProgressEvent::StepProgress {
                    step: Step::Extract,
                    fraction: if total_bytes > 0 { done_bytes as f32 / total_bytes as f32 } else { 1.0 },
                    detail: format!(
                        "{name} ({:.0} / {:.0} MB)",
                        done_bytes as f64 / (1024.0 * 1024.0),
                        total_bytes as f64 / (1024.0 * 1024.0)
                    ),
                });
            }
            Ok(())
        })
        .with_context(|| format!("extracting {name}"))?;
    }
    Ok(())
}

fn run_recompiler(elf_path: &Path, out_dir: &Path, tx: &Sender<ProgressEvent>) -> Result<Vec<PathBuf>> {
    let config_file = out_dir.join("_slus_200.15.toml");
    fs::write(&config_file, CONFIG_TOML)?;
    let cfg = recomp::config::Config::load(&config_file)?;
    let _ = fs::remove_file(&config_file);

    let file = fs::read(elf_path).with_context(|| format!("reading {}", elf_path.display()))?;
    let elf = formats::elf::Elf::parse(&file)?;
    ensure!(
        elf.entry == cfg.game.entry,
        "{} has entry point 0x{:08X}, expected 0x{:08X}",
        elf_path.display(),
        elf.entry,
        cfg.game.entry
    );

    let text = elf.segments.iter().find(|s| s.executable).context("executable has no code segment")?;
    let code = recomp::analysis::Code::new(text.vaddr, &text.data, cfg.recomp.text_start, cfg.recomp.text_end)?;
    let analysis = recomp::analysis::analyze(&code, elf.entry, &cfg.recomp)?;

    let options = recomp::codegen::Options {
        functions_per_file: cfg.recomp.functions_per_file,
        hooks: cfg
            .hook
            .iter()
            .map(|h| (h.address, recomp::codegen::Hook { name: h.runtime.clone(), before: h.before }))
            .collect(),
    };
    let stats = recomp::codegen::emit(&code, &analysis, &options, out_dir)?;
    let _ = tx.send(ProgressEvent::Log(format!(
        "Recompiled {} functions ({:.1}% of instructions translated)",
        analysis.functions.len(),
        stats.percent_translated()
    )));

    let mut c_files: Vec<PathBuf> = fs::read_dir(out_dir)?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|ext| ext == "c"))
        .collect();
    c_files.sort();
    ensure!(!c_files.is_empty(), "recompiler produced no C files");
    Ok(c_files)
}

fn install_runtime_exe(dest: &Path, tx: &Sender<ProgressEvent>) -> Result<()> {
    #[cfg(has_embedded_game_exe)]
    {
        fs::write(dest, EMBEDDED_GAME_EXE).with_context(|| format!("writing {}", dest.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(dest)?.permissions();
            perms.set_mode(0o755);
            fs::set_permissions(dest, perms)?;
        }
        let _ = tx.send(ProgressEvent::Log(format!("Installed {}", dest.display())));
        return Ok(());
    }

    #[cfg(not(has_embedded_game_exe))]
    {
        let exe = std::env::current_exe().context("locating setup executable")?;
        let dir = exe.parent().context("setup executable has no parent directory")?;
        let candidates = [
            dir.join(game_exe_name()),
            dir.join(if cfg!(windows) { "game.exe" } else { "game" }),
        ];
        for src in candidates {
            if src.exists() {
                fs::copy(&src, dest)
                    .with_context(|| format!("copying {} to {}", src.display(), dest.display()))?;
                let _ = tx.send(ProgressEvent::Log(format!("Copied runtime from {}", src.display())));
                return Ok(());
            }
        }
        bail!(
            "No bundled runtime executable found. Build with `cargo xtask dist` or place {} next to the setup executable.",
            game_exe_name()
        );
    }
}

fn run_smoke_test(game_exe: &Path, out_dir: &Path, tx: &Sender<ProgressEvent>) -> Result<()> {
    let mut cmd = Command::new(game_exe);
    cmd.arg("--check")
        .current_dir(out_dir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .output()
        .with_context(|| format!("running {} --check", game_exe.display()))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        bail!(
            "installation verification failed ({}):\n{}{}",
            output.status,
            stdout.trim(),
            stderr.trim()
        );
    }
    let _ = tx.send(ProgressEvent::Log("Smoke test passed (--check OK).".into()));
    Ok(())
}
