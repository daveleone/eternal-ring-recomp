//! Where the game's files live: next to the executable in a packaged build,
//! at the top of the checkout in a development one.

use std::path::{Path, PathBuf};

/// The gamecode library's file name on this platform.
pub const GAMECODE_LIB: &str = if cfg!(windows) {
    "gamecode.dll"
} else if cfg!(target_os = "macos") {
    "libgamecode.dylib"
} else {
    "libgamecode.so"
};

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

/// `ER_TEXTURE_DIR`, else `textures/` in [`base_dir`]: HD replacement packs.
pub fn texture_dir() -> PathBuf {
    std::env::var_os("ER_TEXTURE_DIR").map(PathBuf::from).unwrap_or_else(|| base_dir().join("textures"))
}

/// Where `ER_DUMP_TEXTURES` sends dumps: `1`/`on` means `textures/dump/` in
/// [`base_dir`], any other non-off value is a folder.
pub fn texture_dump_dir() -> Option<PathBuf> {
    dump_dir_from(std::env::var_os("ER_DUMP_TEXTURES")?.to_str()?, &base_dir())
}

fn dump_dir_from(value: &str, base: &Path) -> Option<PathBuf> {
    match value.trim() {
        "" | "0" | "off" | "false" | "no" => None,
        "1" | "on" | "true" | "yes" => Some(base.join("textures").join("dump")),
        dir => Some(PathBuf::from(dir)),
    }
}

/// An ffmpeg shipped in [`base_dir`], else `ffmpeg` from PATH.
pub fn ffmpeg() -> PathBuf {
    let bundled = base_dir().join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" });
    if bundled.is_file() { bundled } else { "ffmpeg".into() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dump_dir_values() {
        let base = Path::new("base");
        assert_eq!(dump_dir_from("0", base), None);
        assert_eq!(dump_dir_from("", base), None);
        assert_eq!(dump_dir_from("1", base), Some(base.join("textures").join("dump")));
        assert_eq!(dump_dir_from("my/dumps", base), Some(PathBuf::from("my/dumps")));
    }
}
