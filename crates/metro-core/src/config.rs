use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use metro_domain::{LineId, CHUNK_THRESHOLD_BYTES};
use metro_storage::Durability;
use metro_vrw::atomic_write;

use crate::error::CoreError;

pub const CONFIG_FORMAT_VERSION: u32 = 1;
pub const CONFIG_FORMAT_VERSION_V2: u32 = 2;
pub const DEFAULT_MAX_OBJECT_SIZE: u32 = 1024 * 1024 * 1024;
pub const DEFAULT_MAX_PATH_BYTES: usize = 32_767;
/// Default chunking threshold (1 MiB), kept in `metro-domain` for the format.
pub const DEFAULT_CHUNK_THRESHOLD_BYTES: u64 = CHUNK_THRESHOLD_BYTES;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoConfig {
    pub format_version: u32,
    pub line_id: String,
    pub max_object_size: u32,
    pub max_path_bytes: usize,
    /// Files at or above this size are chunked (M-5). Default 1 MiB.
    #[serde(
        default = "default_chunk_threshold",
        skip_serializing_if = "chunk_threshold_is_default"
    )]
    pub chunk_threshold_bytes: u64,
    pub durability: DurabilityConfig,
    pub user: UserConfig,
    /// Present in sideline repositories (`<id>` or `<branchline>-<sideline>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sideline_id: Option<String>,
}

fn default_chunk_threshold() -> u64 {
    DEFAULT_CHUNK_THRESHOLD_BYTES
}

fn chunk_threshold_is_default(value: &u64) -> bool {
    *value == DEFAULT_CHUNK_THRESHOLD_BYTES
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DurabilityConfig {
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserConfig {
    pub name: String,
    pub email: String,
}

impl RepoConfig {
    pub fn new(line_id: LineId, name: impl Into<String>, email: impl Into<String>) -> Self {
        Self {
            format_version: CONFIG_FORMAT_VERSION,
            line_id: line_id.to_hex(),
            max_object_size: DEFAULT_MAX_OBJECT_SIZE,
            max_path_bytes: DEFAULT_MAX_PATH_BYTES,
            chunk_threshold_bytes: DEFAULT_CHUNK_THRESHOLD_BYTES,
            durability: DurabilityConfig {
                mode: "critical".to_owned(),
            },
            user: UserConfig {
                name: name.into(),
                email: email.into(),
            },
            sideline_id: None,
        }
    }

    pub fn line_id(&self) -> Result<LineId, CoreError> {
        LineId::from_hex(&self.line_id).map_err(|_| CoreError::InvalidLineId)
    }

    pub fn durability(&self) -> Durability {
        match self.durability.mode.as_str() {
            "unsafe" => Durability::Unsafe,
            _ => Durability::Critical,
        }
    }

    pub fn set_durability(&mut self, durability: Durability) {
        self.durability.mode = match durability {
            Durability::Critical => "critical",
            Durability::Unsafe => "unsafe",
        }
        .to_owned();
    }

    pub fn validate(&self) -> Result<(), CoreError> {
        if self.format_version != CONFIG_FORMAT_VERSION
            && self.format_version != CONFIG_FORMAT_VERSION_V2
        {
            return Err(CoreError::UnsupportedFormat(self.format_version));
        }
        if self.durability.mode != "critical" && self.durability.mode != "unsafe" {
            return Err(CoreError::Config(format!(
                "unsupported durability mode: {}",
                self.durability.mode
            )));
        }
        if self.max_object_size == 0 {
            return Err(CoreError::Config(
                "max_object_size must be greater than zero".to_owned(),
            ));
        }
        if self.max_path_bytes == 0 || self.max_path_bytes > DEFAULT_MAX_PATH_BYTES {
            return Err(CoreError::Config(format!(
                "max_path_bytes must be between 1 and {DEFAULT_MAX_PATH_BYTES}"
            )));
        }
        if self.chunk_threshold_bytes == 0
            || self.chunk_threshold_bytes > u64::from(self.max_object_size)
        {
            return Err(CoreError::Config(format!(
                "chunk_threshold_bytes must be between 1 and max_object_size ({})",
                self.max_object_size
            )));
        }
        self.line_id()?;
        if let Some(id) = &self.sideline_id {
            let valid = match id.split_once('-') {
                Some((left, right)) => {
                    left.len() == 32
                        && right.len() == 32
                        && left.bytes().all(|byte| byte.is_ascii_hexdigit())
                        && right.bytes().all(|byte| byte.is_ascii_hexdigit())
                }
                None => id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit()),
            };
            if !valid {
                return Err(CoreError::Config(format!("invalid sideline id: {id}")));
            }
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self, CoreError> {
        let text = fs::read_to_string(path)?;
        let config: Self =
            toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))?;
        config.validate()?;
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), CoreError> {
        let text =
            toml::to_string_pretty(self).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(path, text.as_bytes())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_roundtrip() {
        let config = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        let text = toml::to_string(&config).unwrap();
        let parsed: RepoConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed, config);
        parsed.validate().unwrap();
    }

    #[test]
    fn rejects_unknown_format() {
        let mut config = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        config.format_version = 2;
        config.validate().unwrap();
        config.format_version = 3;
        assert!(matches!(
            config.validate(),
            Err(CoreError::UnsupportedFormat(3))
        ));
    }

    #[test]
    fn rejects_non_default_max_path_bytes() {
        let mut config = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        config.max_path_bytes = DEFAULT_MAX_PATH_BYTES + 1;
        assert!(matches!(config.validate(), Err(CoreError::Config(_))));
        config.max_path_bytes = 0;
        assert!(matches!(config.validate(), Err(CoreError::Config(_))));
        config.max_path_bytes = 4096;
        config.validate().unwrap();
        config.max_path_bytes = DEFAULT_MAX_PATH_BYTES;
        config.validate().unwrap();
    }

    #[test]
    fn accepts_unsafe_durability_and_rejects_unknown() {
        let mut config = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        assert_eq!(config.durability(), Durability::Critical);
        config.set_durability(Durability::Unsafe);
        assert_eq!(config.durability(), Durability::Unsafe);
        config.validate().unwrap();
        config.durability.mode = "fast".to_owned();
        assert!(matches!(config.validate(), Err(CoreError::Config(_))));
    }

    #[test]
    fn chunk_threshold_defaults_and_validates() {
        let config = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        assert_eq!(config.chunk_threshold_bytes, DEFAULT_CHUNK_THRESHOLD_BYTES);
        let text = toml::to_string(&config).unwrap();
        assert!(!text.contains("chunk_threshold_bytes"), "{text}");

        let mut custom = RepoConfig::new(LineId::ZERO, "Test", "test@example.com");
        custom.chunk_threshold_bytes = 256 * 1024;
        let text = toml::to_string(&custom).unwrap();
        assert!(text.contains("chunk_threshold_bytes = 262144"), "{text}");
        let parsed: RepoConfig = toml::from_str(&text).unwrap();
        assert_eq!(parsed.chunk_threshold_bytes, 256 * 1024);

        custom.chunk_threshold_bytes = 0;
        assert!(matches!(custom.validate(), Err(CoreError::Config(_))));
        custom.chunk_threshold_bytes = u64::from(custom.max_object_size) + 1;
        assert!(matches!(custom.validate(), Err(CoreError::Config(_))));
        custom.chunk_threshold_bytes = 256 * 1024;
        custom.validate().unwrap();
    }
}
