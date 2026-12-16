//! Game identity and extraction plan shared by setup and development tools.
//! Recompiler-specific tables are intentionally ignored.

use crate::iso::validate_path;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct GameManifest {
    pub game: Game,
    pub extract: Extract,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Game {
    pub name: String,
    pub serial: String,
    pub elf_sha256: String,
    pub elf_size: Option<u64>,
    pub entry: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Extract {
    pub files: Vec<String>,
}

impl GameManifest {
    /// Parse TOML and validate paths before joining them to an output directory.
    pub fn parse(text: &str) -> Result<Self> {
        let manifest: Self = toml::from_str(text).context("invalid game manifest")?;
        validate_path(&manifest.game.serial)?;
        let hash = &manifest.game.elf_sha256;
        ensure!(hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()), "invalid ELF SHA-256");
        for file in &manifest.extract.files {
            validate_path(file)?;
        }
        Ok(manifest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const CONFIG: &str = include_str!("../../../config/slus_200.15.toml");

    #[test]
    fn reads_disc_config() {
        let m = GameManifest::parse(CONFIG).unwrap();
        assert_eq!(m.game.serial, "SLUS_200.15");
        assert_eq!(m.game.entry, Some(0x100008));
        assert!(m.extract.files.contains(&m.game.serial));
    }

    #[test]
    fn rejects_invalid_manifest() {
        assert!(GameManifest::parse("[game]").is_err());
        for (old, new) in [("SYSTEM.CNF", "../file"), ("fd878614", "invalid!"), ("SLUS_200.15", "/abs")] {
            assert!(GameManifest::parse(&CONFIG.replace(old, new)).is_err());
        }
    }
}
