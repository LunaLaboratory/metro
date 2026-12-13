//! Commit signing keys, policy and verification (v0.2.5).
//!
//! Layout (`docs/V0.2.5-SIGNING.md` §5):
//!
//! ```text
//! .metro/keys/<key-id>.pub     # 32-byte raw public key
//! .metro/keys/trusted.toml     # owner / trusted / revoked
//! ~/.config/metro/keys/<id>.key  # 32-byte raw secret (0600, never in the repo)
//! ```
//!
//! `owners.toml` and `policy.toml` live at the repository root so they are
//! tracked by commits.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use metro_domain::{Commit, Object, ObjectId};
use metro_storage::ObjectStore;
use metro_vrw::atomic_write;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::tree::flatten_tree;

pub const KEYS_DIR: &str = "keys";
pub const TRUSTED_FILE: &str = "keys/trusted.toml";
pub const OWNERS_FILE: &str = "owners.toml";
pub const POLICY_FILE: &str = "policy.toml";

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct TrustedFile {
    #[serde(default)]
    pub keys: BTreeMap<String, TrustedEntry>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TrustedEntry {
    #[serde(default)]
    pub owner: String,
    #[serde(default)]
    pub trusted: bool,
    #[serde(default)]
    pub revoked: bool,
}

/// One key as seen by `key list` / `verify`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyRecord {
    pub id: String,
    pub owner: String,
    pub trusted: bool,
    pub revoked: bool,
    pub public: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct GeneratedKey {
    pub id: String,
    pub public_path: PathBuf,
    pub secret_path: PathBuf,
}

/// Result of importing a public key file (`key import` / `key trust --pub`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedKey {
    pub id: String,
    pub public_path: PathBuf,
    /// False when the same key was already present (idempotent import).
    pub created: bool,
}

/// Files under `.metro/keys`.
#[derive(Clone, Debug)]
pub struct KeyStore {
    metro_dir: PathBuf,
    /// Overrides `~/.config/metro/keys` (tests, isolated setups).
    secret_dir: Option<PathBuf>,
}

impl KeyStore {
    pub fn new(metro_dir: &Path) -> Self {
        Self {
            metro_dir: metro_dir.to_path_buf(),
            secret_dir: None,
        }
    }

    pub fn with_secret_dir(metro_dir: &Path, secret_dir: &Path) -> Self {
        Self {
            metro_dir: metro_dir.to_path_buf(),
            secret_dir: Some(secret_dir.to_path_buf()),
        }
    }

    pub fn keys_dir(&self) -> PathBuf {
        self.metro_dir.join("keys")
    }

    pub fn public_path(&self, id: &str) -> PathBuf {
        self.keys_dir().join(format!("{id}.pub"))
    }

    fn trusted_path(&self) -> PathBuf {
        self.metro_dir.join(TRUSTED_FILE)
    }

    fn read_trusted(&self) -> Result<TrustedFile, CoreError> {
        let path = self.trusted_path();
        match fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .map_err(|error| CoreError::Config(format!("{TRUSTED_FILE}: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(TrustedFile::default())
            }
            Err(error) => Err(error.into()),
        }
    }

    fn write_trusted(&self, trusted: &TrustedFile) -> Result<(), CoreError> {
        fs::create_dir_all(self.keys_dir())?;
        let text = toml::to_string_pretty(trusted)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&self.trusted_path(), text.as_bytes())?;
        Ok(())
    }

