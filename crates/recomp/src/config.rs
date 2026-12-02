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

#[derive(Debug, Deserialize)]
pub struct Recomp {
    pub text_start: u32,
    pub text_end: u32,
    #[serde(default = "default_per_file")]
    pub functions_per_file: usize,
    #[serde(default)]
    pub function: Vec<Function>,
    #[serde(default)]
    #[allow(dead_code)] // used once jump-table translation lands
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

#[derive(Debug, Deserialize)]
#[allow(dead_code)] // used once jump-table translation lands
pub struct JumpTable {
    pub jr_address: u32,
    pub table_address: u32,
    pub entries: u32,
}

#[derive(Debug, Deserialize)]
pub struct Hook {
    pub address: u32,
    pub runtime: String,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))
    }
}
