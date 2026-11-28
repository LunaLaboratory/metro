//! Official key set and official native profile (D31 / OFFICIAL-TRUST.md).
//!
//! The official key set and digest allowlist are compiled into the binary and
//! updated at release time; metro never fetches them over the network. A
//! debug/test build may replace the key set with `METRO_OFFICIAL_KEYS`, a path
//! to a small TOML file. Release builds ignore that variable.
//!
//! `official = true` in a manifest is only a claim. The profile is verified
//! against this module before `repo.commit` can be granted.

use std::collections::BTreeMap;
#[cfg(debug_assertions)]
use std::path::Path;

use serde::Deserialize;

const ALLOWLIST_TOML: &str = include_str!("official_allowlist.toml");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OfficialKeyStatus {
    Active,
    Retired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialKey {
    pub key_id: [u8; 8],
    pub public_key: [u8; 32],
    pub not_before: i64,
    pub not_after: Option<i64>,
    pub status: OfficialKeyStatus,
}

impl OfficialKey {
    pub fn key_id_hex(&self) -> String {
        hex(&self.key_id)
    }

    pub fn public_key_hex(&self) -> String {
        hex(&self.public_key)
    }

    pub fn usable_at(&self, now: i64) -> bool {
        self.status == OfficialKeyStatus::Active
            && now >= self.not_before
            && self.not_after.map(|end| now < end).unwrap_or(true)
    }
}

/// Release key set. One project key is provisioned for official addons.
/// The private half is kept outside the repository
/// (`.local/secrets/metro-official-<key_id>.key`); rotate by adding a new key
/// and retiring this one.
pub const OFFICIAL_KEYS: &[OfficialKey] = &[OfficialKey {
    key_id: [0x59, 0xcc, 0xea, 0x9c, 0x60, 0xe3, 0x81, 0x1d],
    public_key: [
        0x5a, 0xfb, 0xd6, 0x11, 0xa7, 0xbf, 0xbb, 0x6a, 0x07, 0x57, 0x6c, 0xef, 0x9e, 0xd5, 0x99,
        0x31, 0x33, 0xf3, 0xd0, 0x97, 0x3b, 0x41, 0x79, 0x31, 0xe0, 0x40, 0xcf, 0xa5, 0x26, 0xa8,
        0xe4, 0x0d,
    ],
    not_before: 1_795_824_000,
    not_after: None,
    status: OfficialKeyStatus::Active,
}];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialAddon {
    pub name: String,
    pub version: String,
    pub digest: String,
    pub platforms: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OfficialAllowlist {
    pub version: u32,
    pub addons: Vec<OfficialAddon>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OfficialStatus {
    /// `builtin` or `override`.
    pub source: &'static str,
    pub key_found: bool,
    pub key_usable: bool,
    pub key_revoked: bool,
    pub digest_allowed: bool,
    pub platform_covered: bool,
    pub issues: Vec<String>,
}

impl OfficialStatus {
    pub fn official(&self) -> bool {
        self.key_found && self.key_usable && self.digest_allowed && self.platform_covered
    }
}

/// Verify the official native profile for one installed/cached package.
///
/// `key_id_hex` is the package signer; `archive_digest` is the whole `.maps`
/// BLAKE3 digest; `platform` is the host platform key.
pub fn verify_official(
    name: &str,
    version: &str,
    key_id_hex: &str,
    archive_digest: &str,
    platform: &str,
) -> OfficialStatus {
    let keys = active_key_set();
    let allowlist = match load_allowlist() {
        Ok(allowlist) => allowlist,
        Err(error) => {
            return OfficialStatus {
                source: keys.source,
                key_found: false,
                key_usable: false,
                key_revoked: false,
                digest_allowed: false,
                platform_covered: false,
                issues: vec![format!("official allowlist: {error}")],
            }
        }
    };
    let mut issues = Vec::new();
    let key = keys.keys.iter().find(|key| key.key_id_hex() == key_id_hex);
    let now = now_seconds();
    let key_usable = key.map(|key| key.usable_at(now)).unwrap_or(false);
    if key.is_none() {
        issues.push("signer is not in the official key set".to_owned());
    } else if !key_usable {
        issues.push("official key is retired or outside its validity window".to_owned());
    }
    // Device-level emergency revocation (OFFICIAL-TRUST §4.2). A broken
    // device config fails closed for official trust.
    let key_revoked = match crate::device_config::DeviceConfig::load() {
        Ok(config) => config
            .official_revocations
            .iter()
            .any(|revocation| revocation.key_id == key_id_hex),
        Err(error) => {
            issues.push(format!("device config: {error}"));
            true
        }
    };
    if key_revoked {
        issues.push("official key is revoked on this device".to_owned());
    }
    let key_usable = key_usable && !key_revoked;
    let entry = allowlist.addons.iter().find(|entry| {
        entry.name == name && entry.version == version && entry.digest == archive_digest
    });
    let digest_allowed = entry.is_some();
    if !digest_allowed {
        issues.push("archive digest is not in the official allowlist".to_owned());
    }
    let platform_covered = entry
        .map(|entry| entry.platforms.iter().any(|item| item == platform))
        .unwrap_or(false);
    if !platform_covered {
        issues.push(format!("official allowlist does not cover {platform}"));
    }
    OfficialStatus {
        source: keys.source,
        key_found: key.is_some(),
        key_usable,
        key_revoked,
        digest_allowed,
        platform_covered,
        issues,
    }
}

struct KeySet {
    source: &'static str,
    keys: Vec<OfficialKey>,
}

fn active_key_set() -> KeySet {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("METRO_OFFICIAL_KEYS") {
        match load_key_override(Path::new(&path)) {
            Ok(keys) => {
                return KeySet {
                    source: "override",
                    keys,
                }
            }
            Err(_) => {
                return KeySet {
                    source: "override",
                    keys: Vec::new(),
                }
            }
        }
    }
    KeySet {
        source: "builtin",
        keys: OFFICIAL_KEYS.to_vec(),
    }
}

#[cfg(debug_assertions)]
#[derive(Deserialize)]
struct KeysFile {
    #[serde(default)]
    keys: Vec<KeyRecord>,
}

#[cfg(debug_assertions)]
#[derive(Deserialize)]
struct KeyRecord {
    key_id: String,
    public_key: String,
    #[serde(default)]
    not_before: i64,
    #[serde(default)]
    not_after: Option<i64>,
    #[serde(default = "default_active")]
    status: String,
}

#[cfg(debug_assertions)]
fn default_active() -> String {
    "active".to_owned()
}

#[cfg(debug_assertions)]
fn load_key_override(path: &Path) -> Result<Vec<OfficialKey>, String> {
    let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
    let file: KeysFile = toml::from_str(&text).map_err(|error| error.to_string())?;
    file.keys
        .into_iter()
        .map(|record| {
            let key_id = parse_hex::<8>(&record.key_id, "key_id")?;
            let public_key = parse_hex::<32>(&record.public_key, "public_key")?;
            let status = match record.status.as_str() {
                "active" => OfficialKeyStatus::Active,
                "retired" => OfficialKeyStatus::Retired,
                other => return Err(format!("unknown key status: {other}")),
            };
            Ok(OfficialKey {
                key_id,
                public_key,
                not_before: record.not_before,
                not_after: record.not_after,
                status,
            })
        })
        .collect()
}

#[derive(Deserialize)]
struct AllowlistFile {
    version: u32,
    #[serde(default)]
    addons: Vec<AllowRecord>,
}

#[derive(Deserialize)]
struct AllowRecord {
    name: String,
    version: String,
    digest: String,
    #[serde(default)]
    platforms: Vec<String>,
}

fn load_allowlist() -> Result<OfficialAllowlist, String> {
    #[cfg(debug_assertions)]
    if let Some(path) = std::env::var_os("METRO_OFFICIAL_ALLOWLIST") {
        let text = std::fs::read_to_string(path).map_err(|error| error.to_string())?;
        return parse_allowlist(&text);
    }
    parse_allowlist(ALLOWLIST_TOML)
}

fn parse_allowlist(text: &str) -> Result<OfficialAllowlist, String> {
    let file: AllowlistFile = toml::from_str(text).map_err(|error| error.to_string())?;
    if file.version != 1 {
        return Err(format!("unsupported allowlist version {}", file.version));
    }
    let addons = file
        .addons
        .into_iter()
        .map(|record| {
            parse_hex::<32>(&record.digest, "digest")?;
            Ok(OfficialAddon {
                name: record.name,
                version: record.version,
                digest: record.digest,
                platforms: record.platforms,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(OfficialAllowlist {
        version: file.version,
        addons,
    })
}

pub fn official_allowlist() -> Result<OfficialAllowlist, String> {
    load_allowlist()
}

pub fn official_keys() -> (Vec<OfficialKey>, &'static str) {
    let set = active_key_set();
    (set.keys, set.source)
}

/// Map of key id -> key, for CLI display.
pub fn official_key_map() -> BTreeMap<String, OfficialKey> {
    let (keys, _) = official_keys();
    keys.into_iter()
        .map(|key| (key.key_id_hex(), key))
        .collect()
}

fn now_seconds() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs().min(i64::MAX as u64) as i64)
        .unwrap_or(0)
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

fn parse_hex<const N: usize>(value: &str, what: &str) -> Result<[u8; N], String> {
    if value.len() != N * 2 {
        return Err(format!("{what} must be {} hex characters", N * 2));
    }
    let mut out = [0u8; N];
    for (index, byte) in out.iter_mut().enumerate() {
        let pair = &value[index * 2..index * 2 + 2];
        if !pair
            .bytes()
            .all(|item| item.is_ascii_hexdigit() && !item.is_ascii_uppercase())
        {
            return Err(format!("{what} must be lowercase hex"));
        }
        *byte = u8::from_str_radix(pair, 16).map_err(|_| format!("{what} is not hex"))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_key_set_has_a_usable_key() {
        assert_eq!(OFFICIAL_KEYS.len(), 1);
        assert_eq!(
            metro_sign::key_id(&OFFICIAL_KEYS[0].public_key),
            OFFICIAL_KEYS[0].key_id_hex()
        );
        assert!(OFFICIAL_KEYS[0].usable_at(now_seconds()));
    }

    #[test]
    fn unknown_key_fails_closed() {
        let status = verify_official(
            "official-tool",
            "1.2.3",
            "0123456789abcdef",
            &"a".repeat(64),
            "linux-x86_64",
        );
        assert!(!status.official());
        assert!(!status.key_found);
        assert!(!status.digest_allowed);
    }

    #[test]
    fn allowlist_parses() {
        let allowlist = official_allowlist().unwrap();
        assert_eq!(allowlist.version, 1);
    }

    #[test]
    fn key_validity_window_and_retirement() {
        let key = OfficialKey {
            key_id: [1; 8],
            public_key: [2; 32],
            not_before: 100,
            not_after: Some(200),
            status: OfficialKeyStatus::Active,
        };
        assert!(!key.usable_at(99));
        assert!(key.usable_at(100));
        assert!(key.usable_at(199));
        assert!(!key.usable_at(200));
        let retired = OfficialKey {
            status: OfficialKeyStatus::Retired,
            ..key.clone()
        };
        assert!(!retired.usable_at(150));
        assert_eq!(key.key_id_hex(), "0101010101010101");
    }
}
