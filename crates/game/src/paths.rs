//! Where the game's files live: next to the executable in a packaged build,
//! at the top of the checkout in a development one.

use std::path::{Path, PathBuf};

/// The gamecode library's file name on this platform.
pub const GAMECODE_LIB: &str = if cfg!(windows) { "gamecode.dll" } else { "libgamecode.so" };

/// `ER_HOME` if set; else the executable's directory when it holds the
/// gamecode library or `game/`; else the top of the checkout.
pub fn base_dir() -> PathBuf {
    if let Some(home) = std::env::var_os("ER_HOME") {
        return home.into();
    }
    exe_dir()
        .filter(|dir| dir.join(GAMECODE_LIB).is_file() || dir.join("game").is_dir())
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
}

pub fn exe_dir() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.to_path_buf())
}

/// `ER_GAME_DIR`, else `game/` in [`base_dir`].
pub fn game_dir() -> PathBuf {
    std::env::var_os("ER_GAME_DIR").map(PathBuf::from).unwrap_or_else(|| base_dir().join("game"))
}

/// `ER_SAVE_DIR`, else `saves/` in [`base_dir`].
pub fn save_dir() -> PathBuf {
    std::env::var_os("ER_SAVE_DIR").map(PathBuf::from).unwrap_or_else(|| base_dir().join("saves"))
}

/// An ffmpeg shipped in [`base_dir`], else `ffmpeg` from PATH.
pub fn ffmpeg() -> PathBuf {
    let bundled = base_dir().join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
    if bundled.is_file() { bundled } else { "ffmpeg".into() }
}
