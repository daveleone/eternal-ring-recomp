//! What is left behind when the game stops on an error: `eternal-ring-crash.log`,
//! and a message box in a Windows `dist` build, which has no console. There,
//! everything printed to stderr also goes to `eternal-ring.log`.

use crate::{config, paths};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::panic::PanicHookInfo;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

const CRASH_LOG: &str = "eternal-ring-crash.log";
/// Threads the game cannot go on without.
const VITAL_THREADS: [&str; 2] = ["main", GAME_THREAD];
pub const GAME_THREAD: &str = "game";

/// Covers panics on any thread and the runtime's fatal errors from now on.
pub fn install() {
    #[cfg(windows)]
    log_file::redirect_stderr();
    runtime::ffi::set_fatal_handler(|message| report(&format!("The game stopped: {message}")));
    let print = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        print(info);
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let text = describe_panic(name, info);
        if VITAL_THREADS.contains(&name) {
            report(&text);
            // Unwinding cannot cross the translated C code, and without its
            // game thread the window would hang.
            std::process::exit(2);
        }
        write_log(&text);
    }));
}

/// Logs an error that ends the game, then shows it to the player.
pub fn report(message: &str) {
    static REPORTING: AtomicBool = AtomicBool::new(false);
    let log = write_log(message);
    if REPORTING.swap(true, Ordering::AcqRel) {
        // Another thread is showing its error and ends the process after it.
        loop {
            std::thread::park();
        }
    }
    let saved = log.map(|path| format!("\n\nDetails were saved to {}", path.display())).unwrap_or_default();
    show(&format!("Eternal Ring could not start or continue.\n\n{message}{saved}"));
}

fn describe_panic(thread: &str, info: &PanicHookInfo) -> String {
    let at = info.location().map(|l| format!(" at {l}")).unwrap_or_default();
    let message = info.payload_as_str().unwrap_or("no message");
    format!("Internal error on thread '{thread}'{at}:\n{message}")
}

/// Adds to this run's crash log, replacing the last run's on the first call.
fn write_log(message: &str) -> Option<PathBuf> {
    static LOG: Mutex<Option<(PathBuf, File)>> = Mutex::new(None);
    let mut log = LOG.lock().unwrap_or_else(PoisonError::into_inner);
    if log.is_none() {
        let (path, mut file) = create(CRASH_LOG)?;
        let _ = writeln!(
            file,
            "Eternal Ring {} ({} {})",
            env!("CARGO_PKG_VERSION"),
            std::env::consts::OS,
            std::env::consts::ARCH
        );
        *log = Some((path, file));
    }
    let (path, file) = log.as_mut()?;
    let _ = writeln!(file, "\n{message}");
    Some(path.clone())
}

/// Next to the executable, or else next to the settings.
fn create(name: &str) -> Option<(PathBuf, File)> {
    [paths::exe_dir(), config::default_path().parent().map(PathBuf::from)].into_iter().flatten().find_map(|dir| {
        let path = dir.join(name);
        let file = OpenOptions::new().write(true).create(true).truncate(true).open(&path).ok()?;
        Some((path, file))
    })
}

#[cfg(all(windows, feature = "dist", not(debug_assertions)))]
fn show(message: &str) {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut std::ffi::c_void, text: *const u16, title: *const u16, flags: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().filter(|&c| c != 0).chain([0]).collect::<Vec<_>>();
    let (text, title) = (wide(message), wide("Eternal Ring"));
    // On a thread of its own: a message loop here could re-enter the window's event handler.
    let dialog = std::thread::Builder::new().spawn(move || {
        // SAFETY: both UTF-16 buffers are terminated and live through the synchronous call.
        unsafe { MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), 0x10) };
    });
    if let Ok(dialog) = dialog {
        let _ = dialog.join();
    }
}

#[cfg(not(all(windows, feature = "dist", not(debug_assertions))))]
fn show(_: &str) {}

#[cfg(windows)]
mod log_file {
    use std::ffi::c_void;
    use std::os::windows::io::IntoRawHandle;

    const STD_ERROR_HANDLE: u32 = -12i32 as u32;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn SetStdHandle(which: u32, handle: *mut c_void) -> i32;
    }

    /// Sends stderr to `eternal-ring.log` if it goes nowhere, keeping the last
    /// run's log. A console or a pipe is left alone.
    pub fn redirect_stderr() {
        // SAFETY: no pointers are passed in.
        let current = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        if !current.is_null() && current as isize != -1 {
            return;
        }
        for dir in [crate::paths::exe_dir(), crate::config::default_path().parent().map(Into::into)] {
            let Some(dir) = dir else { continue };
            let _ = std::fs::rename(dir.join("eternal-ring.log"), dir.join("eternal-ring.old.log"));
        }
        if let Some((_, file)) = super::create("eternal-ring.log") {
            // SAFETY: the handle is valid, and never closed as nothing owns it any more.
            unsafe { SetStdHandle(STD_ERROR_HANDLE, file.into_raw_handle().cast()) };
        }
    }
}
