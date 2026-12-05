//! The per-game config file (config/slus_200.15.toml).

use anyhow::{Context, Result};
use serde::Deserialize;
use std::path::Path;

#[derive(Debug, Deserialize)]
pub struct Config {
    pub game: Game,
    pub recomp: Recomp,
    #[serde(default)]
    pub hook: Vec<Hook>,
}

#[derive(Debug, Deserialize)]
pub struct Game {
    pub name: String,
    pub entry: u32,
}

#[derive(Debug, Default, Deserialize)]
pub struct Recomp {
    pub text_start: u32,
    pub text_end: u32,
    #[serde(default = "default_per_file")]
    pub functions_per_file: usize,
    #[serde(default)]
    pub function: Vec<Function>,
    #[serde(default)]
    pub jump_table: Vec<JumpTable>,
}

fn default_per_file() -> usize {
    64
}

#[derive(Debug, Deserialize)]
pub struct Function {
    pub address: u32,
    pub size: Option<u32>,
    pub name: Option<String>,
}

/// A jump table the analysis cannot find on its own.
#[derive(Debug, Deserialize)]
pub struct JumpTable {
    pub jr_address: u32,
    pub table_address: u32,
    pub entries: u32,
}

#[derive(Debug, Deserialize)]
pub struct Hook {
    pub address: u32,
    pub runtime: String,
    /// Run the runtime's function first, then the game's own, instead of replacing it.
    #[serde(default)]
    pub before: bool,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_games_config_parses() {
        let config =
            Config::load(&Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config/slus_200.15.toml")).unwrap();
        assert!(config.hook.iter().any(|h| h.runtime == "player_update" && h.before));
        assert!(config.hook.iter().any(|h| h.runtime == "sif_call_rpc" && !h.before));
    }
}
