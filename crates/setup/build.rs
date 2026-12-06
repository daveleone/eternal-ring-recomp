use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_embedded_game_exe)");
    println!("cargo::rerun-if-env-changed=ER_DIST_GAME_EXE");

    if let Ok(path) = std::env::var("ER_DIST_GAME_EXE") {
        let p = PathBuf::from(&path);
        assert!(p.exists(), "ER_DIST_GAME_EXE does not exist: {}", p.display());
        println!("cargo::rerun-if-changed={}", p.display());
        println!("cargo::rustc-cfg=has_embedded_game_exe");
        println!("cargo::rustc-env=ER_EMBEDDED_GAME_EXE={}", p.canonicalize().unwrap_or(p).display());
    }
}
