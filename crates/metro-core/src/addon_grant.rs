//! Addon capability grants (D32 / ADDON-V2 §3).
//!
//! A grant binds a capability set to one installed package identity
//! (name + version + archive digest + signer), one repository line, one OS
//! user and one device installation. Any mismatch makes the grant stale and
//! write capabilities are denied. A corrupt grant file fails closed.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use metro_vrw::{Actor, Policy, RepoPath, Scope, Vrw};

pub const GRANTS_DIR: &str = "addons";
pub const GRANTS_FILE: &str = "addons/grants.toml";
pub const GRANTS_VERSION: u32 = 1;
pub const INSTALLATION_ID_BYTES: usize = 16;

/// Capabilities implemented by the v2 host (ADDON-V2 §2.2).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum Capability {
    #[serde(rename = "worktree.write")]
    WorktreeWrite,
    #[serde(rename = "worktree.delete")]
    WorktreeDelete,
    #[serde(rename = "repo.stage")]
    RepoStage,
    #[serde(rename = "repo.commit")]
    RepoCommit,
}

impl Capability {
    pub const ALL: [Capability; 4] = [
        Self::WorktreeWrite,
        Self::WorktreeDelete,
        Self::RepoStage,
        Self::RepoCommit,
    ];

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "worktree.write" => Some(Self::WorktreeWrite),
            "worktree.delete" => Some(Self::WorktreeDelete),
            "repo.stage" => Some(Self::RepoStage),
            "repo.commit" => Some(Self::RepoCommit),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::WorktreeWrite => "worktree.write",
            Self::WorktreeDelete => "worktree.delete",
            Self::RepoStage => "repo.stage",
            Self::RepoCommit => "repo.commit",
        }
    }
}

/// One persisted grant.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrantEntry {
    pub digest: String,
    pub version: String,
    pub key_id: String,
    pub repo_id: String,
    pub granted_by: String,
    pub granted_on: String,
    #[serde(default)]
    pub capabilities: Vec<Capability>,
    pub granted_ns: i64,
    /// Kept after `revoke` so listings can distinguish revoked from absent.
    #[serde(default)]
    pub revoked: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Grants {
    pub version: u32,
    #[serde(default)]
    pub grants: BTreeMap<String, GrantEntry>,
}

impl Default for Grants {
    fn default() -> Self {
        Self {
            version: GRANTS_VERSION,
            grants: BTreeMap::new(),
        }
    }
}

impl Grants {
    fn validate(&self) -> Result<(), CoreError> {
        if self.version != GRANTS_VERSION {
            return Err(grant_error(format!(
                "unsupported grants version {}",
                self.version
            )));
        }
        for (name, entry) in &self.grants {
            validate_package_name(name)?;
            for (field, value) in [
                ("digest", &entry.digest),
                ("version", &entry.version),
                ("key_id", &entry.key_id),
                ("repo_id", &entry.repo_id),
                ("granted_by", &entry.granted_by),
                ("granted_on", &entry.granted_on),
            ] {
                if value.is_empty() {
                    return Err(grant_error(format!("{name}: {field} is empty")));
                }
            }
            let mut seen = BTreeSet::new();
            for capability in &entry.capabilities {
                if !seen.insert(*capability) {
                    return Err(grant_error(format!(
                        "{name}: duplicate capability {}",
                        capability.as_str()
                    )));
                }
            }
        }
        Ok(())
    }
}

/// The identity a grant is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GrantIdentity {
    pub digest: String,
    pub version: String,
    pub key_id: String,
    pub repo_id: String,
    pub user_id: String,
    pub device_id: String,
}

impl GrantIdentity {
    pub fn matches(&self, entry: &GrantEntry) -> bool {
        self.digest == entry.digest
            && self.version == entry.version
            && self.key_id == entry.key_id
            && self.repo_id == entry.repo_id
            && self.user_id == entry.granted_by
            && self.device_id == entry.granted_on
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GrantState {
    None,
    Granted,
    Stale,
    Revoked,
    Unknown,
}

impl GrantState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Granted => "granted",
            Self::Stale => "stale",
            Self::Revoked => "revoked",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug)]
pub struct GrantStore {
    metro_dir: PathBuf,
}

impl GrantStore {
    pub fn new(metro_dir: impl AsRef<Path>) -> Self {
        Self {
            metro_dir: metro_dir.as_ref().to_path_buf(),
        }
    }

