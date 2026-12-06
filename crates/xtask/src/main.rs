//! cargo xtask extract <iso>   copy the game files out of your disc image into game/
//! cargo xtask unpack [dir]  unpack game/ERDATA.BIN into dir (default unpacked/)
//! cargo xtask recomp          translate game/SLUS_200.15 into generated/*.c
//! cargo xtask run [args]      build (release) and run the game
//! cargo xtask dist            build a distributable eternal-ring-setup executable (embeds dist game runtime)

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Command;

const CONFIG: &str = "config/slus_200.15.toml";

#[derive(Deserialize)]
struct Config {
    game: Game,
    extract: Extract,
}
#[derive(Deserialize)]
struct Game {
    name: String,
    serial: String,
    elf_sha256: String,
}
#[derive(Deserialize)]
struct Extract {
    files: Vec<String>,
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().expect("workspace root")
}

fn load_config(root: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(root.join(CONFIG)).context("reading config")?;
    Ok(toml::from_str(&text)?)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = root();
    match args.first().map(String::as_str) {
        Some("extract") => extract(&root, args.get(1).context("usage: cargo xtask extract <iso>")?),
        Some("unpack") => unpack(&root, args.get(1).map_or_else(|| root.join("unpacked"), PathBuf::from)),
        Some("recomp") => {
            cargo(&root, &["run", "--release", "--package", "recomp", "--", CONFIG, "game/SLUS_200.15", "generated"])
        }
        Some("run") => {
            let mut a = vec!["run", "--release", "--package", "game", "--"];
            a.extend(args[1..].iter().map(String::as_str));
            cargo(&root, &a)
        }
        Some("dist") => dist(&root),
        _ => bail!("usage: cargo xtask <extract <iso> | unpack [dir] | recomp | run | dist>"),
    }
}

fn dist(root: &Path) -> Result<()> {
    eprintln!("dist: building generic game runtime (--features dist)...");
    cargo(root, &["build", "--release", "--package", "game", "--features", "dist"])?;
    let game_bin =
        root.join("target").join("release").join(if cfg!(windows) { "eternal-ring.exe" } else { "eternal-ring" });
    ensure!(game_bin.exists(), "expected built game binary at {}", game_bin.display());

    eprintln!("dist: building eternal-ring-setup with embedded runtime...");
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--release", "--package", "setup"])
        .env("ER_DIST_GAME_EXE", &game_bin)
        .current_dir(root)
        .status()?;
    ensure!(status.success(), "cargo build --release --package setup failed");

    let setup_bin = root.join("target").join("release").join(if cfg!(windows) {
        "eternal-ring-setup.exe"
    } else {
        "eternal-ring-setup"
    });
    eprintln!("dist: ready -> {}", setup_bin.display());
    Ok(())
}

fn cargo(root: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(args)
        .current_dir(root)
        .status()?;
    ensure!(status.success(), "cargo {} failed", args.join(" "));
    Ok(())
}

fn unpack(root: &Path, out: PathBuf) -> Result<()> {
    let path = root.join("game/ERDATA.BIN");
    let mut archive = std::io::BufReader::new(
        std::fs::File::open(&path)
            .with_context(|| format!("opening {} (run cargo xtask extract first)", path.display()))?,
    );
    let stats = formats::erdata::unpack(&mut archive, &out)?;
    eprintln!("unpack: {} entries, {:.1} MB -> {}", stats.entries, stats.bytes as f64 / 1048576.0, out.display());
    Ok(())
}

fn extract(root: &Path, iso_path: &str) -> Result<()> {
    let config = load_config(root)?;
    let mut iso = formats::iso::Iso::open(Path::new(iso_path))?;

    // Check the executable first so a wrong disc fails before copying 400+ MB.
    let elf_entry = iso.find(&config.game.serial)?;
    let elf = iso.read(&elf_entry)?;
    let hash = format!("{:x}", Sha256::digest(&elf));
    ensure!(
        hash == config.game.elf_sha256,
        "{} in this image does not match {} (sha256 {hash}).\n\
         Only the USA release is supported for now.",
        config.game.serial,
        config.game.name
    );
    eprintln!("extract: {} verified", config.game.name);

    let out = root.join("game");
    for name in &config.extract.files {
        let entry = iso.find(name)?;
        let dest = out.join(name);
        std::fs::create_dir_all(dest.parent().unwrap())?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(&dest)?);
        iso.copy_to(&entry, &mut f).with_context(|| format!("copying {name}"))?;
        eprintln!("extract: {name} ({} KB)", entry.size / 1024);
    }
    eprintln!("extract: done -> {}", out.display());
    Ok(())
}
