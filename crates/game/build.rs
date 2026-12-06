//! Compiles generated/*.c with clang and links it in. generated/vu1.rs, the
//! compiled VU1 programs, is included as Rust when it is there.
//!
//! Without generated code (fresh clone, CI) the crate still builds: the
//! `has_game_code` cfg stays off and the binary explains what to run first.
//! With the `dist` feature generated/ is ignored altogether: the game code
//! is loaded from a gamecode library at run time.

use std::path::PathBuf;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(has_game_code)");
    println!("cargo::rustc-check-cfg=cfg(has_vu1_code)");
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..");

    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let icon = root.join("assets/icon.ico");
        if icon.exists() {
            println!("cargo::rerun-if-changed={}", icon.display());
            let mut res = winresource::WindowsResource::new();
            res.set_icon(icon.to_str().unwrap());
            res.compile().expect("embedding Windows icon resource");
        }
    }

    if std::env::var_os("CARGO_FEATURE_DIST").is_some() {
        return;
    }
    let generated = root.join("generated");
    let include = root.join("include");
    println!("cargo::rerun-if-changed={}", generated.display());
    println!("cargo::rerun-if-changed={}", include.display());

    let vu1 = generated.join("vu1.rs");
    println!("cargo::rerun-if-changed={}", vu1.display());
    if vu1.exists() {
        println!("cargo::rustc-cfg=has_vu1_code");
    }

    if !generated.join("table.c").exists() {
        return;
    }

    let mut files: Vec<PathBuf> = std::fs::read_dir(&generated)
        .expect("reading generated/")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|e| e == "c"))
        .collect();
    files.sort();
    for f in &files {
        println!("cargo::rerun-if-changed={}", f.display());
    }

    cc::Build::new()
        // clang, not MSVC: the generated code relies on 128-bit integers and
        // vector extensions that MSVC lacks.
        .compiler(clang())
        .include(&include)
        .files(&files)
        .std("c11")
        .opt_level(2)
        // Functions that only `jr ra` never touch ctx.
        .flag_if_supported("-Wno-unused-parameter")
        .flag_if_supported("-fno-strict-aliasing")
        .compile("gamecode");
    // sqrtf and friends; the Windows C runtime has them built in.
    if std::env::var("CARGO_CFG_TARGET_FAMILY").as_deref() == Ok("unix") {
        println!("cargo::rustc-link-lib=m");
    }

    println!("cargo::rustc-cfg=has_game_code");
}

/// `ER_CC` if set, else LLVM's default Windows install location (its
/// installer does not add itself to PATH), else `clang` from PATH.
fn clang() -> PathBuf {
    println!("cargo::rerun-if-env-changed=ER_CC");
    if let Some(cc) = std::env::var_os("ER_CC") {
        return cc.into();
    }
    let llvm = PathBuf::from(r"C:\Program Files\LLVM\bin\clang.exe");
    if cfg!(windows) && llvm.exists() { llvm } else { "clang".into() }
}