    /// Every public key in the repository, merged with `trusted.toml`.
    pub fn list(&self) -> Result<Vec<KeyRecord>, CoreError> {
        let trusted = self.read_trusted()?;
        let mut records = Vec::new();
        let directory = self.keys_dir();
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(records),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(id) = name.strip_suffix(".pub") else {
                continue;
            };
            if id.len() != 16 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                continue;
            }
            let public = self.public_key(id)?;
            let meta = trusted.keys.get(id).cloned().unwrap_or(TrustedEntry {
                owner: String::new(),
                trusted: false,
                revoked: false,
            });
            records.push(KeyRecord {
                id: id.to_owned(),
                owner: meta.owner,
                trusted: meta.trusted,
                revoked: meta.revoked,
                public,
            });
        }
        records.sort_by(|left, right| left.id.cmp(&right.id));
        Ok(records)
    }

    pub fn public_key(&self, id: &str) -> Result<[u8; 32], CoreError> {
        let path = self.public_path(id);
        let bytes = fs::read(&path).map_err(|error| {
            CoreError::Config(format!("key {id}: cannot read {}: {error}", path.display()))
        })?;
        let public: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| CoreError::Config(format!("key {id}: public key is not 32 bytes")))?;
        let derived = metro_sign::key_id(&public);
        if derived != id {
            return Err(CoreError::Config(format!(
                "key {id}: file name does not match BLAKE3 key id {derived}"
            )));
        }
        Ok(public)
    }

    /// Register a key as trusted for `owner`. Revocation is left unchanged.
    pub fn trust(&self, id: &str, owner: &str) -> Result<KeyRecord, CoreError> {
        if owner.trim().is_empty() {
            return Err(CoreError::Config("owner must not be empty".to_owned()));
        }
        self.public_key(id)?;
        let mut trusted = self.read_trusted()?;
        let entry = trusted.keys.entry(id.to_owned()).or_insert(TrustedEntry {
            owner: owner.to_owned(),
            trusted: true,
            revoked: false,
        });
        entry.owner = owner.to_owned();
        entry.trusted = true;
        self.write_trusted(&trusted)?;
        Ok(self
            .list()?
            .into_iter()
            .find(|record| record.id == id)
            .expect("just registered"))
    }

    pub fn revoke(&self, id: &str) -> Result<KeyRecord, CoreError> {
        self.public_key(id)?;
        let mut trusted = self.read_trusted()?;
        let entry = trusted.keys.entry(id.to_owned()).or_insert(TrustedEntry {
            owner: String::new(),
            trusted: true,
            revoked: false,
        });
        entry.revoked = true;
        self.write_trusted(&trusted)?;
        Ok(self
            .list()?
            .into_iter()
            .find(|record| record.id == id)
            .expect("just revoked"))
    }

    fn secret_path(&self, id: &str) -> Result<PathBuf, CoreError> {
        match &self.secret_dir {
            Some(directory) => Ok(directory.join(format!("{id}.key"))),
            None => secret_key_path(id),
        }
    }

    /// Generate a key pair, publish the public half in the repo and write the
    /// secret to the user's key directory with mode 0600.
    pub fn generate(&self) -> Result<GeneratedKey, CoreError> {
        let pair = metro_sign::KeyPair::generate()
            .map_err(|error| CoreError::Config(error.to_string()))?;
        let id = pair.key_id();
        let public_path = self.public_path(&id);
        let secret_path = self.secret_path(&id)?;
        if secret_path.exists() {
            return Err(CoreError::Config(format!(
                "secret key already exists: {}",
                secret_path.display()
            )));
        }
        fs::create_dir_all(self.keys_dir())?;
        atomic_write(&public_path, pair.public_bytes())?;
        if let Some(parent) = secret_path.parent() {
            fs::create_dir_all(parent)?;
        }
        write_secret(&secret_path, pair.secret_bytes())?;
        Ok(GeneratedKey {
            id,
            public_path,
            secret_path,
        })
    }

    /// Import a public key file (32 raw bytes, the format written by
    /// `key generate`) as `.metro/keys/<key-id>.pub`.
    ///
    /// Importing the same key twice is idempotent; a different key already
    /// stored under the computed id is refused so a file is never replaced
    /// silently.
    pub fn import(&self, path: &Path) -> Result<ImportedKey, CoreError> {
        let bytes = fs::read(path).map_err(|error| {
            CoreError::Config(format!(
                "cannot read public key {}: {error}",
                path.display()
            ))
        })?;
        let public: [u8; 32] = bytes.as_slice().try_into().map_err(|_| {
            CoreError::Config(format!(
                "{}: public key is not 32 bytes (got {})",
                path.display(),
                bytes.len()
            ))
        })?;
        let id = metro_sign::key_id(&public);
        let public_path = self.public_path(&id);
        match fs::read(&public_path) {
            Ok(existing) if existing == public => Ok(ImportedKey {
                id,
                public_path,
                created: false,
            }),
            Ok(_) => Err(CoreError::Config(format!(
                "key {id}: {} already exists with different content; refusing to overwrite",
                public_path.display()
            ))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                metro_vrw::write_internal_file(&public_path, &public)?;
                Ok(ImportedKey {
                    id,
                    public_path,
                    created: true,
                })
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Load the secret half from the user key directory.
    pub fn load_secret(&self, id: &str) -> Result<[u8; 32], CoreError> {
        let path = self.secret_path(id)?;
        let bytes = fs::read(&path).map_err(|error| {
            CoreError::Config(format!(
                "key {id}: cannot read secret {}: {error}",
                path.display()
            ))
        })?;
        let secret: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| CoreError::Config(format!("key {id}: secret key is not 32 bytes")))?;
        let public = metro_sign::public_from_secret(&secret)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        if metro_sign::key_id(&public) != id {
            return Err(CoreError::Config(format!(
                "key {id}: secret does not match the key id"
            )));
        }
        Ok(secret)
    }

    /// Load a secret from an explicit path (`commit --sign` / env override).
    pub fn load_secret_file(&self, path: &Path) -> Result<[u8; 32], CoreError> {
        let bytes = fs::read(path)
            .map_err(|error| CoreError::Config(format!("{}: {error}", path.display())))?;
        bytes.as_slice().try_into().map_err(|_| {
            CoreError::Config(format!("{}: secret key is not 32 bytes", path.display()))
        })
    }
}

fn user_key_dir() -> Result<PathBuf, CoreError> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .ok_or_else(|| {
            CoreError::Config(
                "HOME / USERPROFILE is not set; cannot locate the key directory".to_owned(),
            )
        })?;
    Ok(PathBuf::from(home)
        .join(".config")
        .join("metro")
        .join("keys"))
}

