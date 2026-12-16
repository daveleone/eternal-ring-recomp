//! cargo xtask extract <iso>   copy the game files out of your disc image into game/
//! cargo xtask unpack [dir]  unpack game/ERDATA.BIN into dir (default unpacked/)
//! cargo xtask recomp          translate game/SLUS_200.15 into generated/*.c
//! cargo xtask run [args]      build (release) and run the game
//! cargo xtask dist            build a distributable eternal-ring-setup executable (embeds dist game runtime)

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Write;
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

fn root() -> Result<PathBuf> {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().context("resolving workspace root")
}

fn load_config(root: &Path) -> Result<Config> {
    let text = std::fs::read_to_string(root.join(CONFIG)).context("reading config")?;
    parse_config(&text).with_context(|| format!("parsing {CONFIG}"))
}

fn parse_config(text: &str) -> Result<Config> {
    let config: Config = toml::from_str(text)?;
    let hash = &config.game.elf_sha256;
    ensure!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "invalid elf_sha256");
    for file in &config.extract.files {
        ensure!(
            !file.is_empty() && Path::new(file).components().all(|c| matches!(c, std::path::Component::Normal(_))),
            "invalid extraction path: {file}"
        );
    }
    Ok(config)
}

#[derive(Debug, PartialEq)]
enum Task<'a> {
    Extract(&'a str),
    Unpack(Option<&'a str>),
    Recomp,
    Run(&'a [&'a str]),
    Dist,
}