    pub fn path(&self) -> PathBuf {
        self.metro_dir.join(GRANTS_FILE)
    }

    pub fn load(&self) -> Result<Grants, CoreError> {
        let path = self.path();
        match fs::read_to_string(&path) {
            Ok(text) => {
                let grants: Grants = toml::from_str(&text)
                    .map_err(|error| grant_error(format!("grants.toml: {error}")))?;
                grants.validate()?;
                Ok(grants)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Grants::default()),
            Err(error) => Err(grant_error(format!(
                "cannot read {}: {error}",
                path.display()
            ))),
        }
    }

    pub fn save(&self, grants: &Grants) -> Result<(), CoreError> {
        grants.validate()?;
        let text = toml::to_string_pretty(grants)
            .map_err(|error| grant_error(format!("grants.toml: {error}")))?;
        let root = self
            .metro_dir
            .parent()
            .ok_or_else(|| grant_error("metro directory has no parent"))?;
        let name = self
            .metro_dir
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(".metro");
        let vrw = Vrw::open_named(root, name, Policy::critical(), 1024 * 1024)
            .map_err(|error| grant_error(format!("grants.toml: {error}")))?;
        let path = RepoPath::parse(GRANTS_FILE)
            .map_err(|error| grant_error(format!("grants.toml: {error}")))?;
        vrw.transaction(Scope::Repo, Actor::Cli, |tx| {
            tx.write_repo_file(&path, text.as_bytes())
        })
        .map_err(|error| grant_error(format!("grants.toml: {error}")))
    }

    /// Replace the grant for `name` with the requested capabilities.
    pub fn grant(
        &self,
        name: &str,
        identity: &GrantIdentity,
        capabilities: &[Capability],
    ) -> Result<GrantEntry, CoreError> {
        validate_package_name(name)?;
        let mut grants = self.load()?;
        let entry = GrantEntry {
            digest: identity.digest.clone(),
            version: identity.version.clone(),
            key_id: identity.key_id.clone(),
            repo_id: identity.repo_id.clone(),
            granted_by: identity.user_id.clone(),
            granted_on: identity.device_id.clone(),
            capabilities: capabilities.to_vec(),
            granted_ns: now_ns(),
            revoked: false,
        };
        grants.grants.insert(name.to_owned(), entry.clone());
        self.save(&grants)?;
        Ok(entry)
    }

    /// Revoke one capability, or the whole grant when `capability` is `None`.
    pub fn revoke(&self, name: &str, capability: Option<Capability>) -> Result<(), CoreError> {
        let mut grants = self.load()?;
        let Some(entry) = grants.grants.get_mut(name) else {
            return Err(grant_error(format!("no grant for {name}")));
        };
        match capability {
            Some(capability) => entry.capabilities.retain(|item| *item != capability),
            None => {
                entry.capabilities.clear();
                entry.revoked = true;
            }
        }
        self.save(&grants)
    }

    /// Compute the grant state. A corrupt store is `Unknown` (fail closed).
    pub fn state(&self, name: &str, identity: &GrantIdentity) -> GrantState {
        match self.load() {
            Err(_) => GrantState::Unknown,
            Ok(grants) => match grants.grants.get(name) {
                None => GrantState::None,
                Some(entry) if entry.revoked => GrantState::Revoked,
                Some(entry) if identity.matches(entry) => GrantState::Granted,
                Some(_) => GrantState::Stale,
            },
        }
    }

    /// Granted capabilities, or an empty set unless the state is `Granted`.
    pub fn granted_capabilities(
        &self,
        name: &str,
        identity: &GrantIdentity,
    ) -> BTreeSet<Capability> {
        match self.load() {
            Ok(grants) => match grants.grants.get(name) {
                Some(entry) if !entry.revoked && identity.matches(entry) => {
                    entry.capabilities.iter().copied().collect()
                }
                _ => BTreeSet::new(),
            },
            Err(_) => BTreeSet::new(),
        }
    }
}

/// Stable per-user identifier: a hash of the OS account name and home.
///
/// The specification asks for username + uid. Windows has no uid, so the home
/// directory stands in for it; the value is stable for a user on one device
/// and never leaves `.metro/addons/grants.toml`.
pub fn current_user_id() -> String {
    let mut input = Vec::new();
    for key in [
        "USERNAME",
        "USER",
        "LOGNAME",
        "USERDOMAIN",
        "USERPROFILE",
        "HOME",
    ] {
        if let Some(value) = std::env::var_os(key) {
            input.extend_from_slice(key.as_bytes());
            input.push(0);
            input.extend_from_slice(value.to_string_lossy().as_bytes());
            input.push(0);
        }
    }
    blake3::hash(&input).to_hex().to_string()
}

