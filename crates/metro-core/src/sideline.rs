use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use metro_vrw::atomic_write;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const SIDELINE_DIR: &str = ".metro_sideline";
pub const SIDELINES_FILE: &str = "sidelines.toml";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidelineEntry {
    pub id: String,
    #[serde(default)]
    pub name: String,
    /// Repo-relative path with `/` separators.
    pub path: String,
    #[serde(default)]
    pub created_ns: i64,
    /// Original sideline id this fork sideline was merged into. `None` for
    /// non-fork sidelines and for forks that have not been merged yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merged_into: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sidelines {
    #[serde(default)]
    pub sidelines: BTreeMap<String, SidelineEntry>,
}

/// `.metro/sidelines/<id>/pack.toml`: enough metadata to rebuild a sideline
/// repository from the packed objects.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackMeta {
    pub sideline_id: String,
    pub line_id: String,
    pub head: String,
    pub generation: u64,
    pub packed_ns: i64,
}

pub fn pack_dir(metro_dir: &Path, sideline_id: &str) -> PathBuf {
    metro_dir.join("sidelines").join(sideline_id)
}

pub fn pack_meta_path(metro_dir: &Path, sideline_id: &str) -> PathBuf {
    pack_dir(metro_dir, sideline_id).join("pack.toml")
}

impl Sidelines {
    pub fn path(metro_dir: &Path) -> PathBuf {
        metro_dir.join(SIDELINES_FILE)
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
