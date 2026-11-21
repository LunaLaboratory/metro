//! Device-level addon configuration (D23).
//!
//! Node location and addon cache size are device settings, not repository
//! settings: one machine may share several repositories. The file lives
//! outside any repository so a checkout never carries machine paths.
//!
//! ```toml
//! format_version = 1
//!
//! [node]
//! path = "/usr/local/bin/node"
//!
//! [cache]
//! addons_max_mib = 256
//! ```

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use metro_storage::atomic_write;

use crate::error::CoreError;

pub const DEVICE_CONFIG_FORMAT_VERSION: u32 = 1;
pub const DEFAULT_ADDON_CACHE_MIB: u64 = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceConfig {
    pub format_version: u32,
    #[serde(default)]
    pub node: NodeConfig,
    #[serde(default)]
    pub cache: CacheConfig,
    /// Stable id for D32 capability grants (32 lowercase hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installation_id: Option<String>,
    /// Emergency official-key revocations. Append-only and never cleared by
    /// `official list`; persisted in the device config (OFFICIAL-TRUST §4.2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub official_revocations: Vec<OfficialRevocation>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfficialRevocation {
    /// 16 lowercase hex characters (the official key id).
    pub key_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub revoked_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeConfig {
    /// Absolute path to the `node` executable used by `runtime = "node"` addons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CacheConfig {
    /// Upper bound for `.metro/cache/addons`, in MiB.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub addons_max_mib: Option<u64>,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            format_version: DEVICE_CONFIG_FORMAT_VERSION,
            node: NodeConfig::default(),
            cache: CacheConfig::default(),
            installation_id: None,
            official_revocations: Vec::new(),
        }
    }
}

impl DeviceConfig {
    pub fn validate(&self) -> Result<(), CoreError> {
        if self.format_version != DEVICE_CONFIG_FORMAT_VERSION {
            return Err(CoreError::UnsupportedFormat(self.format_version));
        }
        if let Some(id) = &self.installation_id {
            if !crate::addon_grant::is_installation_id(id) {
                return Err(CoreError::Config(
                    "installation_id must be 32 lowercase hex characters".to_owned(),
                ));
            }
        }
        if let Some(path) = &self.node.path {
            if path.is_empty() {
                return Err(CoreError::Config("node.path must not be empty".to_owned()));
            }
            if Path::new(path).components().count() == 0 {
                return Err(CoreError::Config(format!("invalid node.path: {path}")));
            }
        }
        if let Some(mib) = self.cache.addons_max_mib {
            if mib == 0 {
                return Err(CoreError::Config(
                    "cache.addons_max_mib must be greater than zero".to_owned(),
                ));
            }
        }
        let mut seen = std::collections::BTreeSet::new();
        for revocation in &self.official_revocations {
            if !is_hex16(&revocation.key_id) {
                return Err(CoreError::Config(
                    "official_revocations.key_id must be 16 lowercase hex characters".to_owned(),
                ));
            }
            if !seen.insert(revocation.key_id.as_str()) {
                return Err(CoreError::Config(
                    "duplicate official revocation key_id".to_owned(),
                ));
            }
        }
        Ok(())
    }

    pub fn cache_max_bytes(&self) -> u64 {
        self.cache
            .addons_max_mib
            .unwrap_or(DEFAULT_ADDON_CACHE_MIB)
            .saturating_mul(1024 * 1024)
    }

    /// Return the installation id, creating and persisting one on first use.
    pub fn ensure_installation_id(&mut self) -> Result<String, CoreError> {
        if let Some(id) = &self.installation_id {
            return Ok(id.clone());
        }
        let id = crate::addon_grant::new_installation_id();
        self.installation_id = Some(id.clone());
        self.save()?;
        Ok(id)
    }

    pub fn load_from(path: &Path) -> Result<Option<Self>, CoreError> {
        match fs::read_to_string(path) {
            Ok(text) => {
                let config: Self =
                    toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))?;
                config.validate()?;
                Ok(Some(config))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(CoreError::Config(format!("{}: {error}", path.display()))),
        }
    }

    pub fn load() -> Result<Self, CoreError> {
        let path = device_config_path()?;
        Ok(Self::load_from(&path)?.unwrap_or_default())
    }

    pub fn save_to(&self, path: &Path) -> Result<(), CoreError> {
        self.validate()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| CoreError::Config(format!("{}: {error}", parent.display())))?;
        }
        let text =
            toml::to_string_pretty(self).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(path, text.as_bytes())?;
        Ok(())
    }

    pub fn save(&self) -> Result<(), CoreError> {
        self.save_to(&device_config_path()?)
    }
}

fn is_hex16(value: &str) -> bool {
    value.len() == 16
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

/// `%LOCALAPPDATA%\metro\config.toml` on Windows,
/// `$XDG_CONFIG_HOME/metro/config.toml` (or `~/.config/...`) elsewhere.
pub fn device_config_path() -> Result<PathBuf, CoreError> {
    if let Some(path) = std::env::var_os("METRO_DEVICE_CONFIG") {
        let path = PathBuf::from(path);
        if path.as_os_str().is_empty() {
            return Err(CoreError::Config(
                "METRO_DEVICE_CONFIG must not be empty".to_owned(),
            ));
        }
        return Ok(path);
    }
    #[cfg(windows)]
    {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .ok_or_else(|| CoreError::Config("LOCALAPPDATA is not set".to_owned()))?;
        Ok(base.join("metro").join("config.toml"))
    }
    #[cfg(not(windows))]
    {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .ok_or_else(|| CoreError::Config("XDG_CONFIG_HOME / HOME is not set".to_owned()))?;
        Ok(base.join("metro").join("config.toml"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "metro-device-config-{tag}-{}-{unique}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn defaults_are_valid_and_use_the_256_mib_cache() {
        let config = DeviceConfig::default();
        config.validate().unwrap();
        assert_eq!(config.cache_max_bytes(), 256 * 1024 * 1024);
        assert_eq!(config.node.path, None);
    }

    #[test]
    fn round_trips_a_device_config() {
        let dir = temp_dir("round");
        let path = dir.join("config.toml");
        let config = DeviceConfig {
            format_version: DEVICE_CONFIG_FORMAT_VERSION,
            node: NodeConfig {
                path: Some("/usr/local/bin/node".to_owned()),
            },
            cache: CacheConfig {
                addons_max_mib: Some(64),
            },
            installation_id: None,
            official_revocations: Vec::new(),
        };
        config.save_to(&path).unwrap();
        assert_eq!(DeviceConfig::load_from(&path).unwrap(), Some(config));
        assert_eq!(
            DeviceConfig::load_from(&path)
                .unwrap()
                .unwrap()
                .cache_max_bytes(),
            64 * 1024 * 1024
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn missing_config_loads_as_default() {
        let dir = temp_dir("missing");
        assert_eq!(
            DeviceConfig::load_from(&dir.join("config.toml")).unwrap(),
            None
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rejects_invalid_values() {
        let config = DeviceConfig {
            format_version: 2,
            ..DeviceConfig::default()
        };
        assert!(config.validate().is_err());

        let config = DeviceConfig {
            node: NodeConfig {
                path: Some(String::new()),
            },
            ..DeviceConfig::default()
        };
        assert!(config.validate().is_err());

        let config = DeviceConfig {
            cache: CacheConfig {
                addons_max_mib: Some(0),
            },
            ..DeviceConfig::default()
        };
        assert!(config.validate().is_err());
    }
}
