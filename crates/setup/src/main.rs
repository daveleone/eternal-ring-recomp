#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use anyhow::{Result, bail};
use setup::pipeline::{self, InstallOptions, ProgressEvent};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    #[cfg(windows)]
    if args.iter().any(|arg| arg.starts_with('-')) {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn AttachConsole(pid: u32) -> i32;
        }
        const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
        // Already attached in console builds, or no parent console when launched from Explorer.
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    // Headless CLI mode when `--iso` and `--out` are passed.
    let mut iso_path: Option<PathBuf> = None;
    let mut out_dir: Option<PathBuf> = None;
    let mut keep_build_files = false;
    let mut custom_compiler: Option<PathBuf> = None;
    let mut cli_mode = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--iso" => {
                cli_mode = true;
                i += 1;
                iso_path = Some(PathBuf::from(args.get(i).ok_or_else(|| anyhow::anyhow!("--iso requires a path"))?));
            }
            "--out" => {
                cli_mode = true;
                i += 1;
                out_dir = Some(PathBuf::from(args.get(i).ok_or_else(|| anyhow::anyhow!("--out requires a path"))?));
            }
            "--keep-build" => keep_build_files = true,
            "--compiler" => {
                i += 1;
                custom_compiler =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| anyhow::anyhow!("--compiler requires a path"))?));
            }
            "--help" | "-h" => {
                eprintln!(
                    "Eternal Ring PC Recompiler Setup\n\
                     \n\
                     Launch with no arguments (or drop an ISO onto the executable) for the GUI.\n\
                     \n\
                     Headless CLI:\n\
                       eternal-ring-setup --iso path/to/game.iso --out <output-dir> [--keep-build] [--compiler <path>]"
                );
                return Ok(());
            }
            other if !other.starts_with('-') && iso_path.is_none() => {
                // Dragging an ISO onto the exe on Windows passes its path as argv[1].
                iso_path = Some(PathBuf::from(other));
            }
            other => bail!("unknown argument: {other} (try --help)"),
        }
        i += 1;
    }

    if cli_mode {
        let iso = iso_path.ok_or_else(|| anyhow::anyhow!("--iso <path> is required in CLI mode"))?;
        let out = out_dir.unwrap_or_else(pipeline::default_install_dir);
        return run_cli(InstallOptions { iso_path: iso, out_dir: out, keep_build_files, custom_compiler });
    }

    let result = setup::gui::run_gui(iso_path, out_dir);
    #[cfg(windows)]
    if let Err(error) = &result {
        report_gui_error(error);
    }
    result
}

#[cfg(windows)]
fn report_gui_error(error: &anyhow::Error) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(owner: *mut std::ffi::c_void, text: *const u16, title: *const u16, flags: u32) -> i32;
    }
    let log = std::env::temp_dir().join("eternal-ring-setup-error.log");
    let mut message = format!("{error:#}");
    match std::fs::write(&log, &message) {
        Ok(()) => message.push_str(&format!("\n\nError log: {}", log.display())),
        Err(e) => message.push_str(&format!("\n\nCould not save error log: {e}")),
    }
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<_>>();
    let title = wide("Eternal Ring Setup");
    let text = wide(&message);
    // Both strings remain valid until the modal dialog returns.
    unsafe {
        MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x10);
    }
}

fn run_cli(opts: InstallOptions) -> Result<()> {
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        pipeline::run_install(opts, cancel, tx);
    });

    let mut result = Ok(());
    for ev in rx {
        match ev {
            ProgressEvent::StepStarted(s) => eprintln!("[setup] {}...", s.label()),
            ProgressEvent::StepProgress { detail, .. } => eprintln!("[setup]   {detail}"),
            ProgressEvent::StepDone(s) => eprintln!("[setup] {} — done", s.label()),
            ProgressEvent::Log(line) => eprintln!("[setup] {line}"),
            ProgressEvent::Finished { game_exe, .. } => {
                eprintln!("[setup] Ready: {}", game_exe.display());
            }
            ProgressEvent::Failed { step, message, .. } => {
                result = Err(anyhow::anyhow!("failed during {}: {message}", step.label()));
            }
            ProgressEvent::Cancelled => {
                result = Err(anyhow::anyhow!("cancelled"));
            }
        }
    }
    let _ = handle.join();
    result
}
