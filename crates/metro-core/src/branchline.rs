use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use metro_vrw::atomic_write;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const BRANCHLINE_DIR: &str = ".metro_branchline";
pub const BRANCHLINE_CONFIG: &str = "branchline.toml";
pub const BRANCHLINES_FILE: &str = "branchlines.toml";

/// `.metro_branchline/branchline.toml`: points at the central `.metro` and
/// names the line this external checkout belongs to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchlineConfig {
    /// Path to the central `.metro`. New configs store this relative to the
    /// branchline directory (`../..`) so a copied repository keeps working.
    pub repo: String,
    pub line_id: String,
    pub name: String,
    /// Identity of the central repository (its central line id). Missing in
    /// configs written before this field was added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub central_id: Option<String>,
}

impl BranchlineConfig {
    pub fn path(branch_dir: &Path) -> PathBuf {
        branch_dir.join(BRANCHLINE_DIR).join(BRANCHLINE_CONFIG)
    }

    pub fn read(branch_dir: &Path) -> Result<Option<Self>, CoreError> {
        let path = Self::path(branch_dir);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        toml::from_str(&text)
            .map(Some)
            .map_err(|error| CoreError::Config(error.to_string()))
    }

    pub fn write(&self, branch_dir: &Path) -> Result<(), CoreError> {
        let dir = branch_dir.join(BRANCHLINE_DIR);
        fs::create_dir_all(&dir)?;
        let text =
            toml::to_string_pretty(self).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&dir.join(BRANCHLINE_CONFIG), text.as_bytes())?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchlineEntry {
    pub name: String,
    pub line_id: String,
    pub path: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Branchlines {
    #[serde(default)]
    pub branches: BTreeMap<String, BranchlineEntry>,
}

impl Branchlines {
    pub fn path(metro_dir: &Path) -> PathBuf {
        metro_dir.join(BRANCHLINES_FILE)
    }

    pub fn read(metro_dir: &Path) -> Result<Self, CoreError> {
        let path = Self::path(metro_dir);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default())
            }
            Err(error) => return Err(error.into()),
        };
        toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))
    }

    pub fn write(&self, metro_dir: &Path) -> Result<(), CoreError> {
        let text =
            toml::to_string_pretty(self).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&Self::path(metro_dir), text.as_bytes())?;
        Ok(())
    }
}