fn parse_args<'a>(args: &'a [&'a str]) -> Result<Task<'a>> {
    match args {
        ["extract", iso] => Ok(Task::Extract(iso)),
        ["unpack"] => Ok(Task::Unpack(None)),
        ["unpack", dir] => Ok(Task::Unpack(Some(dir))),
        ["recomp"] => Ok(Task::Recomp),
        ["run", rest @ ..] => Ok(Task::Run(rest)),
        ["dist"] => Ok(Task::Dist),
        _ => bail!("usage: cargo xtask <extract <iso> | unpack [dir] | recomp | run [args...] | dist>"),
    }
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let root = root()?;
    match parse_args(&args)? {
        Task::Extract(iso) => extract(&root, iso),
        Task::Unpack(dir) => unpack(&root, dir.map_or_else(|| root.join("unpacked"), PathBuf::from)),
        Task::Recomp => {
            cargo(&root, &["run", "--release", "--package", "recomp", "--", CONFIG, "game/SLUS_200.15", "generated"])
        }
        Task::Run(rest) => {
            let mut a = vec!["run", "--release", "--package", "game", "--"];
            a.extend_from_slice(rest);
            cargo(&root, &a)
        }
        Task::Dist => dist(&root),
    }
}

fn release_bin(target: &Path, name: &str) -> PathBuf {
    target.join("release").join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

fn dist(root: &Path) -> Result<()> {
    eprintln!("dist: building generic game runtime (--features dist)...");
    cargo(root, &["build", "--release", "--package", "game", "--features", "dist"])?;
    let target = root.join(std::env::var_os("CARGO_TARGET_DIR").unwrap_or_else(|| "target".into()));
    let game_bin = release_bin(&target, "eternal-ring");
    ensure!(game_bin.is_file(), "expected built game binary at {}", game_bin.display());

    eprintln!("dist: building eternal-ring-setup with embedded runtime...");
    let status = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["build", "--release", "--package", "setup"])
        .env("ER_DIST_GAME_EXE", &game_bin)
        .current_dir(root)
        .status()?;
    ensure!(status.success(), "cargo build --release --package setup failed");

    let setup_bin = release_bin(&target, "eternal-ring-setup");
    ensure!(setup_bin.is_file(), "expected built setup binary at {}", setup_bin.display());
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

fn verify_elf(game: &Game, elf: &[u8]) -> Result<()> {
    let hash = format!("{:x}", Sha256::digest(elf));
    ensure!(
        hash.eq_ignore_ascii_case(&game.elf_sha256),
        "{} in this image does not match {} (sha256 {hash}).\n\
         Only the USA release is supported for now.",
        game.serial,
        game.name
    );
    Ok(())
}

fn extract(root: &Path, iso_path: &str) -> Result<()> {
    let config = load_config(root)?;
    let mut iso = formats::iso::Iso::open(Path::new(iso_path))?;

    // Check the executable first so a wrong disc fails before copying 400+ MB.
    let elf_entry = iso.find(&config.game.serial)?;
    verify_elf(&config.game, &iso.read(&elf_entry)?)?;
    eprintln!("extract: {} verified", config.game.name);

    let out = root.join("game");
    for name in &config.extract.files {
        let entry = iso.find(name)?;
        let dest = out.join(name);
        std::fs::create_dir_all(dest.parent().unwrap())?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(&dest)?);
        iso.copy_to(&entry, &mut f).with_context(|| format!("copying {name}"))?;
        f.flush().with_context(|| format!("flushing {}", dest.display()))?;
        eprintln!("extract: {name} ({} KB)", entry.size / 1024);
    }
    eprintln!("extract: done -> {}", out.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MANIFEST: &str = r#"
[game]
name = "Test"
serial = "TEST.001"
elf_sha256 = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD"
[extract]
files = ["TEST.001", "IOP/test.irx"]
"#;

    #[test]
    fn parses_disc_manifest() {
        let config = parse_config(MANIFEST).unwrap();
        assert_eq!(config.game.serial, "TEST.001");
        assert_eq!(config.extract.files, ["TEST.001", "IOP/test.irx"]);
        load_config(&root().unwrap()).unwrap();
    }

    #[test]
    fn rejects_invalid_manifests() {
        assert!(parse_config("[game]").is_err());
        assert!(parse_config(&MANIFEST.replace("BA78", "ZZZZ")).is_err());
        assert!(parse_config(&MANIFEST.replace("BA78", "")).is_err());
        for path in ["", "/absolute", "../outside", "IOP/../../outside"] {
            assert!(parse_config(&MANIFEST.replace("IOP/test.irx", path)).is_err());
        }
    }

    #[test]
    fn verifies_known_digest_and_rejects_changed_bytes() {
        let game = parse_config(MANIFEST).unwrap().game;
        verify_elf(&game, b"abc").unwrap();
        assert!(verify_elf(&game, b"abd").is_err());
    }

    #[test]
    fn release_path_uses_host_executable_suffix() {
        let expected = if cfg!(windows) { "custom dir/release/game.exe" } else { "custom dir/release/game" };
        assert_eq!(release_bin(Path::new("custom dir"), "game"), Path::new(expected));
    }

    #[test]
    fn parses_commands_and_preserves_game_arguments() {
        assert_eq!(parse_args(&["extract", "my disc.iso"]).unwrap(), Task::Extract("my disc.iso"));
        assert_eq!(parse_args(&["unpack"]).unwrap(), Task::Unpack(None));
        assert_eq!(parse_args(&["unpack", "out"]).unwrap(), Task::Unpack(Some("out")));
        assert_eq!(parse_args(&["recomp"]).unwrap(), Task::Recomp);
        assert_eq!(parse_args(&["dist"]).unwrap(), Task::Dist);
        assert_eq!(parse_args(&["run"]).unwrap(), Task::Run(&[]));
        assert_eq!(parse_args(&["run", "--", "a b"]).unwrap(), Task::Run(&["--", "a b"]));
    }

    #[test]
    fn rejects_unknown_commands_and_wrong_argument_counts() {
        for args in [
            &[][..],
            &["unknown"],
            &["extract"],
            &["extract", "a", "b"],
            &["unpack", "a", "b"],
            &["recomp", "x"],
            &["dist", "x"],
        ] {
            assert!(parse_args(args).is_err());
        }
    }
}