/// Generate a new device installation id (32 lowercase hex).
pub fn new_installation_id() -> String {
    let mut input = Vec::new();
    input.extend_from_slice(&std::process::id().to_le_bytes());
    input.extend_from_slice(&now_ns().to_le_bytes());
    if let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")) {
        input.extend_from_slice(home.to_string_lossy().as_bytes());
    }
    let hash = blake3::hash(&input);
    let mut out = String::with_capacity(INSTALLATION_ID_BYTES * 2);
    for byte in &hash.as_bytes()[..INSTALLATION_ID_BYTES] {
        use std::fmt::Write;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

pub fn is_installation_id(value: &str) -> bool {
    value.len() == INSTALLATION_ID_BYTES * 2
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn grant_error(message: impl Into<String>) -> CoreError {
    CoreError::Config(format!("addon grant: {}", message.into()))
}

fn validate_package_name(name: &str) -> Result<(), CoreError> {
    metro_package::manifest::validate_name(name).map_err(|error| grant_error(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "metro-grant-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn identity() -> GrantIdentity {
        GrantIdentity {
            digest: "a".repeat(64),
            version: "1.2.3".to_owned(),
            key_id: "0123456789abcdef".to_owned(),
            repo_id: "repo".to_owned(),
            user_id: "user".to_owned(),
            device_id: "device".to_owned(),
        }
    }

    #[test]
    fn grants_bind_to_the_full_identity() {
        let dir = temp_dir();
        let store = GrantStore::new(&dir);
        let identity = identity();
        assert_eq!(store.state("demo", &identity), GrantState::None);
        store
            .grant(
                "demo",
                &identity,
                &[Capability::WorktreeWrite, Capability::RepoStage],
            )
            .unwrap();
        assert_eq!(store.state("demo", &identity), GrantState::Granted);
        assert_eq!(
            store.granted_capabilities("demo", &identity),
            [Capability::WorktreeWrite, Capability::RepoStage]
                .into_iter()
                .collect()
        );

        for field in 0..5 {
            let mut other = identity.clone();
            match field {
                0 => other.digest = "b".repeat(64),
                1 => other.version = "2.0.0".to_owned(),
                2 => other.key_id = "ffffffffffffffff".to_owned(),
                3 => other.repo_id = "other".to_owned(),
                4 => other.device_id = "other".to_owned(),
                _ => unreachable!(),
            }
            assert_eq!(store.state("demo", &other), GrantState::Stale);
            assert!(store.granted_capabilities("demo", &other).is_empty());
        }
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn revoke_one_or_all() {
        let dir = temp_dir();
        let store = GrantStore::new(&dir);
        let identity = identity();
        store
            .grant(
                "demo",
                &identity,
                &[
                    Capability::WorktreeWrite,
                    Capability::RepoStage,
                    Capability::RepoCommit,
                ],
            )
            .unwrap();
        store.revoke("demo", Some(Capability::RepoStage)).unwrap();
        assert_eq!(
            store.granted_capabilities("demo", &identity),
            [Capability::WorktreeWrite, Capability::RepoCommit]
                .into_iter()
                .collect()
        );
        store.revoke("demo", None).unwrap();
        assert_eq!(store.state("demo", &identity), GrantState::Revoked);
        assert!(store.granted_capabilities("demo", &identity).is_empty());

        store
            .grant("demo", &identity, &[Capability::RepoStage])
            .unwrap();
        assert_eq!(store.state("demo", &identity), GrantState::Granted);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_store_fails_closed() {
        let dir = temp_dir();
        let store = GrantStore::new(&dir);
        fs::create_dir_all(dir.join(GRANTS_DIR)).unwrap();
        fs::write(store.path(), b"version = 1\n[grants.demo]\ndigest = 1\n").unwrap();
        assert_eq!(store.state("demo", &identity()), GrantState::Unknown);
        assert!(store.load().is_err());
        assert!(store
            .grant("demo", &identity(), &[Capability::RepoStage])
            .is_err());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn installation_ids_are_32_lower_hex() {
        let id = new_installation_id();
        assert!(is_installation_id(&id), "{id}");
        assert!(!is_installation_id("ABC"));
        assert_ne!(id, new_installation_id());
    }
}