fn secret_key_path(id: &str) -> Result<PathBuf, CoreError> {
    Ok(user_key_dir()?.join(format!("{id}.key")))
}

fn write_secret(path: &Path, secret: &[u8; 32]) -> Result<(), CoreError> {
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    file.write_all(secret)?;
    file.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

// ------------------------------------------------------------------ policy

#[derive(Clone, Debug, Deserialize, Default)]
pub struct OwnersFile {
    #[serde(default)]
    pub owners: BTreeMap<String, OwnerEntry>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct OwnerEntry {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct PolicyFile {
    #[serde(default)]
    pub policy: Policy,
}

#[derive(Clone, Debug, Deserialize)]
pub struct Policy {
    #[serde(default = "default_mode")]
    pub mode: String,
    #[serde(default)]
    pub require_signature: bool,
    #[serde(default)]
    pub paths: BTreeMap<String, PolicyPath>,
}

#[derive(Clone, Debug, Deserialize, Default)]
pub struct PolicyPath {
    #[serde(default)]
    pub owners: Vec<String>,
}

fn default_mode() -> String {
    "warn".to_owned()
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            mode: default_mode(),
            require_signature: false,
            paths: BTreeMap::new(),
        }
    }
}

impl Policy {
    pub fn is_strict(&self) -> bool {
        self.mode == "strict"
    }
}

pub fn load_owners(root: &Path) -> Result<OwnersFile, CoreError> {
    match fs::read_to_string(root.join(OWNERS_FILE)) {
        Ok(text) => toml::from_str(&text)
            .map_err(|error| CoreError::Config(format!("{OWNERS_FILE}: {error}"))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(OwnersFile::default()),
        Err(error) => Err(error.into()),
    }
}

pub fn load_policy(root: &Path) -> Result<Policy, CoreError> {
    match fs::read_to_string(root.join(POLICY_FILE)) {
        Ok(text) => {
            let file: PolicyFile = toml::from_str(&text)
                .map_err(|error| CoreError::Config(format!("{POLICY_FILE}: {error}")))?;
            if file.policy.mode != "warn" && file.policy.mode != "strict" {
                return Err(CoreError::Config(format!(
                    "{POLICY_FILE}: mode must be warn or strict"
                )));
            }
            Ok(file.policy)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Policy::default()),
        Err(error) => Err(error.into()),
    }
}

// ------------------------------------------------------------ verification

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitVerification {
    pub commit: ObjectId,
    pub signed: bool,
    pub key_id: Option<String>,
    pub owner: Option<String>,
    pub trusted: bool,
    pub revoked: bool,
    /// The signature is well-formed but no public key in this repository
    /// matches it. `fsck` warns; `verify` treats it as a policy warning
    /// (strict: error); push rejects it.
    pub unknown_key: bool,
    pub violations: Vec<String>,
    pub error: Option<String>,
}

impl CommitVerification {
    pub fn is_clean(&self) -> bool {
        self.error.is_none() && self.violations.is_empty()
    }

    pub fn has_errors(&self, strict: bool) -> bool {
        self.error.is_some() || (strict && !self.violations.is_empty())
    }

    pub fn summary(&self) -> String {
        if let Some(error) = &self.error {
            return error.clone();
        }
        if self.violations.is_empty() {
            return "ok".to_owned();
        }
        self.violations.join("; ")
    }
}

/// Verify one commit against the key store and policy.
pub fn verify_commit(
    store: &ObjectStore,
    keys: &KeyStore,
    root: &Path,
    commit_id: ObjectId,
) -> Result<CommitVerification, CoreError> {
    let object = store.read(commit_id)?;
    let Object::Commit(commit) = object else {
        return Err(CoreError::Config(format!("{commit_id} is not a commit")));
    };
    let policy = load_policy(root)?;
    let owners = load_owners(root)?;
    let records = keys.list()?;
    let mut verdict = CommitVerification {
        commit: commit_id,
        signed: false,
        key_id: None,
        owner: None,
        trusted: false,
        revoked: false,
        unknown_key: false,
        violations: Vec::new(),
        error: None,
    };
    let mut signer: Option<&KeyRecord> = None;
    if let Some(signature) = commit.signature() {
        verdict.signed = true;
        let payload = metro_format::commit_signing_payload(&commit);
        let message = metro_sign::commit_message(&payload);
        let matched = records
            .iter()
            .find(|record| metro_sign::verify(&record.public, &message, signature.bytes()));
        match matched {
            Some(record) => {
                verdict.key_id = Some(record.id.clone());
                verdict.owner = Some(record.owner.clone());
                verdict.trusted = record.trusted;
                verdict.revoked = record.revoked;
                signer = Some(record);
                if record.revoked {
                    verdict.error = Some(format!("key {} is revoked", record.id));
                } else if !record.trusted {
                    verdict.error = Some(format!("key {} is not trusted", record.id));
                }
            }
            None => {
                verdict.unknown_key = true;
                verdict
                    .violations
                    .push("signature does not match any key known to this repository".to_owned());
            }
        }
    } else if policy.require_signature {
        verdict
            .violations
            .push("commit is not signed (policy requires a signature)".to_owned());
    }
    if verdict.signed {
        check_policy_paths(
            store,
            &commit,
            signer.map(|record| record.id.as_str()),
            &policy,
            &owners,
            &mut verdict.violations,
        )?;
    }
    Ok(verdict)
}

/// Walk `head` (optionally all parents) and verify each commit.
pub fn verify_history(
    store: &ObjectStore,
    keys: &KeyStore,
    root: &Path,
    head: ObjectId,
    all: bool,
) -> Result<Vec<CommitVerification>, CoreError> {
    let mut verdicts = Vec::new();
    let mut pending = vec![head];
    let mut visited = BTreeSet::new();
    while let Some(id) = pending.pop() {
        if id.is_zero() || !visited.insert(id) {
            continue;
        }
        verdicts.push(verify_commit(store, keys, root, id)?);
        if all {
            if let Object::Commit(commit) = store.read(id)? {
                for parent in commit.parents() {
                    pending.push(*parent);
                }
            }
        }
    }
    Ok(verdicts)
}

fn check_policy_paths(
    store: &ObjectStore,
    commit: &Commit,
    signer: Option<&str>,
    policy: &Policy,
    owners: &OwnersFile,
    violations: &mut Vec<String>,
) -> Result<(), CoreError> {
    if policy.paths.is_empty() {
        return Ok(());
    }
    let changed = changed_paths(store, commit)?;
    violations.extend(policy_path_violations(&changed, signer, policy, owners));
    Ok(())
}

/// Path-policy violations for `changed` under `signer`, exactly as
/// [`verify_commit`] reports them via [`check_policy_paths`].
fn policy_path_violations(
    changed: &[String],
    signer: Option<&str>,
    policy: &Policy,
    owners: &OwnersFile,
) -> Vec<String> {
    let mut violations = Vec::new();
    for path in changed {
        let Some((prefix, required)) = matching_policy(&policy.paths, path) else {
            continue;
        };
        let Some(signer) = signer else {
            violations.push(format!(
                "unsigned commit changes {path} (protected by {prefix})"
            ));
            continue;
        };
        let allowed: Vec<&str> = required
            .iter()
            .filter_map(|owner| owners.owners.get(owner))
            .map(|entry| entry.key.as_str())
            .collect();
        if !allowed.iter().any(|key| *key == signer) {
            violations.push(format!(
                "{path} (policy {prefix}) must be signed by one of [{}], got {signer}",
                required.join(", ")
            ));
        }
    }
    violations
}

/// Pre-commit strict-policy check for a prospective signer secret.
///
/// Mirrors the signer checks in [`verify_commit`]: in strict mode a commit
/// must be signed by a key known to this repository, neither revoked nor
/// untrusted, and allowed by the path policy for every changed path. The
/// key id is derived from the secret exactly as `KeyStore::load_secret`
/// derives it, so a secret file's name never decides trust. Returns
/// `Ok(())` immediately when the policy mode is not `strict`.
pub fn check_pending_commit_signer(
    keys: &KeyStore,
    root: &Path,
    signer_secret: Option<&[u8; 32]>,
    changed_paths: &[String],
) -> Result<(), CoreError> {
    let policy = load_policy(root)?;
    if !policy.is_strict() {
        return Ok(());
    }
    let owners = load_owners(root)?;
    let Some(secret) = signer_secret else {
        return Err(CoreError::Config(
            "policy strict: commit is not signed; sign it with a trusted key \
             (`commit --sign <key-id>` or METRO_SIGNING_KEY)"
                .to_owned(),
        ));
    };
    let public = metro_sign::public_from_secret(secret)
        .map_err(|error| CoreError::Config(error.to_string()))?;
    let signer_id = metro_sign::key_id(&public);
    let records = keys.list()?;
    let Some(record) = records.iter().find(|record| record.id == signer_id) else {
        return Err(CoreError::Config(format!(
            "policy strict: signature key {signer_id} is not known to this \
             repository; import and trust it before committing"
        )));
    };
    if record.revoked {
        return Err(CoreError::Config(format!(
            "policy strict: key {} is revoked",
            record.id
        )));
    }
    if !record.trusted {
        return Err(CoreError::Config(format!(
            "policy strict: key {} is not trusted",
            record.id
        )));
    }
    let violations = policy_path_violations(changed_paths, Some(&signer_id), &policy, &owners);
    if !violations.is_empty() {
        return Err(CoreError::Config(format!(
            "policy strict: {}",
            violations.join("; ")
        )));
    }
    Ok(())
}

/// Paths whose blob differs between two flattened trees (added, modified
/// or removed), sorted. Used by [`changed_paths`] and by callers computing
/// the prospective changed set of a not-yet-created commit.
pub fn changed_entry_paths(
    current: &BTreeMap<String, ObjectId>,
    previous: &BTreeMap<String, ObjectId>,
) -> Vec<String> {
    let mut changed = BTreeSet::new();
    for (path, id) in current {
        if previous.get(path) != Some(id) {
            changed.insert(path.clone());
        }
    }
    for path in previous.keys() {
        if !current.contains_key(path) {
            changed.insert(path.clone());
        }
    }
    changed.into_iter().collect()
}

/// Changed paths relative to the first parent (all paths for a root commit).
fn changed_paths(store: &ObjectStore, commit: &Commit) -> Result<Vec<String>, CoreError> {
    let current = flatten_paths(store, commit.tree())?;
    let previous = match commit.parents().first() {
        Some(parent) => match store.read(*parent)? {
            Object::Commit(parent) => flatten_paths(store, parent.tree())?,
            _ => BTreeMap::new(),
        },
        None => BTreeMap::new(),
    };
    Ok(changed_entry_paths(&current, &previous))
}

fn flatten_paths(
    store: &ObjectStore,
    tree: ObjectId,
) -> Result<BTreeMap<String, ObjectId>, CoreError> {
    let mut entries = Vec::new();
    flatten_tree(store, tree, "", &mut entries)?;
    Ok(entries
        .into_iter()
        .map(|entry| (entry.path, entry.blob_id))
        .collect())
}

/// Longest matching path prefix and its owner list.
fn matching_policy<'a>(
    paths: &'a BTreeMap<String, PolicyPath>,
    path: &str,
) -> Option<(&'a str, &'a [String])> {
    paths
        .iter()
        .filter(|(prefix, _)| path.starts_with(prefix.as_str()))
        .max_by_key(|(prefix, _)| prefix.len())
        .map(|(prefix, entry)| (prefix.as_str(), entry.owners.as_slice()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Repository;
    use metro_domain::CommitSignature;
    use metro_test_support::StoreWriteExt;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-signing-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn repo(dir: &TestDir) -> Repository {
        Repository::init(dir.0.as_path(), "Test", "test@example.com").unwrap()
    }

    fn store(repo: &Repository, dir: &TestDir) -> KeyStore {
        KeyStore::with_secret_dir(repo.metro_dir(), &dir.0.join("secrets"))
    }

    fn write_commit_input(repo: &Repository, dir: &TestDir, path: &str) {
        let full = dir.0.join(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(full, b"one\n").unwrap();
        repo.stage_file(path).unwrap();
    }

    fn write_policy(dir: &TestDir, owner_key: &str, mode: &str) {
        fs::write(
            dir.0.join(OWNERS_FILE),
            format!("[owners.alice]\nkey = \"{owner_key}\"\npaths = [\"src/\"]\n"),
        )
        .unwrap();
        fs::write(
            dir.0.join(POLICY_FILE),
            format!(
                "[policy]\nmode = \"{mode}\"\nrequire_signature = true\n\n[policy.paths.\"src/\"]\nowners = [\"alice\"]\n"
            ),
        )
        .unwrap();
    }

    #[test]
    fn import_a_public_key_into_a_second_repository() {
        let dir = TestDir::new();
        let first = Repository::init(dir.0.join("one"), "Test", "test@example.com").unwrap();
        let first_keys = KeyStore::with_secret_dir(first.metro_dir(), &dir.0.join("secrets-one"));
        let generated = first_keys.generate().unwrap();
        let exported = dir.0.join("alice.pub");
        fs::copy(&generated.public_path, &exported).unwrap();

        let second = Repository::init(dir.0.join("two"), "Test", "test@example.com").unwrap();
        let second_keys = KeyStore::with_secret_dir(second.metro_dir(), &dir.0.join("secrets-two"));
        let imported = second_keys.import(&exported).unwrap();
        assert_eq!(imported.id, generated.id);
        assert!(imported.created);
        assert_eq!(
            imported.public_path,
            second_keys.public_path(&generated.id),
            "the key must land at .metro/keys/<id>.pub"
        );
        assert_eq!(
            second_keys.public_key(&generated.id).unwrap(),
            first_keys.public_key(&generated.id).unwrap()
        );

        // Importing the identical file again is a no-op, not an error.
        let again = second_keys.import(&exported).unwrap();
        assert!(!again.created);
        assert_eq!(again.id, generated.id);

        let trusted = second_keys.trust(&generated.id, "alice").unwrap();
        assert!(trusted.trusted);
        assert_eq!(trusted.owner, "alice");
        assert_eq!(
            trusted.public,
            first_keys.public_key(&generated.id).unwrap()
        );
    }

    #[test]
    fn import_refuses_to_replace_a_different_key_file() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let generated = keys.generate().unwrap();
        let exported = dir.0.join("alice.pub");
        fs::copy(&generated.public_path, &exported).unwrap();
        // A damaged / unrelated file stored under the same id must not be
        // overwritten silently.
        fs::write(keys.public_path(&generated.id), [0u8; 32]).unwrap();
        let error = keys.import(&exported).unwrap_err();
        assert!(
            error.to_string().contains("refusing to overwrite"),
            "{error}"
        );
        assert_eq!(
            fs::read(keys.public_path(&generated.id)).unwrap(),
            vec![0u8; 32]
        );

        let short = dir.0.join("short.pub");
        fs::write(&short, [1u8; 31]).unwrap();
        let error = keys.import(&short).unwrap_err();
        assert!(error.to_string().contains("not 32 bytes"), "{error}");
    }

    #[test]
    fn key_generate_trust_and_revoke() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let generated = keys.generate().unwrap();
        assert_eq!(generated.id.len(), 16);
        assert!(generated.public_path.is_file());
        assert!(generated.secret_path.is_file());

        let listed = keys.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert!(!listed[0].trusted);

        let trusted = keys.trust(&generated.id, "alice").unwrap();
        assert!(trusted.trusted);
        assert_eq!(trusted.owner, "alice");
        assert!(!trusted.revoked);

        let revoked = keys.revoke(&generated.id).unwrap();
        assert!(revoked.revoked);
        assert!(keys.list().unwrap()[0].revoked);
    }

    #[test]
    fn signed_commit_verifies() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let generated = keys.generate().unwrap();
        keys.trust(&generated.id, "alice").unwrap();
        write_commit_input(&repo, &dir, "a.txt");
        let secret = keys.load_secret(&generated.id).unwrap();
        let id = repo.commit_signed("signed", &secret).unwrap();

        let verdict = repo.verify_commit("HEAD").unwrap();
        assert_eq!(verdict.commit, id);
        assert!(verdict.signed);
        assert_eq!(verdict.key_id.as_deref(), Some(generated.id.as_str()));
        assert!(verdict.trusted);
        assert!(!verdict.revoked);
        assert!(verdict.is_clean(), "{verdict:?}");
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn a_signature_from_another_key_is_rejected() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let signer = keys.generate().unwrap();
        keys.trust(&signer.id, "alice").unwrap();
        write_commit_input(&repo, &dir, "a.txt");
        let secret = keys.load_secret(&signer.id).unwrap();
        let id = repo.commit_signed("signed", &secret).unwrap();

        let Object::Commit(commit) = repo.store().read(id).unwrap() else {
            unreachable!()
        };
        let forged = commit
            .with_signature(CommitSignature::ed25519([0u8; 64]))
            .unwrap();
        let forged_id = repo.store().write(&Object::Commit(forged)).unwrap();
        let reference = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(reference),
                crate::refs::Ref {
                    head: forged_id,
                    generation: reference.generation + 1,
                },
            )
            .unwrap();

        let verdict = repo.verify_commit("HEAD").unwrap();
        assert!(!verdict.is_clean());
        assert!(verdict.unknown_key);
        assert!(verdict.error.is_none());
    }

    #[test]
    fn strict_policy_rejects_a_commit_by_the_wrong_owner() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let alice = keys.generate().unwrap();
        keys.trust(&alice.id, "alice").unwrap();
        let bob = keys.generate().unwrap();
        keys.trust(&bob.id, "bob").unwrap();
        write_policy(&dir, &alice.id, "strict");

        write_commit_input(&repo, &dir, "src/a.txt");
        let secret = keys.load_secret(&bob.id).unwrap();
        repo.commit_signed("bob's change", &secret).unwrap();

        let verdict = repo.verify_commit("HEAD").unwrap();
        assert!(
            verdict.error.is_none(),
            "signature must verify: {verdict:?}"
        );
        assert!(!verdict.violations.is_empty());
        assert!(verdict.has_errors(true));
        assert!(!verdict.has_errors(false));
    }

    #[test]
    fn unsigned_commit_is_a_warning_in_warn_mode() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let alice = keys.generate().unwrap();
        keys.trust(&alice.id, "alice").unwrap();
        write_policy(&dir, &alice.id, "warn");
        write_commit_input(&repo, &dir, "src/a.txt");
        repo.commit("unsigned").unwrap();

        let verdict = repo.verify_commit("HEAD").unwrap();
        assert!(!verdict.signed);
        assert!(!verdict.is_clean());
        assert!(!verdict.has_errors(false));
        assert!(verdict.has_errors(true));
    }

    #[test]
    fn pending_signer_check_enforces_strict_policy() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let keys = store(&repo, &dir);
        let alice = keys.generate().unwrap();
        keys.trust(&alice.id, "alice").unwrap();
        let bob = keys.generate().unwrap();
        write_policy(&dir, &alice.id, "strict");
        let changed = vec!["src/a.txt".to_owned()];

        // Unsigned is refused in strict mode.
        let error = check_pending_commit_signer(&keys, &dir.0, None, &changed).unwrap_err();
        assert!(error.to_string().contains("not signed"), "{error}");

        // A known but untrusted key is refused.
        let bob_secret = keys.load_secret(&bob.id).unwrap();
        let error =
            check_pending_commit_signer(&keys, &dir.0, Some(&bob_secret), &changed).unwrap_err();
        assert!(error.to_string().contains("not trusted"), "{error}");

        // A trusted key that is not the protected path's owner is refused.
        keys.trust(&bob.id, "bob").unwrap();
        let error =
            check_pending_commit_signer(&keys, &dir.0, Some(&bob_secret), &changed).unwrap_err();
        assert!(error.to_string().contains("must be signed by"), "{error}");

        // The trusted owner key passes for the protected path, and the
        // same trusted non-owner passes for an unprotected path.
        let alice_secret = keys.load_secret(&alice.id).unwrap();
        check_pending_commit_signer(&keys, &dir.0, Some(&alice_secret), &changed).unwrap();
        check_pending_commit_signer(&keys, &dir.0, Some(&bob_secret), &["other.txt".to_owned()])
            .unwrap();

        // Warn mode imposes no pre-commit requirement.
        write_policy(&dir, &alice.id, "warn");
        check_pending_commit_signer(&keys, &dir.0, None, &changed).unwrap();
    }
}
